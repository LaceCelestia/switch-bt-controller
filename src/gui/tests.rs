//! 画面の操作テスト。偽の接続を使い、ウィンドウは出さずに部品をクリックして確かめる。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;

use switch_bt_controller::files;
use switch_bt_controller::hci::BdAddr;
use switch_bt_controller::http::{self, CallError};
use switch_bt_controller::logger::LogLines;
use switch_bt_controller::mapping::{Inputs, JoySnapshot, Mapping};
use switch_bt_controller::mixer::{self, Capture, Scan, Shared, Worker};
use switch_bt_controller::msg::ConsoleMsg;
use switch_bt_controller::procon::{Buttons, Kind};
use switch_bt_controller::service::{DeviceEntry, choose_device};
use switch_bt_controller::session;
use switch_bt_controller::storage::{Pairing, WakeController};

use crate::app::{GuiApp, RepaintBell};

fn dongle(usable: bool) -> DeviceEntry {
    DeviceEntry {
        id: (0x2357, 0x0604),
        name: "TP-Link UB500 Adapter".to_string(),
        usable,
    }
}

fn internal() -> DeviceEntry {
    DeviceEntry {
        id: (0x0E8D, 0x0717),
        name: "Wireless_Device".to_string(),
        usable: false,
    }
}

/// テストごとの作業フォルダと、偽の接続が受け取った入力。
struct Fixture {
    dir: PathBuf,
    received: Arc<Mutex<Vec<ConsoleMsg>>>,
    /// 「再検索」で見つかるデバイス
    devices: Arc<Mutex<Vec<DeviceEntry>>>,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("sbc-gui-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Fixture {
            dir,
            received: Arc::default(),
            devices: Arc::default(),
        }
    }

    /// ペアリング済みにする (架空のアドレスとリンクキー)。
    fn pair(&self) {
        Pairing {
            adapter: BdAddr::parse("00:1A:7D:DA:71:13").unwrap(),
            switch: BdAddr::parse("98:B6:E9:12:34:56").unwrap(),
            link_key: [0x5A; 16],
        }
        .save(&files::pairing_path(&self.dir, Kind::Pro))
        .unwrap();
    }

    fn app(&self, devices: Vec<DeviceEntry>) -> GuiApp {
        self.app_with_step(devices, Duration::ZERO)
    }

    /// step: 偽の接続が 1 段階進むのに掛かる時間
    fn app_with_step(&self, devices: Vec<DeviceEntry>, step: Duration) -> GuiApp {
        *self.devices.lock().unwrap() = devices;
        let (received, devices) = (self.received.clone(), self.devices.clone());
        GuiApp::new(
            self.dir.clone(),
            LogLines::default(),
            Box::new(move |opts, notifier| session::fake(opts, notifier, step, received.clone())),
            Box::new(move || Ok(devices.lock().unwrap().clone())),
        )
    }

    fn settings(&self) -> String {
        std::fs::read_to_string(self.dir.join("gui-settings.txt")).unwrap_or_default()
    }

    /// 偽の接続に届いたボタンの状態を、読みやすい文字列で取り出す。
    fn buttons(&self) -> Vec<String> {
        self.received
            .lock()
            .unwrap()
            .iter()
            .filter_map(|m| match m {
                ConsoleMsg::SetButtons(b) => Some(b.pressed_names().join("+")),
                _ => None,
            })
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn harness(app: GuiApp) -> Harness<'static, GuiApp> {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1240.0, 760.0))
        .allow_missing_glyphs()
        .with_context_setup(crate::setup_style)
        .build_ui_state(|ui, app: &mut GuiApp| app.ui(ui), app);
    harness.step();
    harness
}

