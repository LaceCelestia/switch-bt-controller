//! 画面本体。左に接続まわりの操作、右にキーコンフィグとコントローラーの図を置く。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, Layout, Margin, RichText, Role, Sense, Stroke, WidgetInfo, vec2,
};

use switch_bt_controller::engine::{Phase, Start};
use switch_bt_controller::gamepad::JoyModel;
use switch_bt_controller::logger::LogLines;
use switch_bt_controller::mapping::{Class, Dir, Mapping, PadState, Source, Target};
use switch_bt_controller::mixer::{Capture, Captured, Shared};
use switch_bt_controller::msg::ConsoleMsg;
use switch_bt_controller::notify::Notifier;
use switch_bt_controller::procon::{Buttons, Kind};
use switch_bt_controller::service::{Config, DeviceEntry, Lister, Service, Snapshot};
use switch_bt_controller::session::Starter;
use switch_bt_controller::storage::WakeController;
use switch_bt_controller::wake::Outcome;
use switch_bt_controller::{api, http};

use crate::clipboard;
use crate::labels::{source_label, target_label};
use crate::pad_view::{PadView, target_active};
use crate::settings::{Settings, ThemeChoice};
use crate::theme::{self, Palette, bold, regular};

/// 画面のボタンから押すときの長さ
const TAP: Duration = Duration::from_millis(150);

/// 左の操作欄の幅
const SIDE_WIDTH: f32 = 300.0;
/// 割り当て表の 1 行の高さ、操作の名前の幅、マス同士の間隔
const ROW_HEIGHT: f32 = 28.0;
const ROW_LABEL: f32 = 84.0;
const CELL_GAP: f32 = 4.0;
/// 割り当て表 1 つの幅の下限 (見出しの「パッド (Xbox 系)」がマスの幅に収まる大きさ) と、
/// コントローラーの図の幅の下限。両方を置けないほど狭いときは、図を出さずに表を広く使う
const TABLE_MIN: f32 = 276.0;
const PAD_VIEW_MIN: f32 = 240.0;

fn device_label(d: &DeviceEntry) -> String {
    let mut s = format!("{:04X}:{:04X} {}", d.id.0, d.id.1, d.name);
    if !d.usable {
        s.push_str(" (WinUSB ではありません)");
    }
    s
}

/// 起動確認 (`--self-test`): 画面を出し、偽の接続でひと通り動かしてから自分で閉じる。
pub struct SelfTest {
    pub passed: Arc<AtomicBool>,
    /// 偽の接続が受け取った入力
    pub received: Arc<Mutex<Vec<ConsoleMsg>>>,
    frames: u32,
    started: Instant,
    stage: u8,
}

impl SelfTest {
    pub fn new(passed: Arc<AtomicBool>, received: Arc<Mutex<Vec<ConsoleMsg>>>) -> SelfTest {
        SelfTest {
            passed,
            received,
            frames: 0,
            started: Instant::now(),
            stage: 0,
        }
    }
}

/// 画面の保存 (`--screenshot`): 画面が落ち着いたら PNG に書き出して自分で閉じる。
pub struct Shot {
    path: PathBuf,
    frames: u32,
    started: Instant,
    asked: bool,
    image: Arc<Mutex<Option<Arc<egui::ColorImage>>>>,
}

impl Shot {
    pub fn new(path: PathBuf) -> Shot {
        Shot {
            path,
            frames: 0,
            started: Instant::now(),
            asked: false,
            image: Arc::default(),
        }
    }
}

/// 見本の表示 (`--demo`): 偽の接続につなぎ、いくつか入力を入れた状態にする。
#[derive(Default)]
pub struct Demo {
    frames: u32,
    stage: u8,
    /// 入力を入れ終えた時刻
    done: Option<Instant>,
}

/// 描き直しの頼み方。接続の状態、入力、ログが変わるたびに鳴らされるが、
/// 1 回の描き直しにつき 1 回だけ頼む (頼んだきり描かれない間に、頼みごとを溜めない)。
#[derive(Clone, Default)]
pub struct RepaintBell {
    /// 描き直しを頼んであって、まだ描いていない
    pending: Arc<AtomicBool>,
    /// このウィンドウが他のウィンドウの後ろにある
    background: Arc<AtomicBool>,
}

impl RepaintBell {
    /// 何かが変わった。描き直しを頼むべきなら、それまでの待ち時間を返す。
    /// 入力の様子は、前面にあるときは毎秒 30 回まで、他のウィンドウの後ろでは毎秒 5 回まで描く。
    pub fn ring(&self) -> Option<Duration> {
        if self.pending.swap(true, Ordering::AcqRel) {
            return None;
        }
        let background = self.background.load(Ordering::Relaxed);
        Some(Duration::from_millis(if background { 200 } else { 33 }))
    }

    /// 描き直しが始まった。ここから先の変化は、次の描き直しで出す。
    pub fn painted(&self, focused: bool) {
        self.pending.store(false, Ordering::Release);
        self.background.store(!focused, Ordering::Relaxed);
    }
}

/// 描画に使う、入力スレッドと共有している状態の写し。
struct View {
    mapping: Mapping,
    active: Vec<Source>,
    state: PadState,
    pad_label: Option<String>,
    /// ゲームパッドの列に出す割り当ての種類
    pad_class: Class,
    /// Xbox 系以外のパッドの機種 (ボタンの呼び名を合わせる)
    joy_model: JoyModel,
}

/// 割り当て表の 1 行と、行のまとまり。
struct Row {
    target: Target,
    label: String,
}

struct Group {
    /// まとまりの見出し。空なら出さない
    title: &'static str,
    rows: Vec<Row>,
}

fn dir_label(dir: Dir) -> &'static str {
    match dir {
        Dir::Up => "↑ 上",
        Dir::Down => "↓ 下",
        Dir::Left => "← 左",
        Dir::Right => "→ 右",
    }
}

