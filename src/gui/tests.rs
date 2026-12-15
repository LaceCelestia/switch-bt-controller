//! 画面の操作テスト。偽の接続を使い、ウィンドウは出さずに部品をクリックして確かめる。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;

use switch_bt_controller::logger::LogLines;
use switch_bt_controller::mapping::{Inputs, JoySnapshot, Mapping};
use switch_bt_controller::msg::ConsoleMsg;
use switch_bt_controller::procon::{Buttons, Kind};

use crate::app::{DeviceEntry, GuiApp, choose_device};
use crate::session;
use crate::worker::{self, Scan, Shared, Worker};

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

    fn app(&self, devices: Vec<DeviceEntry>) -> GuiApp {
        *self.devices.lock().unwrap() = devices;
        let (received, devices) = (self.received.clone(), self.devices.clone());
        GuiApp::new(
            self.dir.clone(),
            LogLines::default(),
            Box::new(move |opts| session::fake(opts, Duration::ZERO, received.clone())),
            Box::new(move || Ok(devices.lock().unwrap().clone())),
        )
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
        .with_size(egui::vec2(1000.0, 680.0))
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
    let input = worker::spawn(shared.clone(), None);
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
    assert_eq!(shared.lock().unwrap().capture, Some(true));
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
    h.state_mut().set_kind(Kind::JoyConL);
    h.run_steps(2);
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
    let ok = h.ctx.fonts_mut(|f| {
        f.has_glyphs(
            &egui::FontId::proportional(14.0),
            "接続切断未設定割り当て確認十字押込遊び他前面",
        )
    });
    assert!(ok);
    // DualSense のボタンの記号と矢印も、同じフォントで出せる
    for symbol in ["□", "×", "○", "△", "↑", "↓", "←", "→", "＋", "－"] {
        let ok = h
            .ctx
            .fonts_mut(|f| f.has_glyphs(&egui::FontId::proportional(14.0), symbol));
        assert!(ok, "{symbol} を表示できません");
    }
}