/// 条件が成り立つまで画面を描き直しながら待つ。
fn wait_for(
    harness: &mut Harness<'static, GuiApp>,
    what: &str,
    cond: impl Fn(&Harness<'static, GuiApp>) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        harness.step();
        if cond(harness) {
            return;
        }
        assert!(Instant::now() < deadline, "時間切れ: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn click(harness: &mut Harness<'static, GuiApp>, label: &str) {
    harness.get_by_label(label).click();
    harness.run_steps(2);
}

/// 入力スレッドの代わりに、キーが押された状態を 1 回分流す。
fn feed(shared: &Mutex<Shared>, worker: &mut Worker, keys: &[u16]) {
    let mut sh = shared.lock().unwrap();
    let scan = Scan::plan(&sh);
    let inputs = Inputs {
        keys: keys.iter().copied().collect(),
        ..Inputs::default()
    };
    worker.step(&mut sh, &scan, &inputs, Instant::now());
}

/// 入力スレッドの代わりに、つないだ DualSense の状態を 1 回分流す (buttons はボタン 1 が最下位ビット)。
fn feed_dualsense(shared: &Mutex<Shared>, worker: &mut Worker, buttons: u32) {
    let mut sh = shared.lock().unwrap();
    sh.joy_ids = Some((0x054C, 0x0CE6));
    let scan = Scan::plan(&sh);
    let inputs = Inputs {
        joy: Some(JoySnapshot {
            buttons,
            ..JoySnapshot::default()
        }),
        ..Inputs::default()
    };
    worker.step(&mut sh, &scan, &inputs, Instant::now());
}

#[test]
fn connect_press_buttons_and_disconnect() {
    let fx = Fixture::new("connect");
    let app = fx.app(vec![internal(), dongle(true)]);
    let shared = app.shared();
    // 入力スレッドは本物を動かす (キーもゲームパッドも押されていない状態を読み続ける)
    let input = mixer::spawn(shared.clone(), None);
    let mut h = harness(app);
    h.get_by_label("未接続");
    assert!(h.query_by_label("切断").is_none());

    click(&mut h, "接続");
    wait_for(&mut h, "認識される", |h| {
        h.query_by_label("接続中 (プレイヤー 1)").is_some()
    });
    // 認識されたら、その時点の状態 (何も押していない) が送られる
    wait_for(&mut h, "最初の状態が届く", |_| {
        !fx.buttons().is_empty()
    });
    assert!(
        fx.buttons().iter().all(String::is_empty),
        "{:?}",
        fx.buttons()
    );
    assert!(
        h.query_by_label("接続").is_none(),
        "接続中は「接続」を出さない"
    );

    // 初めての登録なので、画面のボタンで L+R と A を押せる
    fx.received.lock().unwrap().clear();
    click(&mut h, "L+R を押す");
    wait_for(&mut h, "L+R が押されて離される", |_| {
        fx.buttons().len() >= 2
    });
    let mut both = Buttons::lookup("l", Kind::Pro).unwrap();
    both.insert(Buttons::lookup("r", Kind::Pro).unwrap());
    assert_eq!(
        fx.buttons(),
        [both.pressed_names().join("+"), String::new()]
    );
    click(&mut h, "A を押す");
    wait_for(&mut h, "A が押されて離される", |_| {
        fx.buttons().len() >= 4
    });
    assert_eq!(fx.buttons()[2..], ["a".to_string(), String::new()]);

    click(&mut h, "切断");
    wait_for(&mut h, "切断される", |h| {
        h.query_by_label("未接続").is_some()
    });
    assert!(shared.lock().unwrap().engine.is_none());
    h.get_by_label("接続");

    // つなぎ直せる
    click(&mut h, "接続");
    wait_for(&mut h, "もう一度認識される", |h| {
        h.query_by_label("接続中 (プレイヤー 1)").is_some()
    });
    h.state_mut().shutdown();
    input.join().unwrap();
}

#[test]
fn a_sleeping_console_can_be_woken_from_the_window() {
    const TITLE: &str = "スリープから起こす (Switch 2)";
    const WAKE: &str = "スリープから起こして接続";
    // ペアリングするまでは、起こす準備の欄を出さない
    let fx = Fixture::new("wake");
    let h = harness(fx.app(vec![dongle(true)]));
    assert!(h.query_by_label(TITLE).is_none());
    drop(h);

    fx.pair();
    let mut h = harness(fx.app(vec![dongle(true)]));
    h.get_by_label(TITLE);
    assert!(h.query_by_label(WAKE).is_none(), "登録するまでは起こせない");
    click(&mut h, "プロコン2 を探して登録");
    wait_for(&mut h, "見つかって登録される", |h| {
        h.query_by_label("プロコン2 (末尾 55:66)").is_some() && h.query_by_label("未接続").is_some()
    });

    // ロック画面を閉じるかどうかは、設定に残る
    assert!(fx.settings().is_empty() || fx.settings().contains("wake-unlock = 0"));
    click(&mut h, "起こしたあと A を 1 回押してロック画面を閉じる");
    assert!(fx.settings().contains("wake-unlock = 1"));

    click(&mut h, WAKE);
    wait_for(&mut h, "起きて認識される", |h| {
        h.query_by_label("接続中 (プレイヤー 1)").is_some()
    });
    click(&mut h, "切断");
    wait_for(&mut h, "切断される", |h| {
        h.query_by_label("未接続").is_some()
    });

    // 登録を消して、コピーしたアドレスで登録し直す
    click(&mut h, "登録を消す");
    assert!(h.query_by_label(WAKE).is_none());
    let file = files::wake_path(&fx.dir);
    assert!(!file.exists());
    h.state_mut().paste = || Some("こんにちは".to_string());
    click(&mut h, "コピーしたアドレスで登録");
    h.get_by_label_contains("クリップボードにアドレスがありません");
    assert!(!file.exists());
    h.state_mut().paste = || Some(" aa-bb-cc-dd-ee-f0\r\n".to_string());
    click(&mut h, "コピーしたアドレスで登録");
    h.get_by_label("プロコン2 (末尾 EE:F0)");
    assert!(
        h.query_by_label_contains("クリップボードにアドレスがありません")
            .is_none()
    );
    assert_eq!(
        WakeController::load(&file),
        WakeController::from_address("AA:BB:CC:DD:EE:F0")
    );
    h.get_by_label(WAKE);
    h.state_mut().shutdown();
}

#[test]
fn waking_and_searching_can_be_stopped() {
    let fx = Fixture::new("wake-steps");
    fx.pair();
    let mut h = harness(fx.app_with_step(vec![dongle(true)], Duration::from_millis(300)));
    click(&mut h, "プロコン2 を探して登録");
    wait_for(&mut h, "探している", |h| {
        h.query_by_label("プロコン2 を探しています…").is_some()
    });
    h.get_by_label_contains("HOME ボタンを押してください");
    click(&mut h, "中止");
    wait_for(&mut h, "やめる", |h| {
        h.query_by_label("未接続").is_some()
    });
    h.get_by_label("プロコン2 を探して登録");

    session::fake_controller()
        .save(&files::wake_path(&fx.dir))
        .unwrap();
    // つなぎに行って返事が無いときに、その場で起こす
    click(&mut h, "接続");
    wait_for(&mut h, "つなぎに行く", |h| {
        h.query_by_label("Switch へ接続しています…").is_some()
    });
    click(&mut h, "切断");
    wait_for(&mut h, "切断される", |h| {
        h.query_by_label("未接続").is_some()
    });
    click(&mut h, "接続");
    wait_for(&mut h, "起こせる", |h| {
        h.query_by_label("スリープから起こす").is_some()
    });
    click(&mut h, "スリープから起こす");
    wait_for(&mut h, "起こしている", |h| {
        h.query_by_label("Switch 2 を起こしています…").is_some()
    });
    click(&mut h, "切断");
    wait_for(&mut h, "切断される", |h| {
        h.query_by_label("未接続").is_some()
    });
    h.state_mut().shutdown();
}

#[test]
fn dongle_problems_are_explained_before_connecting() {
    let fx = Fixture::new("dongle");
    let mut h = harness(fx.app(vec![internal()]));
    // PC 内蔵の Bluetooth しか無いときは、起動した時点で何をすればよいかを出す
    let why = "WinUSB に置き換えたドングルがありません。専用にするドングルを決め、Zadig でそのドングルのドライバを WinUSB に置き換えてから「再検索」を押してください。";
    h.get_by_label(why);
    click(&mut h, "接続");
    h.get_by_label("未接続");
    h.get_by_label(why);
    assert!(fx.received.lock().unwrap().is_empty());

    // ドライバを置き換えて「再検索」すると案内が変わり、つなげるようになる
    *fx.devices.lock().unwrap() = vec![internal(), dongle(true)];
    click(&mut h, "再検索");
    assert!(h.query_by_label(why).is_none());
    h.get_by_label_contains("持ちかた/順番を変える");
    click(&mut h, "接続");
    wait_for(&mut h, "認識される", |h| {
        h.query_by_label("接続中 (プレイヤー 1)").is_some()
    });
    h.state_mut().shutdown();

    let one = [dongle(true)];
    let both = [internal(), dongle(true)];
    assert_eq!(choose_device(&both, None), Ok((0x2357, 0x0604)));
    assert_eq!(choose_device(&one, None), Ok((0x2357, 0x0604)));
    assert_eq!(
        choose_device(&both, Some((0x2357, 0x0604))),
        Ok((0x2357, 0x0604))
    );
    assert!(
        choose_device(&[], None)
            .unwrap_err()
            .contains("見つかりません")
    );
    assert!(
        choose_device(&[dongle(false)], None)
            .unwrap_err()
            .contains("Zadig")
    );
    assert!(
        choose_device(&both, Some((0x0E8D, 0x0717)))
            .unwrap_err()
            .contains("WinUSB")
    );
    assert!(
        choose_device(&one, Some((1, 2)))
            .unwrap_err()
            .contains("0001:0002")
    );
    let two = [
        dongle(true),
        DeviceEntry {
            id: (1, 2),
            ..dongle(true)
        },
    ];
    assert!(choose_device(&two, None).unwrap_err().contains("複数"));
}

#[test]
fn assign_clear_and_reset_by_clicking_cells() {
    let fx = Fixture::new("assign");
    let mut h = harness(fx.app(vec![dongle(true)]));
    let shared = h.state().shared();
    let mut worker = Worker::default();
    let saved = || std::fs::read_to_string(fx.dir.join("mapping.txt")).unwrap();

    // マスをクリックすると入力待ちになり、次に押したキーが割り当たる
    click(&mut h, "A のキーボード: L");
    h.get_by_label("A のキーボード: キーを押す…");
    assert_eq!(shared.lock().unwrap().capture, Some(Capture::Keyboard));
    feed(&shared, &mut worker, &[]);
    feed(&shared, &mut worker, &[0x51]);
    h.run_steps(2);
    h.get_by_label("A のキーボード: Q");
    // Q は L ボタンに割り当ててあったので、そちらは外れる
    h.get_by_label("L のキーボード: 未設定");
    assert!(saved().contains("\nq = a\n"), "{}", saved());
    assert!(!saved().contains("\nl = a\n") && !saved().contains("\nq = l\n"));
    // ゲームパッドの割り当てはそのまま
    h.get_by_label("A のゲームパッド: B");

    // 押している間は、Switch 側の操作が画面に出る
    feed(&shared, &mut worker, &[]);
    feed(&shared, &mut worker, &[0x51]);
    h.run_steps(2);
    assert_eq!(
        shared.lock().unwrap().state.buttons,
        Buttons::lookup("a", Kind::Pro).unwrap()
    );
    feed(&shared, &mut worker, &[]);

    // 右クリックで外す
    h.get_by_label("B のゲームパッド: A").click_secondary();
    h.run_steps(2);
    h.get_by_label("B のゲームパッド: 未設定");
    assert!(!saved().contains("pad:a = b"));

    // もう一度クリックするか Esc で取り消せる
    click(&mut h, "X のキーボード: I");
    click(&mut h, "X のキーボード: キーを押す…");
    h.get_by_label("X のキーボード: I");
    assert_eq!(shared.lock().unwrap().capture, None);
    click(&mut h, "X のキーボード: I");
    feed(&shared, &mut worker, &[]);
    feed(&shared, &mut worker, &[0x1B]);
    h.run_steps(2);
    h.get_by_label("X のキーボード: I");

    // 保存したファイルは、起動し直しても同じ内容で読める
    let now = shared.lock().unwrap().mapping.clone();
    let again = fx.app(vec![dongle(true)]);
    // (並び順は変わるので、ファイルにしたときの内容で比べる)
    assert_eq!(
        again.shared().lock().unwrap().mapping.to_text(),
        now.to_text()
    );

    click(&mut h, "既定に戻す");
    h.get_by_label("A のキーボード: L");
    h.get_by_label("B のゲームパッド: A");
    assert_eq!(
        shared.lock().unwrap().mapping,
        Mapping::default_for(Kind::Pro, false)
    );
}

#[test]
fn dualsense_is_shown_with_its_own_buttons() {
    let fx = Fixture::new("dualsense");
    let mut h = harness(fx.app(vec![dongle(true)]));
    let shared = h.state().shared();
    let mut worker = Worker::default();
    let saved = || std::fs::read_to_string(fx.dir.join("mapping.txt")).unwrap();
    let headers = |h: &Harness<'static, GuiApp>, title: &str| h.query_all_by_label(title).count();

    // 何もつながっていない間は、Xbox 系パッドの割り当てが出ている (表は左右 2 つ)
    assert_eq!(headers(&h, "パッド (Xbox 系)"), 2);
    h.get_by_label("A のゲームパッド: B");

    // DualSense をつなぐと、DualSense の割り当てに切り替わる。位置が同じ ○ が A
    feed_dualsense(&shared, &mut worker, 0);
    h.run_steps(2);
    assert_eq!(headers(&h, "DualSense"), 2);
    assert_eq!(headers(&h, "パッド (Xbox 系)"), 0);
    h.get_by_label("A のゲームパッド: ○");
    h.get_by_label("B のゲームパッド: ×");
    h.get_by_label("X のゲームパッド: △");
    h.get_by_label("Y のゲームパッド: □");
    h.get_by_label("ZL のゲームパッド: L2");
    h.get_by_label("－ のゲームパッド: クリエイト");
    h.get_by_label("HOME のゲームパッド: PS");
    h.get_by_label("キャプチャー のゲームパッド: タッチパッド");
    h.get_by_label("L スティック ↑ のゲームパッド: LS ↑");
    h.get_by_label("R スティック → のゲームパッド: RS →");
    h.get_by_label("十字ボタン ← のゲームパッド: 方向キー ←");

    // 割り当てをしなくても、○ を押せば A が出る
    feed_dualsense(&shared, &mut worker, 1 << 2);
    h.run_steps(2);
    assert_eq!(
        shared.lock().unwrap().state.buttons,
        Buttons::lookup("a", Kind::Pro).unwrap()
    );
    feed_dualsense(&shared, &mut worker, 0);

    // マスをクリックして DualSense のボタンを押すと、そのボタンが割り当たる
    click(&mut h, "A のゲームパッド: ○");
    h.get_by_label("A のゲームパッド: ボタンを押す…");
    feed_dualsense(&shared, &mut worker, 0);
    feed_dualsense(&shared, &mut worker, 1);
    h.run_steps(2);
    h.get_by_label("A のゲームパッド: □");
    // □ は Y に割り当ててあったので、そちらは外れる
    h.get_by_label("Y のゲームパッド: 未設定");
    assert!(saved().contains("\njoy:button1 = a\n"), "{}", saved());
    assert!(!saved().contains("joy:button3 = a") && !saved().contains("joy:button1 = y"));
    // Xbox 系パッドの割り当ては別に持っているので、そのまま残る
    assert!(saved().contains("\npad:b = a\n") && saved().contains("\npad:x = y\n"));
    feed_dualsense(&shared, &mut worker, 0);

    // 右クリックで外れるのも DualSense の割り当てだけ
    h.get_by_label("B のゲームパッド: ×").click_secondary();
    h.run_steps(2);
    h.get_by_label("B のゲームパッド: 未設定");
    assert!(!saved().contains("joy:button2 = b") && saved().contains("\npad:a = b\n"));

    // 既定に戻すと、DualSense の割り当ても元に戻る
    click(&mut h, "既定に戻す");
    h.get_by_label("A のゲームパッド: ○");
    h.get_by_label("B のゲームパッド: ×");
}

#[test]
fn each_controller_has_its_own_mapping_and_settings_are_remembered() {
    let fx = Fixture::new("kinds");
    let mut h = harness(fx.app(vec![dongle(true)]));
    h.get_by_label("ZR のキーボード: Space");
    click(&mut h, "Joy-Con L");
    assert!(h.query_by_label("ZR のキーボード: Space").is_none());
    h.get_by_label("SL のキーボード: 1");
    click(&mut h, "横持ち用の既定にする");
    assert_eq!(
        h.state().shared().lock().unwrap().mapping,
        Mapping::default_for(Kind::JoyConL, true)
    );
    assert!(fx.dir.join("mapping-joycon-l.txt").exists());
    assert!(!fx.dir.join("mapping.txt").exists());

    click(&mut h, "他のウィンドウが前面でもキーボードで操作する");
    assert!(h.state().shared().lock().unwrap().background_keys);
    // 配色とログの開閉も覚えている
    click(&mut h, "ライト");
    assert_eq!(h.ctx.theme(), egui::Theme::Light);
    click(&mut h, "ログ");
    for line in [
        "controller = joycon-l",
        "background-keys = 1",
        "theme = light",
        "log = 1",
    ] {
        assert!(
            fx.settings().lines().any(|l| l == line),
            "{}",
            fx.settings()
        );
    }
    // 接続している間は、コントローラーの種類を変えられない
    click(&mut h, "接続");
    wait_for(&mut h, "認識される", |h| {
        h.query_by_label("接続中 (プレイヤー 1)").is_some()
    });
    click(&mut h, "Pro");
    assert!(h.query_by_label("ZR のキーボード: Space").is_none());
    assert_eq!(
        h.state().shared().lock().unwrap().mapping.kind(),
        Kind::JoyConL
    );
    h.state_mut().shutdown();

    // 起動し直すと、コントローラーの種類・割り当て・設定が元のまま
    let again = fx.app(vec![dongle(true)]);
    let sh = again.shared();
    let sh = sh.lock().unwrap();
    assert_eq!(sh.mapping, Mapping::default_for(Kind::JoyConL, true));
    assert!(sh.background_keys);
}

#[test]
fn broken_mapping_file_falls_back_to_defaults_with_a_notice() {
    let fx = Fixture::new("broken");
    std::fs::write(fx.dir.join("mapping.txt"), "w = nothing\n").unwrap();
    let mut h = harness(fx.app(vec![dongle(true)]));
    h.get_by_label("A のキーボード: L");
    h.get_by_label_contains("既定の割り当てを表示しています");
    // 変更するまではファイルに触らない
    assert_eq!(
        std::fs::read_to_string(fx.dir.join("mapping.txt")).unwrap(),
        "w = nothing\n"
    );
    h.run_steps(1);
}

#[test]
fn keys_are_not_passed_to_widgets() {
    let fx = Fixture::new("keys");
    let mut app = fx.app(vec![dongle(true)]);
    let key = |key, pressed| egui::Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let mut raw = egui::RawInput {
        events: vec![
            key(egui::Key::Space, true),
            key(egui::Key::W, true),
            egui::Event::Text("w".to_string()),
            egui::Event::PointerMoved(egui::pos2(1.0, 2.0)),
        ],
        ..egui::RawInput::default()
    };
    app.filter_keys(&mut raw);
    assert_eq!(raw.events.len(), 1, "マウスの操作だけ残す");
    let shared = app.shared();
    let mut keys: Vec<u16> = shared.lock().unwrap().gui_keys.iter().copied().collect();
    keys.sort_unstable();
    assert_eq!(keys, [0x20, 0x57]);
    raw.events = vec![key(egui::Key::W, false), egui::Event::WindowFocused(false)];
    app.filter_keys(&mut raw);
    assert!(shared.lock().unwrap().gui_keys.is_empty());
}

/// Windows には日本語フォントが必ず入っているので、画面の文字がすべて表示できることを確かめる。
#[cfg(windows)]
#[test]
fn japanese_text_can_be_shown() {
    let fx = Fixture::new("font");
    let mut h = harness(fx.app(vec![dongle(true)]));
    h.run_steps(3);
    // 普通の太さと太字の両方で、画面の文字と、DualSense のボタンの記号や矢印を出せる
    for font in [crate::theme::regular(14.0), crate::theme::bold(14.0)] {
        for text in [
            "接続切断未設定割り当て確認十字押込遊び他前面配色連携",
            "□",
            "×",
            "○",
            "△",
            "↑",
            "↓",
            "←",
            "→",
            "＋",
            "－",
            "…",
            // 案内の「L (Q)」が行をまたいで離れないように使う、改行しない空白
            "\u{a0}",
        ] {
            let ok = h.ctx.fonts_mut(|f| f.has_glyphs(&font, text));
            assert!(ok, "{text} を表示できません ({font:?})");
        }
    }
}

/// コントローラーの図のボタンをクリックすると、キーボードとゲームパッドのどちらで押しても割り当たる。
#[test]
fn assign_by_clicking_the_controller_picture() {
    let fx = Fixture::new("picture");
    let mut h = harness(fx.app(vec![dongle(true)]));
    let shared = h.state().shared();
    let mut worker = Worker::default();
    let saved = || std::fs::read_to_string(fx.dir.join("mapping.txt")).unwrap();

    click(&mut h, "図の A");
    assert_eq!(shared.lock().unwrap().capture, Some(Capture::Any));
    h.get_by_label("A のキーボード: キーを押す…");
    h.get_by_label("A のゲームパッド: ボタンを押す…");
    feed(&shared, &mut worker, &[]);
    feed(&shared, &mut worker, &[0x51]);
    h.run_steps(2);
    h.get_by_label("A のキーボード: Q");
    h.get_by_label("A のゲームパッド: B");
    assert!(saved().contains("\nq = a\n"), "{}", saved());
    feed(&shared, &mut worker, &[]);

    // ゲームパッドのボタンを押せば、ゲームパッドの方に割り当たる
    click(&mut h, "図の ZR");
    feed_dualsense(&shared, &mut worker, 0);
    feed_dualsense(&shared, &mut worker, 1);
    h.run_steps(2);
    h.get_by_label("ZR のゲームパッド: □");
    h.get_by_label("ZR のキーボード: Space");
    assert!(saved().contains("\njoy:button1 = zr\n"), "{}", saved());
    feed_dualsense(&shared, &mut worker, 0);

    // もう一度クリックすると取り消せる。スティックは押し込みの割り当てになる
    click(&mut h, "図の L スティック押し込み");
    assert_eq!(shared.lock().unwrap().capture, Some(Capture::Any));
    click(&mut h, "図の L スティック押し込み");
    assert_eq!(shared.lock().unwrap().capture, None);

    // 図は、Switch へ送っている入力に合わせて変わる (ここでは落ちないことだけ確かめる)
    feed(&shared, &mut worker, &[0x51, 0x57]);
    h.run_steps(2);
    assert!(shared.lock().unwrap().state.left.1 > 0.9);
}

/// 「AI・外部ツールからの操作を受け付ける」は、オンにした間だけ受け付ける。
#[test]
fn the_api_is_open_only_while_the_switch_is_on() {
    let fx = Fixture::new("api");
    // 空いているポートを使わせる
    std::fs::write(fx.dir.join("gui-settings.txt"), "api-port = 0\n").unwrap();
    let app = fx.app(vec![dongle(true)]);
    let shared = app.shared();
    let input = mixer::spawn(shared.clone(), None);
    let mut h = harness(app);
    let call = |port: u16, method: &str, params: serde_json::Value| {
        http::call(port, method, &params, Some(Duration::from_secs(10)))
    };

    // 最初は受け付けていない
    assert_eq!(h.state().api_port(), None);
    h.get_by_label_contains("オンにすると、この PC で動く AI");

    click(&mut h, "AI・外部ツールからの操作を受け付ける");
    let port = h.state().api_port().expect("受付が始まる");
    h.get_by_label(&format!("http://127.0.0.1:{port}"));
    h.get_by_label("まだ操作は届いていません");
    assert!(fx.settings().lines().any(|l| l == "api = 1"));
    let status = call(port, "status", serde_json::json!({})).unwrap();
    assert_eq!(status["state"], "idle");
    assert_eq!(status["connected"], false);

    // 画面でつないだ接続を、外から操作できる
    click(&mut h, "接続");
    wait_for(&mut h, "認識される", |h| {
        h.query_by_label("接続中 (プレイヤー 1)").is_some()
    });
    wait_for(&mut h, "最初の状態が届く", |_| {
        !fx.buttons().is_empty()
    });
    fx.received.lock().unwrap().clear();
    call(
        port,
        "press",
        serde_json::json!({ "buttons": ["a"], "duration_ms": 40 }),
    )
    .unwrap();
    assert_eq!(fx.buttons(), ["a".to_string(), String::new()]);
    h.run_steps(2);
    h.get_by_label("最後の操作: press A (計 1 回)");

    // 受付を止めると、外から押したままにしていた入力は離される
    call(port, "hold", serde_json::json!({ "buttons": ["zl"] })).unwrap();
    wait_for(&mut h, "ZL が届く", |_| {
        fx.buttons().last().is_some_and(|b| b == "zl")
    });
    click(&mut h, "AI・外部ツールからの操作を受け付ける");
    assert_eq!(h.state().api_port(), None);
    wait_for(&mut h, "ZL が離される", |_| {
        fx.buttons().last().is_some_and(String::is_empty)
    });
    click(&mut h, "AI・外部ツールからの操作を受け付ける");
    let port = h.state().api_port().expect("受付がまた始まる");

    // 外からつないだり切ったりした結果は、画面にも出る
    call(port, "disconnect", serde_json::json!({})).unwrap();
    wait_for(&mut h, "切断される", |h| {
        h.query_by_label("未接続").is_some()
    });

    // オフにすると、もう届かない
    click(&mut h, "AI・外部ツールからの操作を受け付ける");
    assert_eq!(h.state().api_port(), None);
    assert!(fx.settings().lines().any(|l| l == "api = 0"));
    assert!(matches!(
        call(port, "status", serde_json::json!({})),
        Err(CallError::Unreachable(_))
    ));

    // オンのまま終了したら、次に起動したときも受け付ける
    click(&mut h, "AI・外部ツールからの操作を受け付ける");
    h.state_mut().shutdown();
    input.join().unwrap();
    let again = fx.app(vec![dongle(true)]);
    let port = again.api_port().expect("起動した時点で受け付けている");
    assert_eq!(
        call(port, "status", serde_json::json!({})).unwrap()["state"],
        "idle"
    );
}

/// 状態が続けて変わっても、描き直しを頼むのは 1 回の描き直しにつき 1 回だけ。
#[test]
fn a_burst_of_changes_asks_for_one_repaint() {
    let bell = RepaintBell::default();
    assert_eq!(bell.ring(), Some(Duration::from_millis(33)));
    assert_eq!(bell.ring(), None);
    assert_eq!(bell.ring(), None);
    bell.painted(true);
    assert_eq!(bell.ring(), Some(Duration::from_millis(33)));
    // 他のウィンドウの後ろにあるときは、ゆっくり描く
    bell.painted(false);
    assert_eq!(bell.ring(), Some(Duration::from_millis(200)));
    assert_eq!(bell.ring(), None);
}

/// 折り返した文の最後の行に、1〜2 文字だけが残らない。行の数は増やさない。
#[test]
fn wrapped_text_does_not_end_with_a_stray_character() {
    use crate::theme;
    use std::cell::RefCell;

    // (最後の行の幅 / 折り返しの幅, 行の数) を、普通の折り返しと整えた折り返しの順に入れる
    let seen = RefCell::new(Vec::new());
    // アプリと同じフォントを入れる (Windows 向けのビルドには、egui の内蔵フォントが入っていない)
    let builder = Harness::builder()
        .allow_missing_glyphs()
        .with_context_setup(crate::setup_style);
    let mut harness = builder.build_ui(|ui| {
        let font = theme::regular(13.5);
        let color = egui::Color32::WHITE;
        let measure = |text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_string(), font.clone(), color)
                .size()
                .x
        };
        let text = "aaaa bbbb cccc dddd eeee ffff gggg hhhh i";
        // 最後の 1 文字だけが次の行に落ちる幅 (行末の空白までは収まる)
        let width = measure("aaaa bbbb cccc dddd eeee ffff gggg hhhh ") + 1.0;
        let plain = ui
            .painter()
            .layout(text.to_string(), font.clone(), color, width);
        let tidy = theme::wrapped(ui, text, font.clone(), color, width);
        // わざと改行して短くした行は、そのままにする
        let untouched = theme::wrapped(ui, "aaaa bbbb cccc\ndddd", font.clone(), color, width);
        let summary = |galley: &egui::Galley| {
            let last = galley.rows.last().map_or(0.0, |row| row.row.size.x);
            (last / width, galley.rows.len(), galley.size().x)
        };
        *seen.borrow_mut() = vec![summary(&plain), summary(&tidy), summary(&untouched)];
    });
    harness.run();
    drop(harness);
    let seen = seen.into_inner();
    let (plain, tidy, untouched) = (seen[0], seen[1], seen[2]);
    assert_eq!(plain.1, 2, "前提: 普通に折り返すと 2 行になる");
    assert!(plain.0 < 0.1, "前提: 普通に折り返すと最後の行が短い");
    assert_eq!(tidy.1, 2, "行の数は増やさない");
    assert!(tidy.0 >= 0.2, "最後の行が短いまま: {tidy:?}");
    assert!(tidy.2 < plain.2, "少し手前で折り返している");
    assert_eq!(untouched.1, 2);
    assert!(
        untouched.0 < 0.2,
        "改行で区切った行まで詰め直している: {untouched:?}"
    );
}