/// 表の左の列と右の列に出す操作。Pro コントローラーは、左手側と右手側に分ける。
fn groups(kind: Kind) -> [Vec<Group>; 2] {
    let button = |name: &str| Buttons::lookup(name, kind).ok().map(Target::Button);
    let buttons = |names: &[&str]| Group {
        title: "",
        rows: names
            .iter()
            .filter_map(|n| button(n))
            .map(|target| Row {
                target,
                label: target_label(target),
            })
            .collect(),
    };
    let stick = |right: bool| {
        let mut rows: Vec<Row> = Dir::ALL
            .iter()
            .map(|&dir| Row {
                target: Target::Stick { right, dir },
                label: dir_label(dir).to_string(),
            })
            .collect();
        rows.extend(
            button(if right { "rstick" } else { "lstick" }).map(|target| Row {
                target,
                label: "押し込み".to_string(),
            }),
        );
        Group {
            title: if right {
                "R スティック"
            } else {
                "L スティック"
            },
            rows,
        }
    };
    let dpad = || Group {
        title: "十字ボタン",
        rows: [
            ("up", Dir::Up),
            ("down", Dir::Down),
            ("left", Dir::Left),
            ("right", Dir::Right),
        ]
        .iter()
        .filter_map(|(name, dir)| {
            Some(Row {
                target: button(name)?,
                label: dir_label(*dir).to_string(),
            })
        })
        .collect(),
    };
    match kind {
        Kind::Pro => [
            vec![
                buttons(&["l", "zl"]),
                stick(false),
                dpad(),
                buttons(&["minus", "capture"]),
            ],
            vec![
                buttons(&["r", "zr"]),
                buttons(&["a", "b", "x", "y"]),
                stick(true),
                buttons(&["plus", "home"]),
            ],
        ],
        Kind::JoyConL => [
            vec![
                buttons(&["l", "zl"]),
                buttons(&["sl", "sr"]),
                buttons(&["minus", "capture"]),
            ],
            vec![stick(false), dpad()],
        ],
        Kind::JoyConR => [
            vec![
                buttons(&["r", "zr"]),
                buttons(&["a", "b", "x", "y"]),
                buttons(&["sl", "sr"]),
            ],
            vec![stick(true), buttons(&["plus", "home"])],
        ],
    }
}

/// 割り当て表のゲームパッドの列の見出し。どのパッドの割り当てを出しているかを添える。
fn pad_column_title(view: &View) -> &'static str {
    match (view.pad_class, view.joy_model.name()) {
        (Class::Joy, Some(name)) => name,
        (Class::Joy, None) => "パッド (その他)",
        _ => "パッド (Xbox 系)",
    }
}

/// 割り当て表から、その操作に割り当てたキーの名前を探す (案内に使う)。
fn key_hint(mapping: &Mapping, name: &str) -> String {
    let Ok(b) = Buttons::lookup(name, mapping.kind()) else {
        return String::new();
    };
    let target = Target::Button(b);
    match mapping
        .sources_of(target)
        .into_iter()
        .find(|s| s.is_keyboard())
    {
        // 操作の名前とキーの名前が行をまたいで離れないよう、間は改行しない空白にする
        Some(s) => format!(
            "{}\u{a0}({})",
            target_label(target),
            source_label(s, JoyModel::Other)
        ),
        None => target_label(target),
    }
}

/// 画面が受け取ったキーを Windows の仮想キーコードにする (Windows 以外での確認用)。
fn vk_of(key: egui::Key) -> Option<u16> {
    use egui::Key;
    Some(match key {
        Key::ArrowUp => 0x26,
        Key::ArrowDown => 0x28,
        Key::ArrowLeft => 0x25,
        Key::ArrowRight => 0x27,
        Key::Escape => 0x1B,
        Key::Tab => 0x09,
        Key::Backspace => 0x08,
        Key::Enter => 0x0D,
        Key::Space => 0x20,
        Key::Insert => 0x2D,
        Key::Delete => 0x2E,
        Key::Home => 0x24,
        Key::End => 0x23,
        Key::PageUp => 0x21,
        Key::PageDown => 0x22,
        other => {
            let name = other.name().as_bytes();
            match name {
                [c @ (b'A'..=b'Z' | b'0'..=b'9')] => *c as u16,
                _ => return None,
            }
        }
    })
}

/// ログの 1 行の色。
fn log_color(p: &Palette, line: &str) -> Color32 {
    if line.starts_with("[エラー]") {
        p.bad
    } else if line.starts_with("[警告]") {
        p.warn
    } else {
        p.weak
    }
}

/// AI のアプリ (Claude Desktop など) の設定に貼り付ける、MCP サーバーの登録内容。
fn mcp_config(port: u16) -> String {
    let name = if cfg!(windows) {
        "switch-bt-controller.exe"
    } else {
        "switch-bt-controller"
    };
    // コマンドライン版は、この画面付き版と同じ場所にある
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| Some(p.parent()?.join(name)))
        .unwrap_or_else(|| PathBuf::from(name));
    let mut args = vec!["mcp".to_string()];
    if port != api::DEFAULT_PORT {
        args.extend(["--port".to_string(), port.to_string()]);
    }
    let config = serde_json::json!({
        "mcpServers": {
            api::APP: { "command": exe.display().to_string(), "args": args }
        }
    });
    serde_json::to_string_pretty(&config).unwrap_or_default()
}

pub struct GuiApp {
    /// 接続と入力の処理 (AI・外部ツール向けの受付口と共用)
    service: Arc<Service>,
    settings: Settings,
    logs: LogLines,
    /// 割り当てる入力を待っているマス (操作, 待っている入力の種類)
    capture: Option<(Target, Capture)>,
    /// AI・外部ツール向けの受付口。受け付けていなければ None
    api: Option<http::Server>,
    api_error: Option<String>,
    /// MCP の設定をコピーした時刻 (しばらく「コピーしました」と出す)
    copied: Option<Instant>,
    /// 起こすときのコントローラーを登録できなかった理由
    wake_error: Option<String>,
    /// クリップボードの文字を読む関数 (テストでは差し替える)
    pub paste: fn() -> Option<String>,
    bell: RepaintBell,
    pub self_test: Option<SelfTest>,
    pub shot: Option<Shot>,
    pub demo: Option<Demo>,
    renderer_logged: bool,
    size_checked: bool,
}

impl GuiApp {
    pub fn new(base: PathBuf, logs: LogLines, starter: Starter, lister: Lister) -> GuiApp {
        let settings = Settings::load(&base.join("gui-settings.txt"));
        let mut config = Config::new(base, settings.kind);
        config.device = settings.device;
        let service = Service::new(config, starter, lister);
        service.shared().lock().unwrap().background_keys = settings.background_keys;
        let mut app = GuiApp {
            service,
            settings,
            logs,
            capture: None,
            api: None,
            api_error: None,
            copied: None,
            wake_error: None,
            paste: clipboard::paste,
            bell: RepaintBell::default(),
            self_test: None,
            shot: None,
            demo: None,
            renderer_logged: false,
            size_checked: false,
        };
        if app.settings.api {
            app.start_api();
        }
        app
    }

    /// 接続の状態、入力、ログが変わったときだけ描き直すようにし、配色の設定を反映する。
    /// (操作が無い間は何も描かないので、待機中の負荷がほぼ無くなる)
    pub fn attach(&self, ctx: &egui::Context, log_bell: &Notifier) {
        ctx.set_theme(self.settings.theme.preference());
        let (ctx, bell) = (ctx.clone(), self.bell.clone());
        let ring = move || {
            if let Some(wait) = bell.ring() {
                ctx.request_repaint_after(wait);
            }
        };
        self.service.notifier().set(ring.clone());
        log_bell.set(ring);
    }

    /// 入力スレッドと共有する状態。
    pub fn shared(&self) -> Arc<Mutex<Shared>> {
        self.service.shared()
    }

    fn save_settings(&self) {
        self.settings
            .save(&self.service.base().join("gui-settings.txt"));
    }

    pub fn set_kind(&mut self, kind: Kind) {
        if kind != self.settings.kind && self.service.set_kind(kind) {
            self.settings.kind = kind;
            self.save_settings();
            self.capture = None;
        }
    }

    fn start_api(&mut self) {
        match http::Server::start(self.service.clone(), self.settings.api_port) {
            Ok(server) => {
                log::info!(
                    "AI・外部ツールからの操作を受け付けます (http://127.0.0.1:{})",
                    server.port()
                );
                self.api = Some(server);
            }
            Err(e) => {
                self.api_error = Some(format!(
                    "受付を始められません (ポート {}): {e}",
                    self.settings.api_port
                ));
            }
        }
    }

    /// AI・外部ツールからの操作を受け付けるかどうかを切り替える。
    pub fn set_api(&mut self, on: bool) {
        self.settings.api = on;
        self.save_settings();
        self.api_error = None;
        if self.api.take().is_some() {
            // 受付を止めたら、AI が押したままにしていた入力も離す
            self.service.stop_scripts();
            log::info!("AI・外部ツールからの操作の受付を止めました");
        }
        if on {
            self.start_api();
        }
    }

    /// 受付口のポート番号 (受け付けていなければ None)。
    pub fn api_port(&self) -> Option<u16> {
        self.api.as_ref().map(http::Server::port)
    }

    pub fn begin_capture(&mut self, target: Target, capture: Capture) {
        self.capture = Some((target, capture));
        let shared = self.shared();
        let mut sh = shared.lock().unwrap();
        sh.capture = Some(capture);
        sh.captured = None;
        sh.wake();
    }

    pub fn cancel_capture(&mut self) {
        self.capture = None;
        let shared = self.shared();
        let mut sh = shared.lock().unwrap();
        sh.capture = None;
        sh.captured = None;
    }

    /// 入力スレッドが見つけた入力を、待っていたマスに割り当てる。
    fn poll_capture(&mut self) {
        let captured = self.shared().lock().unwrap().captured.take();
        let (Some(captured), Some((target, _))) = (captured, self.capture) else {
            return;
        };
        self.capture = None;
        if let Captured::Source(source) = captured {
            self.service.edit_mapping(|m| m.assign(source, target));
        }
    }

    pub fn connect(&mut self, start: Start) {
        // ドングルに問題があるときは始まらない (何が問題かは案内に出ている)
        let _ = self.service.connect(start);
    }

    /// スリープ中の Switch 2 を起こして、つなぐ。
    pub fn wake(&mut self) {
        if let Err(e) = self.service.wake(self.settings.wake_unlock) {
            log::warn!("{e}");
        }
    }

    /// クリップボードにあるアドレスを、起こすときにまねるコントローラーとして登録する。
    fn register_copied_address(&mut self) {
        let controller = (self.paste)()
            .as_deref()
            .and_then(WakeController::from_address);
        self.wake_error = match controller {
            Some(c) => self.service.set_wake_controller(Some(c)).err(),
            None => Some(
                "クリップボードにアドレスがありません。11:22:33:44:55:66 の形のアドレスをコピーしてから押してください。"
                    .to_string(),
            ),
        };
    }

    pub fn disconnect(&mut self) {
        self.service.disconnect();
    }

    /// 画面のボタンから、ボタンを短く押す。
    fn tap(&mut self, names: &[&str]) {
        let until = Instant::now() + TAP;
        let kind = self.settings.kind;
        let shared = self.shared();
        let mut sh = shared.lock().unwrap();
        for name in names {
            if let Ok(b) = Buttons::lookup(name, kind) {
                sh.taps.push((b, until));
            }
        }
        sh.wake();
    }

    /// 終了するとき: 受付を止め、接続を切り、入力スレッドを止める。
    pub fn shutdown(&mut self) {
        self.api = None;
        self.service.shutdown();
    }

    /// キー入力は Switch の操作に使うので、画面の部品 (ボタンの決定やフォーカス移動) には渡さない。
    /// Windows 以外では、ここで受け取ったキーをキーボード入力として使う。
    pub fn filter_keys(&mut self, raw: &mut egui::RawInput) {
        let shared = self.shared();
        let mut sh = shared.lock().unwrap();
        for event in &raw.events {
            match event {
                egui::Event::Key { key, pressed, .. } => {
                    if let Some(vk) = vk_of(*key) {
                        if *pressed {
                            sh.gui_keys.insert(vk);
                        } else {
                            sh.gui_keys.remove(&vk);
                        }
                    }
                }
                egui::Event::WindowFocused(false) => sh.gui_keys.clear(),
                _ => {}
            }
        }
        drop(sh);
        raw.events
            .retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_)));
    }

    fn view(&self) -> View {
        let shared = self.shared();
        let sh = shared.lock().unwrap();
        View {
            mapping: sh.mapping.clone(),
            active: sh.active.clone(),
            state: sh.state,
            pad_label: sh.pad_label.clone(),
            pad_class: sh.pad_class,
            joy_model: sh.joy_ids.map_or(JoyModel::Other, JoyModel::from_ids),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        self.bell.painted(ui.input(|i| i.focused));
        self.poll_capture();
        let snap = self.service.snapshot();
        let view = self.view();
        let p = theme::palette(ui);

        egui::Panel::left("side")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(SIDE_WIDTH)
            .frame(
                egui::Frame::new()
                    .fill(p.side)
                    .inner_margin(Margin::same(14)),
            )
            .show(ui, |ui| self.side_panel(ui, &snap, &view));
        egui::Panel::bottom("log")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(if self.settings.log_open { 176.0 } else { 36.0 })
            .frame(egui::Frame::new().fill(p.bg).inner_margin(Margin {
                left: 18,
                right: 18,
                top: 0,
                bottom: 10,
            }))
            .show(ui, |ui| self.log_panel(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg).inner_margin(Margin {
                left: 18,
                right: 18,
                top: 14,
                bottom: 6,
            }))
            .show(ui, |ui| self.mapping_panel(ui, &snap, &view));
        self.automate(ui.ctx(), &snap);
    }

    /// 今やることの案内。
    fn guide(&self, snap: &Snapshot, view: &View) -> String {
        const CHANGE_GRIP: &str = "Switch の HOME メニューで「コントローラー」→「持ちかた/順番を変える」を開いてください。";
        let Some(status) = &snap.status else {
            // ドングルの準備ができていなければ、まずそれを知らせる
            if let Some(problem) = snap.device_problem() {
                return problem;
            }
            return if snap.can_wake() {
                "「接続」で、前回の Switch へつなぎます。スリープ中の Switch 2 は、その下のボタンで起こせます。"
                    .to_string()
            } else if snap.paired {
                "「接続」で、前回ペアリングした Switch へつなぎます。Switch の電源を入れておいてください。"
                    .to_string()
            } else {
                format!("「接続」を押す前に、{CHANGE_GRIP}")
            };
        };
        if snap.stopping {
            return String::new();
        }
        match status.phase {
            Phase::Starting => {
                "ドングルにファームウェアを読み込んでいます。数秒かかります。".to_string()
            }
            Phase::Waking => {
                "登録したコントローラーの信号を送っています。つながるまで 10 秒ほどかかります。"
                    .to_string()
            }
            Phase::Searching => {
                "Switch 2 をスリープにしてから、登録してあるプロコン2 をドングルの近くに置いて、HOME ボタンを押してください。見つかると自動で登録します。"
                    .to_string()
            }
            Phase::Pairing => CHANGE_GRIP.to_string(),
            Phase::Connecting | Phase::Handshake if status.refused => {
                "つながった直後に、Switch 側から切られています。プロコン2 など、ほかのコントローラーがつながっていたら、そのシンクロボタンを 1 回短く押して切ってください。自動でつなぎ直します。"
                    .to_string()
            }
            Phase::Connecting if status.wake == Some(Outcome::NoAnswer) => {
                "起動信号に反応がありませんでした。もう起きているかもしれないので、つなぎに行っています。つながらないときは、ドングルを Switch に近づけてやり直してください。"
                    .to_string()
            }
            Phase::Connecting if status.wake.is_none() && snap.can_wake() => {
                "Switch の電源が入っていて近くにあるか確認してください。スリープ中の Switch 2 は「スリープから起こす」で起こせます。"
                    .to_string()
            }
            Phase::Connecting => {
                "Switch の電源が入っていて近くにあるか確認してください。つながらないときは、切断して「ペアリングし直す」を試してください。"
                    .to_string()
            }
            Phase::Handshake => String::new(),
            Phase::Ready { .. } if status.registering => match snap.kind {
                Kind::Pro => format!(
                    "「持ちかた/順番を変える」の画面では、{} と {} を同時に押し、{} で閉じてください。",
                    key_hint(&view.mapping, "l"),
                    key_hint(&view.mapping, "r"),
                    key_hint(&view.mapping, "a"),
                ),
                _ => format!(
                    "「持ちかた/順番を変える」の画面では、{} と {} を同時に押すと横持ちの 1 本として登録されます。",
                    key_hint(&view.mapping, "sl"),
                    key_hint(&view.mapping, "sr"),
                ),
            },
            Phase::Ready { .. } => {
                "キーボードやゲームパッドの入力を Switch へ送っています。".to_string()
            }
        }
    }

    fn side_panel(&mut self, ui: &mut egui::Ui, snap: &Snapshot, view: &View) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                self.brand(ui);
                self.status_card(ui, snap, view);
                self.connect_buttons(ui, snap);
                self.controller_card(ui, snap);
                // 起こす相手は、ペアリング済みの Switch
                if snap.paired {
                    self.wake_card(ui, snap);
                }
                self.api_card(ui);
                self.settings_card(ui);
            });
    }

    fn brand(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
            theme::logo(ui.painter(), rect, p);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(
                    RichText::new("Switch BT Controller")
                        .font(bold(15.0))
                        .color(p.text),
                );
                ui.label(
                    RichText::new(concat!("バージョン ", env!("CARGO_PKG_VERSION")))
                        .font(regular(11.0))
                        .color(p.faint),
                );
            });
        });
    }

    /// 接続の状態と、今やることの案内。
    fn status_card(&mut self, ui: &mut egui::Ui, snap: &Snapshot, view: &View) {
        let p = theme::palette(ui);
        let idle = snap.status.is_none();
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            let (color, busy) = match snap.phase() {
                _ if snap.stopping => (p.faint, false),
                None => (p.faint, false),
                Some(Phase::Ready { .. }) => (p.good, false),
                Some(_) => (p.warn, true),
            };
            // つないでいる途中は、丸の周りをゆっくり明滅させる
            let pulse = if busy {
                ui.ctx().request_repaint_after(Duration::from_millis(80));
                (ui.input(|i| i.time) * 3.0).sin() as f32 * 0.5 + 0.5
            } else {
                0.5
            };
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(18.0, 22.0), Sense::hover());
                theme::status_dot(ui.painter(), rect.center(), color, pulse);
                ui.label(RichText::new(snap.label()).font(bold(16.0)).color(p.text));
            });
            let guide = self.guide(snap, view);
            if !guide.is_empty() {
                let color = if idle && snap.device_problem().is_some() {
                    p.warn
                } else {
                    p.weak
                };
                theme::text_block(ui, &guide, regular(13.5), color);
            }
            if snap.registering() {
                ui.add_space(2.0);
                ui.label(
                    RichText::new("画面のボタンでも押せます")
                        .small()
                        .color(p.faint),
                );
                ui.horizontal(|ui| match snap.kind {
                    Kind::Pro => {
                        if ui.button("L+R を押す").clicked() {
                            self.tap(&["l", "r"]);
                        }
                        if ui.button("A を押す").clicked() {
                            self.tap(&["a"]);
                        }
                    }
                    kind => {
                        if ui.button("SL+SR を押す").clicked() {
                            self.tap(&["sl", "sr"]);
                        }
                        // 横持ちでは、右側に来るボタンが A になる
                        let a = if kind == Kind::JoyConL { "down" } else { "x" };
                        if ui.button("A (横持ち) を押す").clicked() {
                            self.tap(&[a]);
                        }
                    }
                });
            }
            if let Some(e) = &snap.error {
                theme::text_block(ui, e, regular(13.5), p.bad);
            }
        });
    }

    fn connect_buttons(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let p = theme::palette(ui);
        let size = vec2(ui.available_width(), 40.0);
        if snap.status.is_none() {
            if theme::primary_button(ui, "接続", size).clicked() {
                self.connect(Start::Auto);
            }
            if snap.can_wake()
                && theme::side_button(ui, "スリープから起こして接続", p.text, vec2(size.x, 34.0))
                    .on_hover_text("スリープ中の Switch 2 を起こしてから、つなぎます")
                    .clicked()
            {
                self.wake();
            }
            if snap.paired
                && theme::side_button(ui, "ペアリングし直す", p.weak, vec2(size.x, 30.0))
                    .on_hover_text(
                        "Switch 側の登録が消えたときや、別の Switch につなぐときに使います",
                    )
                    .clicked()
            {
                self.connect(Start::Pair);
            }
        } else {
            // つなぎに行って返事が無いときは、その場で起こせる (すぐ切られるときは、もう起きている)
            let waiting = snap.phase() == Some(&Phase::Connecting) && !snap.stopping;
            let refused = snap.status.as_ref().is_some_and(|s| s.refused);
            if waiting
                && !refused
                && snap.can_wake()
                && theme::primary_button(ui, "スリープから起こす", size).clicked()
            {
                self.wake();
            }
            let stop = match snap.phase() {
                Some(Phase::Searching) => "中止",
                _ => "切断",
            };
            let stop = egui::Button::new(RichText::new(stop).font(bold(15.0)).color(p.text))
                .corner_radius(9.0)
                .stroke(Stroke::new(1.0, p.line));
            let clicked = ui
                .add_enabled_ui(!snap.stopping, |ui| ui.add_sized(size, stop).clicked())
                .inner;
            if clicked {
                self.disconnect();
            }
        }
    }

    /// コントローラーの種類と、使うドングル。
    fn controller_card(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let p = theme::palette(ui);
        let idle = snap.status.is_none();
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::caption(ui, "コントローラーの種類");
            let mut kind = snap.kind;
            ui.add_enabled_ui(idle, |ui| {
                theme::segmented(
                    ui,
                    "kind",
                    &mut kind,
                    &[
                        (Kind::Pro, "Pro"),
                        (Kind::JoyConL, "Joy-Con L"),
                        (Kind::JoyConR, "Joy-Con R"),
                    ],
                )
            });
            if kind != snap.kind {
                self.set_kind(kind);
            }

            ui.add_space(4.0);
            let mut refresh = false;
            let label = ui
                .horizontal(|ui| {
                    let label = theme::caption(ui, "ドングル");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(idle, |ui| {
                            refresh = ui
                                .add(egui::Button::new(RichText::new("再検索").small()).small())
                                .clicked();
                        });
                    });
                    label
                })
                .inner;
            let mut device = snap.device;
            let selected = match device {
                None => "自動".to_string(),
                Some(id) => match snap.devices.iter().find(|d| d.id == id) {
                    Some(d) => device_label(d),
                    None => format!("{:04X}:{:04X} (見つかりません)", id.0, id.1),
                },
            };
            ui.add_enabled_ui(idle, |ui| {
                egui::ComboBox::from_id_salt("device")
                    .width(ui.available_width())
                    .truncate()
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut device, None, "自動");
                        for d in &snap.devices {
                            ui.selectable_value(&mut device, Some(d.id), device_label(d));
                        }
                    })
                    .response
                    .labelled_by(label.id);
            });
            if device != snap.device {
                self.settings.device = device;
                self.save_settings();
                self.service.set_device(device);
            }
            if refresh {
                self.service.refresh_devices();
            }
        });
    }

    /// スリープ中の Switch 2 を起こすための準備。
    fn wake_card(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let p = theme::palette(ui);
        let idle = snap.status.is_none();
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::caption(ui, "スリープから起こす (Switch 2)");
            if let Some(controller) = &snap.wake_controller {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(controller.label())
                            .font(regular(13.5))
                            .color(p.text),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let clear = egui::Button::new(RichText::new("登録を消す").small()).small();
                        if ui.add_enabled(idle, clear).clicked() {
                            self.wake_error = self.service.set_wake_controller(None).err();
                        }
                    });
                });
                let mut unlock = self.settings.wake_unlock;
                if theme::switch_row(ui, &mut unlock, "起こしたあと A を 1 回押して\nロック画面を閉じる")
                    .changed()
                {
                    self.settings.wake_unlock = unlock;
                    self.save_settings();
                }
            } else {
                theme::text_block(
                    ui,
                    "Switch 2 に登録してあるプロコン2 の信号をまねて起こします。最初に 1 回だけ、プロコン2 を登録してください。",
                    regular(12.5),
                    p.weak,
                );
                ui.add_enabled_ui(idle, |ui| {
                    let width = ui.available_width();
                    let find = egui::Button::new("プロコン2 を探して登録");
                    if ui.add_sized([width, 30.0], find).clicked() {
                        self.wake_error = self.service.find_controller().err();
                    }
                    let paste =
                        egui::Button::new(RichText::new("コピーしたアドレスで登録").small());
                    if ui
                        .add_sized([width, 24.0], paste)
                        .on_hover_text(
                            "プロコン2 の Bluetooth アドレスが分かっているときに使います。\nアドレス (例: 11:22:33:44:55:66) をコピーしてから押してください。",
                        )
                        .clicked()
                    {
                        self.register_copied_address();
                    }
                });
            }
            if let Some(e) = &self.wake_error {
                theme::text_block(ui, e, regular(12.5), p.bad);
            }
        });
    }

    /// AI や外部ツールからの操作の受付。
    fn api_card(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::caption(ui, "AI 連携");
            let mut on = self.settings.api;
            if theme::switch_row(ui, &mut on, "AI・外部ツールからの\n操作を受け付ける").changed() {
                self.set_api(on);
            }
            let small = |ui: &mut egui::Ui, text: &str, color: Color32| {
                theme::text_block(ui, text, regular(11.5), color)
            };
            if let Some(port) = self.api_port() {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 3.5, p.good);
                    ui.label(
                        RichText::new(format!("http://127.0.0.1:{port}"))
                            .monospace()
                            .color(p.text),
                    );
                });
                let activity = self.service.activity();
                match &activity.last {
                    Some((_, what)) => small(
                        ui,
                        &format!("最後の操作: {what} (計 {} 回)", activity.count),
                        p.weak,
                    ),
                    None => small(ui, "まだ操作は届いていません", p.faint),
                };
                let copied = self
                    .copied
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(2));
                let text = if copied {
                    "コピーしました"
                } else {
                    "MCP の設定をコピー"
                };
                let copy = egui::Button::new(RichText::new(text).small());
                if ui
                    .add_sized([ui.available_width(), 26.0], copy)
                    .on_hover_text(
                        "Claude Desktop などの設定ファイルの mcpServers に貼り付ける内容をコピーします。\n使い方は docs/ai.md にあります。",
                    )
                    .clicked()
                {
                    let config = mcp_config(port);
                    if clipboard::copy(&config) {
                        log::info!(
                            "MCP の設定をコピーしました。AI アプリの設定 (mcpServers) に貼り付けてください"
                        );
                        self.copied = Some(Instant::now());
                        // 2 秒たったら、ボタンの文字を戻す
                        ui.ctx()
                            .request_repaint_after(Duration::from_millis(2100));
                    } else {
                        // コピーできなくても、ログから写せるようにする
                        log::warn!(
                            "クリップボードにコピーできませんでした。MCP の設定は次のとおりです:\n{config}"
                        );
                    }
                }
            } else if let Some(e) = &self.api_error {
                small(ui, e, p.bad);
            } else {
                small(
                    ui,
                    "オンにすると、この PC で動く AI や\nスクリプトから操作できます。",
                    p.faint,
                );
            }
        });
    }

    fn settings_card(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::caption(ui, "設定");
            let mut background = self.settings.background_keys;
            if theme::switch_row(
                ui,
                &mut background,
                "他のウィンドウが前面でも\nキーボードで操作する",
            )
            .on_hover_text(
                "オフのときは、このウィンドウが前面のときだけキーボードが効きます。ゲームパッドはいつでも効きます。",
            )
            .changed()
            {
                self.settings.background_keys = background;
                self.save_settings();
                self.shared().lock().unwrap().background_keys = background;
            }
            ui.add_space(2.0);
            let mut choice = self.settings.theme;
            let changed = ui
                .horizontal(|ui| {
                    theme::caption(ui, "配色");
                    theme::segmented(
                        ui,
                        "theme",
                        &mut choice,
                        &[
                            (ThemeChoice::Auto, "自動"),
                            (ThemeChoice::Dark, "ダーク"),
                            (ThemeChoice::Light, "ライト"),
                        ],
                    )
                })
                .inner;
            if changed {
                self.settings.theme = choice;
                self.save_settings();
                ui.ctx().set_theme(choice.preference());
            }
        });
    }

    fn mapping_panel(&mut self, ui: &mut egui::Ui, snap: &Snapshot, view: &View) {
        let p = theme::palette(ui);
        let kind = snap.kind;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("キーコンフィグ")
                    .font(bold(18.0))
                    .color(p.text),
            );
            ui.add_space(4.0);
            let (pad, dot) = match &view.pad_label {
                Some(label) => (format!("ゲームパッド: {label}"), p.good),
                None => ("ゲームパッド: つながっていません".to_string(), p.faint),
            };
            // 右のボタンと重なるほど狭いときは、ゲームパッドの札を出さない
            let buttons = if kind == Kind::Pro { 110.0 } else { 300.0 };
            if theme::chip_width(ui, &pad) + buttons <= ui.available_width() {
                theme::chip(ui, &pad, dot);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("既定に戻す").clicked() {
                    self.cancel_capture();
                    self.service
                        .edit_mapping(|m| *m = Mapping::default_for(kind, false));
                }
                if kind != Kind::Pro && ui.button("横持ち用の既定にする").clicked() {
                    self.cancel_capture();
                    self.service
                        .edit_mapping(|m| *m = Mapping::default_for(kind, true));
                }
            });
        });
        theme::text_block(
            ui,
            "マスをクリックして、割り当てたいキーやボタンを押します。右クリックで解除、Esc で取り消し。変更はすぐ保存されます。",
            regular(11.5),
            p.weak,
        );
        if let Some(notice) = &snap.map_notice {
            theme::text_block(ui, notice, regular(13.5), p.warn);
        }
        ui.add_space(6.0);

        let [left, right] = groups(kind);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                const GAP: f32 = 18.0;
                let total = ui.available_width();
                // 幅に余裕があれば、中央にコントローラーの図を置く
                let spare = total - TABLE_MIN * 2.0 - GAP * 2.0;
                let pad = if spare >= PAD_VIEW_MIN {
                    (total * 0.36).clamp(PAD_VIEW_MIN, 380.0).min(spare)
                } else {
                    0.0
                };
                let gaps = if pad > 0.0 { GAP * 2.0 } else { GAP };
                let table = ((total - pad - gaps) / 2.0).floor();
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = GAP;
                    let column = Layout::top_down(Align::Min);
                    ui.allocate_ui_with_layout(vec2(table, 0.0), column, |ui| {
                        self.binding_table(ui, view, &left, table);
                    });
                    if pad > 0.0 {
                        ui.allocate_ui_with_layout(vec2(pad, 0.0), column, |ui| {
                            self.pad_column(ui, view, kind, pad);
                        });
                    }
                    ui.allocate_ui_with_layout(vec2(table, 0.0), column, |ui| {
                        self.binding_table(ui, view, &right, table);
                    });
                });
            });
    }

    /// コントローラーの図と、その下の設定。
    fn pad_column(&mut self, ui: &mut egui::Ui, view: &View, kind: Kind, width: f32) {
        let p = theme::palette(ui);
        ui.set_width(width);
        // 表の見出しの分だけ下げて、最初の行と上端をそろえる
        ui.add_space(22.0);
        let describe = |target: Target| {
            let names = |class: Class| {
                let list: Vec<String> = view
                    .mapping
                    .sources_of(target)
                    .into_iter()
                    .filter(|s| s.class() == class)
                    .map(|s| source_label(s, view.joy_model))
                    .collect();
                if list.is_empty() {
                    "未設定".to_string()
                } else {
                    list.join(" / ")
                }
            };
            format!(
                "{}\nキーボード: {}\n{}: {}\nクリックして、割り当てたいキーやボタンを押します",
                target_label(target),
                names(Class::Keyboard),
                pad_column_title(view),
                names(view.pad_class),
            )
        };
        const MARGIN: i8 = 12;
        let inner = width - f32::from(MARGIN) * 2.0;
        egui::Frame::new()
            .fill(p.side)
            .corner_radius(12.0)
            .inner_margin(Margin::same(MARGIN))
            .show(ui, |ui| {
                ui.set_width(inner);
                let clicked = PadView {
                    kind,
                    state: &view.state,
                    capturing: self.capture.map(|(target, _)| target),
                    describe: &describe,
                }
                .show(ui, inner);
                if let Some(target) = clicked {
                    if self.capture == Some((target, Capture::Any)) {
                        self.cancel_capture();
                    } else {
                        self.begin_capture(target, Capture::Any);
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("スティックの遊び").small().color(p.weak));
                    // この枠の地は操作欄と同じ色なので、標準の色のままだと、ライトでは
                    // スライダーの溝と数値のマスが地に埋もれて見えない
                    let widgets = &mut ui.visuals_mut().widgets;
                    widgets.inactive.bg_fill = p.field_active;
                    widgets.inactive.weak_bg_fill = p.side_field;
                    let mut percent = (view.mapping.deadzone * 100.0).round() as u32;
                    ui.spacing_mut().slider_width = (ui.available_width() - 74.0).max(40.0);
                    let slider = ui
                        .add(egui::Slider::new(&mut percent, 0..=50).suffix("%"))
                        .on_hover_text(
                            "ゲームパッドのスティックを少し倒しただけでは反応しない範囲",
                        );
                    if slider.changed() {
                        self.service
                            .edit_mapping(|m| m.deadzone = percent as f32 / 100.0);
                    }
                });
            });
        theme::text_block(
            ui,
            "図は、Switch へ送っている入力を表します。\n図のボタンをクリックしても割り当てできます。",
            regular(11.5),
            p.faint,
        );
    }

    /// 割り当ての表 (操作の名前、キーボードのマス、ゲームパッドのマス)。
    fn binding_table(&mut self, ui: &mut egui::Ui, view: &View, groups: &[Group], width: f32) {
        let p = theme::palette(ui);
        ui.set_width(width);
        let cell = ((width - ROW_LABEL - CELL_GAP * 2.0) / 2.0).floor();
        ui.spacing_mut().item_spacing = vec2(CELL_GAP, 4.0);
        ui.spacing_mut().button_padding.x = 5.0;
        ui.horizontal(|ui| {
            ui.add_space(ROW_LABEL + CELL_GAP);
            for title in ["キーボード", pad_column_title(view)] {
                // マスの幅からはみ出しても、表の並びを崩さない
                let (rect, response) = ui.allocate_exact_size(vec2(cell, 18.0), Sense::hover());
                response.widget_info(|| WidgetInfo::labeled(Role::Label, true, title));
                ui.painter().with_clip_rect(rect).text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    title,
                    regular(11.5),
                    p.weak,
                );
            }
        });
        for (i, group) in groups.iter().enumerate() {
            if !group.title.is_empty() {
                ui.add_space(6.0);
                theme::caption(ui, group.title);
            } else if i > 0 {
                ui.add_space(10.0);
            }
            for row in &group.rows {
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(ROW_LABEL, ROW_HEIGHT), Sense::hover());
                    // 今 Switch へ送っている操作は、色を変えて示す
                    let (font, color) = if target_active(&view.state, row.target) {
                        (bold(13.0), p.accent)
                    } else {
                        (regular(13.0), p.text)
                    };
                    ui.painter().text(
                        rect.left_center() + vec2(2.0, 0.0),
                        Align2::LEFT_CENTER,
                        &row.label,
                        font,
                        color,
                    );
                    self.cell(ui, view, row.target, true, cell);
                    self.cell(ui, view, row.target, false, cell);
                });
            }
        }
    }

    /// 割り当て表の 1 マス。
    fn cell(&mut self, ui: &mut egui::Ui, view: &View, target: Target, keyboard: bool, width: f32) {
        let p = theme::palette(ui);
        let class = if keyboard {
            Class::Keyboard
        } else {
            view.pad_class
        };
        let sources: Vec<Source> = view
            .mapping
            .sources_of(target)
            .into_iter()
            .filter(|s| s.class() == class)
            .collect();
        let capturing = self.capture.is_some_and(|(t, capture)| {
            t == target
                && match capture {
                    Capture::Keyboard => keyboard,
                    Capture::Pad => !keyboard,
                    Capture::Any => true,
                }
        });
        let pressed = sources.iter().any(|s| view.active.contains(s));
        let text = if capturing {
            if keyboard {
                "キーを押す…"
            } else {
                "ボタンを押す…"
            }
            .to_string()
        } else if sources.is_empty() {
            "未設定".to_string()
        } else {
            sources
                .iter()
                .map(|s| source_label(*s, view.joy_model))
                .collect::<Vec<_>>()
                .join(" / ")
        };
        let rich = if capturing {
            RichText::new(&text).font(bold(12.5)).color(p.on_accent)
        } else if sources.is_empty() {
            RichText::new(&text).font(regular(12.5)).color(p.faint)
        } else {
            RichText::new(&text).font(regular(12.5)).color(p.text)
        };
        let mut button = egui::Button::new(rich).truncate().corner_radius(6.0);
        if capturing {
            button = button.fill(p.accent_fill);
        } else if pressed {
            button = button
                .fill(p.accent_soft)
                .stroke(Stroke::new(1.0, p.accent));
        }
        let response = ui.add_sized([width, ROW_HEIGHT], button);
        let device = if keyboard {
            "キーボード"
        } else {
            "ゲームパッド"
        };
        let label = format!("{} の{device}: {text}", target_label(target));
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label.clone()));
        if response.clicked() {
            if capturing {
                self.cancel_capture();
            } else {
                self.begin_capture(
                    target,
                    if keyboard {
                        Capture::Keyboard
                    } else {
                        Capture::Pad
                    },
                );
            }
        }
        if response.secondary_clicked() {
            self.cancel_capture();
            self.service.edit_mapping(|m| m.clear(target, class));
        }
    }

    /// ログ。普段は最後の 1 行だけを出し、クリックで開く。
    fn log_panel(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        let open = self.settings.log_open;
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
        response.widget_info(|| WidgetInfo::selected(Role::Button, true, open, "ログ"));
        if response.clicked() {
            self.settings.log_open = !open;
            self.save_settings();
        }
        let lines = self.logs.lock().unwrap();
        {
            let painter = ui.painter();
            if response.hovered() {
                painter.rect_filled(rect, 6.0, p.field);
            }
            theme::chevron(painter, rect.left_center() + vec2(11.0, 0.0), open, p.weak);
            painter.text(
                rect.left_center() + vec2(24.0, 0.0),
                Align2::LEFT_CENTER,
                "ログ",
                bold(11.5),
                p.weak,
            );
            if let (false, Some(last)) = (open, lines.back()) {
                painter.with_clip_rect(rect.shrink2(vec2(6.0, 0.0))).text(
                    rect.left_center() + vec2(58.0, 0.0),
                    Align2::LEFT_CENTER,
                    last,
                    regular(11.5),
                    log_color(p, last),
                );
            }
        }
        if !open {
            return;
        }
        egui::Frame::new()
            .fill(p.side)
            .corner_radius(8.0)
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for line in lines.iter() {
                            ui.label(RichText::new(line).small().color(log_color(p, line)));
                        }
                    });
            });
    }

    /// 画面が小さい (または拡大率が高い) PC では、ウィンドウが画面からはみ出さない大きさに縮める。
    fn fit_to_monitor(&mut self, ctx: &egui::Context) {
        if self.size_checked {
            return;
        }
        let (monitor, inner) = ctx.input(|i| (i.viewport().monitor_size, i.viewport().inner_rect));
        let (Some(monitor), Some(inner)) = (monitor, inner) else {
            return;
        };
        self.size_checked = true;
        // タイトルバーとタスクバーの分を引く
        let max = vec2(monitor.x - 24.0, monitor.y - 100.0);
        if inner.width() > max.x || inner.height() > max.y {
            let size = vec2(inner.width().min(max.x), inner.height().min(max.y));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(12.0, 12.0)));
        }
    }

    /// 動作確認用の自動操作 (起動確認、見本の表示、画面の保存)。
    fn automate(&mut self, ctx: &egui::Context, snap: &Snapshot) {
        if self.self_test.is_some() || self.demo.is_some() || self.shot.is_some() {
            // 自動で進める間は、操作が無くても描き続ける
            ctx.request_repaint();
        }
        self.run_self_test(ctx, snap);
        self.run_demo(snap);
        self.run_shot(ctx);
    }

    /// 起動確認を 1 段ずつ進める。
    fn run_self_test(&mut self, ctx: &egui::Context, snap: &Snapshot) {
        let Some(test) = &mut self.self_test else {
            return;
        };
        test.frames += 1;
        let elapsed = test.started.elapsed();
        let stage = test.stage;
        let fail = |test: &mut SelfTest, why: &str| {
            log::error!("self-test: 失敗 ({why})");
            test.stage = 9;
        };
        match stage {
            // 画面が何度か描けて、日本語の字形があり、入力スレッドが回っていること
            0 if test.frames >= 20 && elapsed >= Duration::from_millis(800) => {
                let glyphs = ctx.fonts_mut(|f| {
                    f.has_glyphs(&regular(14.0), "接続割り当て確認")
                        && f.has_glyphs(&bold(14.0), "接続割り当て確認")
                });
                let ticks = self.service.shared().lock().unwrap().ticks;
                log::info!(
                    "self-test: frames={} glyphs={glyphs} input-ticks={ticks}",
                    test.frames
                );
                if !glyphs {
                    fail(test, "日本語のフォントが見つかりません");
                } else if ticks == 0 {
                    fail(test, "入力スレッドが動いていません");
                } else {
                    test.stage = 1;
                    let _ = self.service.connect(Start::Auto);
                }
            }
            // 偽の接続が「認識された」まで進み、入力が届くこと
            1 => {
                let received = test.received.lock().unwrap().len();
                if snap.is_ready() && received > 0 {
                    log::info!("self-test: connected, received={received}");
                    test.stage = 2;
                } else if snap.status.is_none() {
                    let why = snap
                        .error
                        .clone()
                        .or_else(|| snap.device_problem())
                        .unwrap_or_default();
                    fail(test, &format!("接続を始められません: {why}"));
                }
            }
            // AI・外部ツール向けの受付口から、状態を読めてボタンを押せること
            2 => match api_round_trip(&self.service, &test.received) {
                Ok(()) => {
                    log::info!("self-test: api ok");
                    test.stage = 3;
                    self.service.disconnect();
                }
                Err(why) => fail(test, &format!("受付口が動きません: {why}")),
            },
            // 切断して元に戻ること
            3 if snap.status.is_none() => {
                let (poll_max, pad) = {
                    let shared = self.service.shared();
                    let sh = shared.lock().unwrap();
                    (sh.poll_max, sh.pad_label.clone())
                };
                log::info!(
                    "self-test: pad-poll-max={:.1}ms pad={}",
                    poll_max.as_secs_f64() * 1000.0,
                    pad.as_deref().unwrap_or("none")
                );
                log::info!("self-test: ok");
                test.passed.store(true, Ordering::Relaxed);
                test.stage = 9;
            }
            _ => {}
        }
        if let Some(test) = &mut self.self_test {
            if test.stage != 9 && elapsed > Duration::from_secs(30) {
                fail(test, "時間切れ");
            }
            if test.stage == 9 {
                log::logger().flush();
                self.self_test = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// 見本の表示を 1 段ずつ進める。
    fn run_demo(&mut self, snap: &Snapshot) {
        let Some(demo) = &mut self.demo else {
            return;
        };
        demo.frames += 1;
        match demo.stage {
            0 if demo.frames >= 10 => {
                demo.stage = 1;
                let _ = self.service.connect(Start::Auto);
            }
            1 if snap.is_ready() => {
                demo.stage = 2;
                demo.done = Some(Instant::now());
                let kind = snap.kind;
                self.service.remote(|remote| {
                    for name in ["a", "zr", "zl", "up", "x"] {
                        if let Ok(b) = Buttons::lookup(name, kind) {
                            remote.buttons.insert(b);
                        }
                    }
                    remote.left = (0.6, 0.75);
                    remote.right = (0.6, 0.75);
                });
            }
            _ => {}
        }
    }

    /// 画面が落ち着いたら保存して閉じる。
    fn run_shot(&mut self, ctx: &egui::Context) {
        // 見本の表示と一緒のときは、入力が入ってから少し待つ
        let settled = self.demo.as_ref().is_none_or(|d| {
            d.done
                .is_some_and(|at| at.elapsed() >= Duration::from_millis(600))
        });
        let Some(shot) = &mut self.shot else {
            return;
        };
        shot.frames += 1;
        if !shot.asked
            && settled
            && shot.frames >= 30
            && shot.started.elapsed() >= Duration::from_millis(1200)
        {
            shot.asked = true;
            let (slot, wake) = (shot.image.clone(), ctx.clone());
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                egui::ScreenshotCallback::new(move |image| {
                    *slot.lock().unwrap() = Some(image);
                    wake.request_repaint();
                }),
            ));
        }
        let Some(picture) = shot.image.lock().unwrap().take() else {
            return;
        };
        let (width, height) = (picture.width() as u32, picture.height() as u32);
        let saved = image::RgbaImage::from_raw(width, height, picture.as_raw().to_vec())
            .ok_or_else(|| "画像の大きさが合いません".to_string())
            .and_then(|png| png.save(&shot.path).map_err(|e| e.to_string()));
        match saved {
            Ok(()) => log::info!("screenshot: {width}x{height} -> {}", shot.path.display()),
            Err(e) => log::error!("screenshot: 保存できません: {e}"),
        }
        log::logger().flush();
        self.shot = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

/// 受付口を一時的に開き、状態を読んで A ボタンを押してみる (起動確認用)。
fn api_round_trip(service: &Arc<Service>, received: &Mutex<Vec<ConsoleMsg>>) -> Result<(), String> {
    let server = http::Server::start(service.clone(), 0).map_err(|e| e.to_string())?;
    let call = |method: &str, params: serde_json::Value| {
        http::call(server.port(), method, &params, Some(Duration::from_secs(5)))
            .map_err(|e| format!("{method}: {e}"))
    };
    let status = call("status", serde_json::json!({}))?;
    if status["state"] != "ready" {
        return Err(format!("状態が ready ではありません: {}", status["state"]));
    }
    received.lock().unwrap().clear();
    call(
        "press",
        serde_json::json!({ "buttons": ["a"], "duration_ms": 60 }),
    )?;
    let pressed = received
        .lock()
        .unwrap()
        .iter()
        .any(|m| matches!(m, ConsoleMsg::SetButtons(b) if b.pressed_names().contains(&"a")));
    if pressed {
        Ok(())
    } else {
        Err("press を呼んでも A ボタンが押されませんでした".to_string())
    }
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if !self.renderer_logged {
            self.renderer_logged = true;
            // 画面が出ない・重いといった不具合の調査用に、描画に使っている GPU を記録する
            if let Some(state) = frame.wgpu_render_state() {
                let info = state.adapter.get_info();
                log::debug!(
                    "renderer: {} ({:?}, {:?})",
                    info.name,
                    info.backend,
                    info.device_type
                );
            }
        }
        self.fit_to_monitor(ui.ctx());
        GuiApp::ui(self, ui);
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.filter_keys(raw_input);
    }

    fn on_exit(&mut self) {
        self.shutdown();
    }
}
