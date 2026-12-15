//! 画面本体。接続の操作、キーコンフィグ、入力の確認を 1 つのウィンドウにまとめる。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

use switch_bt_controller::engine::{Hints, Options, Phase, Start, Status};
use switch_bt_controller::files;
use switch_bt_controller::gamepad::JoyModel;
use switch_bt_controller::logger::LogLines;
use switch_bt_controller::mapping::{self, Class, Dir, Mapping, PadState, Source, Target};
use switch_bt_controller::msg::ConsoleMsg;
use switch_bt_controller::procon::{Buttons, Kind};
use switch_bt_controller::usb;

use crate::labels::{source_label, target_label};
use crate::session::{Session, Starter};
use crate::settings::Settings;
use crate::worker::{Captured, Shared};

const GREEN: Color32 = Color32::from_rgb(0x2E, 0xA0, 0x43);
const AMBER: Color32 = Color32::from_rgb(0xD2, 0x99, 0x22);
const RED: Color32 = Color32::from_rgb(0xE5, 0x53, 0x4B);
const GRAY: Color32 = Color32::from_rgb(0x8B, 0x94, 0x9E);

/// 画面のボタンから押すときの長さ
const TAP: Duration = Duration::from_millis(150);

/// 割り当て表のマスの高さと、マス同士の間隔
const CELL_HEIGHT: f32 = 22.0;
const TABLE_SPACING: egui::Vec2 = egui::vec2(8.0, 3.0);

/// 見つかった Bluetooth USB デバイス。
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceEntry {
    /// VID:PID
    pub id: (u16, u16),
    pub name: String,
    /// ドライバが WinUSB に置き換えられていて、このツールから開ける
    pub usable: bool,
}

/// デバイスの一覧を調べる関数 (テストでは偽物に差し替える)。
pub type Lister = Box<dyn FnMut() -> Result<Vec<DeviceEntry>, String>>;

pub fn real_devices() -> Result<Vec<DeviceEntry>, String> {
    let list = usb::list_devices().map_err(|e| format!("{e:#}"))?;
    Ok(list
        .iter()
        .map(|d| DeviceEntry {
            id: (d.vendor_id(), d.product_id()),
            name: format!(
                "{} {}",
                d.manufacturer_string().unwrap_or(""),
                d.product_string().unwrap_or("")
            )
            .trim()
            .to_string(),
            usable: usb::is_usable(d),
        })
        .collect())
}

fn device_label(d: &DeviceEntry) -> String {
    let mut s = format!("{:04X}:{:04X} {}", d.id.0, d.id.1, d.name);
    if !d.usable {
        s.push_str(" (WinUSB ではありません)");
    }
    s
}

/// 使うドングルを決める。wanted が None なら、開けるものがちょうど 1 個のときにそれを選ぶ。
pub fn choose_device(
    devices: &[DeviceEntry],
    wanted: Option<(u16, u16)>,
) -> Result<(u16, u16), String> {
    const ZADIG: &str =
        "Zadig でそのドングルのドライバを WinUSB に置き換えてから「再検索」を押してください";
    match wanted {
        Some(id) => match devices.iter().find(|d| d.id == id) {
            Some(d) if d.usable => Ok(id),
            Some(_) => Err(format!(
                "選んだドングルのドライバが WinUSB ではありません。{ZADIG}。"
            )),
            None => Err(format!(
                "選んだドングル ({:04X}:{:04X}) が見つかりません。挿し直して「再検索」を押すか、「自動」に戻してください。",
                id.0, id.1
            )),
        },
        None => {
            let usable: Vec<&DeviceEntry> = devices.iter().filter(|d| d.usable).collect();
            match (devices.len(), usable.as_slice()) {
                (0, _) => Err(
                    "Bluetooth の USB ドングルが見つかりません。ドングルを挿して「再検索」を押してください。"
                        .to_string(),
                ),
                (_, [only]) => Ok(only.id),
                (_, []) => Err(format!(
                    "WinUSB に置き換えたドングルがありません。専用にするドングルを決め、{ZADIG}。"
                )),
                _ => Err(
                    "使えるドングルが複数あります。「ドングル」で使うものを選んでください。"
                        .to_string(),
                ),
            }
        }
    }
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

pub struct GuiApp {
    /// 設定・割り当て・ペアリング情報を置く場所 (普通は exe と同じ場所)
    base: PathBuf,
    settings: Settings,
    shared: Arc<Mutex<Shared>>,
    logs: LogLines,
    starter: Starter,
    lister: Lister,
    devices: Vec<DeviceEntry>,
    session: Option<Session>,
    /// 切断を頼んで、止まるのを待っている
    stopping: bool,
    was_ready: bool,
    /// ペアリング済みの Switch がある
    paired: bool,
    /// 接続まわりのエラー
    error: Option<String>,
    /// 割り当てファイルまわりの知らせ
    map_notice: Option<String>,
    /// 割り当てる入力を待っているマス (操作, キーボードか)
    capture: Option<(Target, bool)>,
    pub self_test: Option<SelfTest>,
    renderer_logged: bool,
    size_checked: bool,
}

fn has_stick(kind: Kind, right: bool) -> bool {
    if right {
        kind.has_right_stick()
    } else {
        kind.has_left_stick()
    }
}

/// 表の左の列 (ボタン) と右の列 (スティックと十字ボタン) に分ける。
fn split_targets(kind: Kind) -> (Vec<Target>, Vec<Target>) {
    let button = |name: &str| Buttons::lookup(name, kind).ok().map(Target::Button);
    let left = [
        "a", "b", "x", "y", "l", "r", "zl", "zr", "sl", "sr", "plus", "minus", "home", "capture",
    ]
    .iter()
    .filter_map(|n| button(n))
    .collect();
    let mut right = Vec::new();
    for (side, push) in [(false, "lstick"), (true, "rstick")] {
        if has_stick(kind, side) {
            right.extend(Dir::ALL.map(|dir| Target::Stick { right: side, dir }));
            right.extend(button(push));
        }
    }
    right.extend(
        ["up", "down", "left", "right"]
            .iter()
            .filter_map(|n| button(n)),
    );
    (left, right)
}

/// その操作が今 Switch へ送られているか。
/// 割り当て表のゲームパッドの列の見出し。どのパッドの割り当てを出しているかを添える。
fn pad_column_title(view: &View) -> &'static str {
    match (view.pad_class, view.joy_model.name()) {
        (Class::Joy, Some(name)) => name,
        (Class::Joy, None) => "パッド (その他)",
        _ => "パッド (Xbox 系)",
    }
}

fn target_active(state: &PadState, target: Target) -> bool {
    match target {
        Target::Button(b) => (0..3).all(|i| state.buttons.0[i] & b.0[i] == b.0[i]),
        Target::Stick { right, dir } => {
            let (x, y) = if right { state.right } else { state.left };
            let v = match dir {
                Dir::Up => y,
                Dir::Down => -y,
                Dir::Left => -x,
                Dir::Right => x,
            };
            v > 0.3
        }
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
        Some(s) => format!(
            "{} ({})",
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

impl GuiApp {
    pub fn new(base: PathBuf, logs: LogLines, starter: Starter, lister: Lister) -> GuiApp {
        let settings = Settings::load(&base.join("gui-settings.txt"));
        let mut shared = Shared::new(Mapping::default_for(settings.kind, false));
        shared.background_keys = settings.background_keys;
        let mut app = GuiApp {
            base,
            settings,
            shared: Arc::new(Mutex::new(shared)),
            logs,
            starter,
            lister,
            devices: Vec::new(),
            session: None,
            stopping: false,
            was_ready: false,
            paired: false,
            error: None,
            map_notice: None,
            capture: None,
            self_test: None,
            renderer_logged: false,
            size_checked: false,
        };
        app.load_mapping();
        app.refresh_devices();
        app
    }

    /// 入力スレッドと共有する状態。
    pub fn shared(&self) -> Arc<Mutex<Shared>> {
        self.shared.clone()
    }

    fn kind(&self) -> Kind {
        self.settings.kind
    }

    fn mapping_path(&self) -> PathBuf {
        files::mapping_path(&self.base, self.kind())
    }

    fn save_settings(&self) {
        self.settings.save(&self.base.join("gui-settings.txt"));
    }

    /// 今のコントローラーの割り当てファイルを読み込む。
    fn load_mapping(&mut self) {
        let kind = self.kind();
        let (mapping, notice) = match files::load_mapping(&self.mapping_path(), kind, false) {
            Ok((m, _)) => (m, None),
            Err(e) => (
                Mapping::default_for(kind, false),
                Some(format!(
                    "{e:#}。既定の割り当てを表示しています (ここで変更するとファイルを上書きします)"
                )),
            ),
        };
        self.map_notice = notice;
        self.capture = None;
        self.paired = files::pairing_path(&self.base, kind).exists();
        let mut sh = self.shared.lock().unwrap();
        sh.mapping = mapping;
        sh.capture = None;
        sh.captured = None;
    }

    pub fn set_kind(&mut self, kind: Kind) {
        if kind == self.kind() || self.session.is_some() {
            return;
        }
        self.settings.kind = kind;
        self.save_settings();
        self.load_mapping();
    }

    fn refresh_devices(&mut self) {
        match (self.lister)() {
            Ok(list) => self.devices = list,
            Err(e) => {
                self.devices.clear();
                self.error = Some(e);
            }
        }
    }

    /// 割り当てを書き換えて、ファイルに保存する。
    fn edit_mapping(&mut self, edit: impl FnOnce(&mut Mapping)) {
        let path = self.mapping_path();
        let mut sh = self.shared.lock().unwrap();
        edit(&mut sh.mapping);
        self.map_notice = sh.mapping.save(&path).err();
    }

    pub fn begin_capture(&mut self, target: Target, keyboard: bool) {
        self.capture = Some((target, keyboard));
        let mut sh = self.shared.lock().unwrap();
        sh.capture = Some(keyboard);
        sh.captured = None;
    }

    pub fn cancel_capture(&mut self) {
        self.capture = None;
        let mut sh = self.shared.lock().unwrap();
        sh.capture = None;
        sh.captured = None;
    }

    /// 入力スレッドが見つけた入力を、待っていたマスに割り当てる。
    fn poll_capture(&mut self) {
        let captured = self.shared.lock().unwrap().captured.take();
        let (Some(captured), Some((target, _))) = (captured, self.capture) else {
            return;
        };
        self.capture = None;
        if let Captured::Source(source) = captured {
            self.edit_mapping(|m| m.assign(source, target));
        }
    }

    pub fn connect(&mut self, start: Start) {
        if self.session.is_some() {
            return;
        }
        self.error = None;
        self.refresh_devices();
        // ドングルに問題があるときは始めない (何が問題かは案内の欄に出ている)
        let Ok(device) = choose_device(&self.devices, self.settings.device) else {
            return;
        };
        let kind = self.kind();
        let session = (self.starter)(Options {
            kind,
            device: Some(device),
            fw: None,
            fw_config: None,
            pairing_file: files::pairing_path(&self.base, kind),
            start,
            hints: Hints::Gui,
        });
        let mut sh = self.shared.lock().unwrap();
        sh.engine = Some(session.tx.clone());
        sh.engine_gen += 1;
        drop(sh);
        self.session = Some(session);
        self.stopping = false;
        self.was_ready = false;
    }

    pub fn disconnect(&mut self) {
        if let Some(session) = &self.session {
            session.request_stop();
            self.stopping = true;
        }
    }

    /// 接続の進み具合を見て、終わっていたら片付ける。
    fn poll_session(&mut self) {
        let Some(session) = &self.session else { return };
        if let Some(result) = session.finished() {
            if let (Err(e), false) = (result, self.stopping) {
                self.error = Some(e);
            }
            self.session = None;
            self.stopping = false;
            self.was_ready = false;
            self.paired = files::pairing_path(&self.base, self.kind()).exists();
            self.shared.lock().unwrap().engine = None;
            return;
        }
        let ready = matches!(session.status().phase, Phase::Ready { .. });
        if ready && !self.was_ready {
            // 認識された時点の入力を送り直す (つながる途中で押していたキーを取りこぼさない)
            self.shared.lock().unwrap().engine_gen += 1;
        }
        self.was_ready = ready;
    }

    /// 画面のボタンから、ボタンを短く押す。
    fn tap(&mut self, names: &[&str]) {
        let until = Instant::now() + TAP;
        let kind = self.kind();
        let mut sh = self.shared.lock().unwrap();
        for name in names {
            if let Ok(b) = Buttons::lookup(name, kind) {
                sh.taps.push((b, until));
            }
        }
    }

    /// 終了するとき: 接続を切り、入力スレッドを止める。
    pub fn shutdown(&mut self) {
        if let Some(session) = self.session.take() {
            session.request_stop();
            let deadline = Instant::now() + Duration::from_millis(1500);
            while session.finished().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let mut sh = self.shared.lock().unwrap();
        sh.engine = None;
        sh.quit = true;
    }

    /// キー入力は Switch の操作に使うので、画面の部品 (ボタンの決定やフォーカス移動) には渡さない。
    /// Windows 以外では、ここで受け取ったキーをキーボード入力として使う。
    pub fn filter_keys(&mut self, raw: &mut egui::RawInput) {
        let mut sh = self.shared.lock().unwrap();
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

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        self.poll_session();
        self.poll_capture();
        let view = {
            let sh = self.shared.lock().unwrap();
            View {
                mapping: sh.mapping.clone(),
                active: sh.active.clone(),
                state: sh.state,
                pad_label: sh.pad_label.clone(),
                pad_class: sh.pad_class,
                joy_model: sh.joy_ids.map_or(JoyModel::Other, JoyModel::from_ids),
            }
        };
        egui::Panel::top("connection")
            .resizable(false)
            .show(ui, |ui| self.connection_panel(ui, &view));
        egui::Panel::bottom("log")
            .resizable(false)
            .exact_size(104.0)
            .show(ui, |ui| self.log_panel(ui));
        egui::Panel::right("monitor")
            .resizable(false)
            .exact_size(214.0)
            .show(ui, |ui| self.monitor_panel(ui, &view));
        egui::CentralPanel::default().show(ui, |ui| self.mapping_panel(ui, &view));
        self.run_self_test(ui.ctx());
        // 入力の様子や接続の状態を表示し続けるため、操作が無くても描き直す
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }

    fn status(&self) -> Option<Status> {
        self.session.as_ref().map(Session::status)
    }

    /// 状態の色と一言。
    fn status_text(&self) -> (Color32, String) {
        if self.stopping {
            return (GRAY, "切断しています…".to_string());
        }
        match self.status().map(|s| s.phase) {
            None => (GRAY, "未接続".to_string()),
            Some(Phase::Starting) => (AMBER, "ドングルを準備しています…".to_string()),
            Some(Phase::Pairing) => (AMBER, "Switch からの接続を待っています".to_string()),
            Some(Phase::Connecting) => (AMBER, "Switch へ接続しています…".to_string()),
            Some(Phase::Handshake) => (AMBER, "Switch とやり取りしています…".to_string()),
            Some(Phase::Ready { player: Some(n) }) => (GREEN, format!("接続中 (プレイヤー {n})")),
            Some(Phase::Ready { player: None }) => (GREEN, "接続中".to_string()),
        }
    }

    /// 今やることの案内。
    fn guide(&self, view: &View) -> String {
        const CHANGE_GRIP: &str = "Switch の HOME メニューで「コントローラー」→「持ちかた/順番を変える」を開いてください。";
        let Some(status) = self.status() else {
            // ドングルの準備ができていなければ、まずそれを知らせる
            if let Err(problem) = choose_device(&self.devices, self.settings.device) {
                return problem;
            }
            return if self.paired {
                "「接続」で、前回ペアリングした Switch へつなぎます。Switch の電源を入れておいてください。"
                    .to_string()
            } else {
                format!("「接続」を押す前に、{CHANGE_GRIP}")
            };
        };
        if self.stopping {
            return String::new();
        }
        match status.phase {
            Phase::Starting => {
                "ドングルにファームウェアを読み込んでいます。数秒かかります。".to_string()
            }
            Phase::Pairing => CHANGE_GRIP.to_string(),
            Phase::Connecting => {
                "Switch の電源が入っていて近くにあるか確認してください。つながらないときは、切断して「ペアリングし直す」を試してください。"
                    .to_string()
            }
            Phase::Handshake => String::new(),
            Phase::Ready { .. } if status.registering => match self.kind() {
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

    fn connection_panel(&mut self, ui: &mut egui::Ui, view: &View) {
        let idle = self.session.is_none();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let label = ui.label("コントローラー");
            let mut kind = self.kind();
            ui.add_enabled_ui(idle, |ui| {
                egui::ComboBox::from_id_salt("kind")
                    .selected_text(kind.device_name())
                    .show_ui(ui, |ui| {
                        for k in [Kind::Pro, Kind::JoyConL, Kind::JoyConR] {
                            ui.selectable_value(&mut kind, k, k.device_name());
                        }
                    })
                    .response
                    .labelled_by(label.id);
            });
            if kind != self.kind() {
                self.set_kind(kind);
            }

            ui.add_space(16.0);
            let label = ui.label("ドングル");
            let mut device = self.settings.device;
            let mut refresh = false;
            let selected = match device {
                None => "自動".to_string(),
                Some(id) => match self.devices.iter().find(|d| d.id == id) {
                    Some(d) => device_label(d),
                    None => format!("{:04X}:{:04X} (見つかりません)", id.0, id.1),
                },
            };
            ui.add_enabled_ui(idle, |ui| {
                egui::ComboBox::from_id_salt("device")
                    .width(300.0)
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut device, None, "自動");
                        for d in &self.devices {
                            ui.selectable_value(&mut device, Some(d.id), device_label(d));
                        }
                    })
                    .response
                    .labelled_by(label.id);
                refresh = ui.button("再検索").clicked();
            });
            if device != self.settings.device {
                self.settings.device = device;
                self.save_settings();
            }
            if refresh {
                self.error = None;
                self.refresh_devices();
            }
        });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let big = egui::vec2(96.0, 30.0);
            if idle {
                let connect = egui::Button::new(RichText::new("接続").strong())
                    .fill(ui.visuals().selection.bg_fill)
                    .min_size(big);
                if ui.add(connect).clicked() {
                    self.connect(Start::Auto);
                }
                if self.paired
                    && ui
                        .add(egui::Button::new("ペアリングし直す").min_size(egui::vec2(0.0, 30.0)))
                        .on_hover_text(
                            "Switch 側の登録が消えたときや、別の Switch につなぐときに使います",
                        )
                        .clicked()
                {
                    self.connect(Start::Pair);
                }
            } else {
                let stop = egui::Button::new("切断").min_size(big);
                if ui.add_enabled(!self.stopping, stop).clicked() {
                    self.disconnect();
                }
            }
            ui.add_space(8.0);
            let (color, text) = self.status_text();
            let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 6.0, color);
            ui.label(RichText::new(text).strong().size(17.0));
        });

        let guide = self.guide(view);
        if !guide.is_empty() {
            if idle && choose_device(&self.devices, self.settings.device).is_err() {
                ui.colored_label(AMBER, guide);
            } else {
                ui.label(guide);
            }
        }
        let registering = self
            .status()
            .is_some_and(|s| s.registering && matches!(s.phase, Phase::Ready { .. }));
        if registering && !self.stopping {
            ui.horizontal(|ui| {
                ui.label("画面のボタンでも押せます:");
                match self.kind() {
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
                }
            });
        }
        if let Some(e) = &self.error {
            ui.colored_label(RED, e);
        }
        ui.add_space(6.0);
    }

    fn mapping_panel(&mut self, ui: &mut egui::Ui, view: &View) {
        let kind = self.kind();
        ui.horizontal(|ui| {
            ui.heading("キーコンフィグ");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut percent = (view.mapping.deadzone * 100.0).round() as u32;
                let slider = ui
                    .add(egui::Slider::new(&mut percent, 0..=50).suffix("%"))
                    .on_hover_text("ゲームパッドのスティックを少し倒しただけでは反応しない範囲");
                if slider.changed() {
                    self.edit_mapping(|m| m.deadzone = percent as f32 / 100.0);
                }
                ui.label("スティックの遊び");
                ui.add_space(12.0);
                if kind != Kind::Pro && ui.button("横持ち用の既定にする").clicked() {
                    self.cancel_capture();
                    self.edit_mapping(|m| *m = Mapping::default_for(kind, true));
                }
                if ui.button("既定に戻す").clicked() {
                    self.cancel_capture();
                    self.edit_mapping(|m| *m = Mapping::default_for(kind, false));
                }
            });
        });
        ui.label(
            RichText::new(
                "マスをクリックして、割り当てたいキーやボタンを押します。右クリックで解除、Esc で取り消し。変更はすぐ保存されます。",
            )
            .small(),
        );
        if let Some(notice) = &self.map_notice {
            ui.colored_label(AMBER, notice);
        }
        ui.add_space(4.0);

        // 左にボタン、右にスティックと十字ボタンの表を並べる。マスの幅は 4 列とも同じにする
        const LABELS: [f32; 2] = [92.0, 142.0];
        const GAP: f32 = 20.0;
        let (left, right) = split_targets(kind);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let free =
                    ui.available_width() - LABELS[0] - LABELS[1] - GAP - TABLE_SPACING.x * 6.0;
                let cell_width = (free / 4.0).floor().clamp(80.0, 150.0);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    self.mapping_table(ui, view, "buttons", &left, LABELS[0], cell_width);
                    ui.add_space(GAP);
                    self.mapping_table(ui, view, "sticks", &right, LABELS[1], cell_width);
                });
            });
    }

    fn mapping_table(
        &mut self,
        ui: &mut egui::Ui,
        view: &View,
        id: &str,
        targets: &[Target],
        label_width: f32,
        cell_width: f32,
    ) {
        // 幅を決めた左寄せの文字
        let text = |ui: &mut egui::Ui, text: RichText, size: egui::Vec2| {
            ui.allocate_ui_with_layout(
                size,
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_size(size);
                    ui.label(text);
                },
            );
        };
        egui::Grid::new(id)
            .num_columns(3)
            .spacing(TABLE_SPACING)
            .min_col_width(0.0)
            .min_row_height(0.0)
            .show(ui, |ui| {
                for (title, width) in [
                    ("Switch の操作", label_width),
                    ("キーボード", cell_width),
                    (pad_column_title(view), cell_width),
                ] {
                    text(
                        ui,
                        RichText::new(title).small().weak(),
                        egui::vec2(width, 16.0),
                    );
                }
                ui.end_row();
                for &target in targets {
                    let mut name = RichText::new(target_label(target));
                    if target_active(&view.state, target) {
                        name = name.strong().color(GREEN);
                    }
                    text(ui, name, egui::vec2(label_width, CELL_HEIGHT));
                    self.cell(ui, view, target, true, cell_width);
                    self.cell(ui, view, target, false, cell_width);
                    ui.end_row();
                }
            });
    }

    /// 割り当て表の 1 マス。
    fn cell(&mut self, ui: &mut egui::Ui, view: &View, target: Target, keyboard: bool, width: f32) {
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
        let capturing = self.capture == Some((target, keyboard));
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
        let mut rich = RichText::new(&text);
        if capturing {
            rich = rich.strong().color(Color32::BLACK);
        } else if sources.is_empty() {
            rich = rich.weak();
        }
        let mut button = egui::Button::new(rich).truncate();
        if capturing {
            button = button.fill(AMBER);
        } else if pressed {
            button = button.fill(ui.visuals().selection.bg_fill);
        }
        let response = ui.add_sized([width, CELL_HEIGHT], button);
        let device = if keyboard {
            "キーボード"
        } else {
            "ゲームパッド"
        };
        let label = format!("{} の{device}: {text}", target_label(target));
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label.clone()));
        if response.clicked() {
            if capturing {
                self.cancel_capture();
            } else {
                self.begin_capture(target, keyboard);
            }
        }
        if response.secondary_clicked() {
            self.cancel_capture();
            self.edit_mapping(|m| m.clear(target, class));
        }
    }

    fn monitor_panel(&mut self, ui: &mut egui::Ui, view: &View) {
        let kind = self.kind();
        ui.add_space(6.0);
        ui.heading("入力の確認");
        ui.label(match &view.pad_label {
            Some(label) => format!("ゲームパッド: {label}"),
            None => "ゲームパッド: つながっていません".to_string(),
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            for (right, pos) in [(false, view.state.left), (true, view.state.right)] {
                if has_stick(kind, right) {
                    ui.vertical(|ui| {
                        stick_view(ui, pos);
                        ui.label(
                            RichText::new(if right {
                                "R スティック"
                            } else {
                                "L スティック"
                            })
                            .small(),
                        );
                    });
                    ui.add_space(8.0);
                }
            }
        });
        ui.add_space(4.0);
        ui.label(RichText::new("押しているボタン").small().weak());
        let pressed: Vec<String> = mapping::all_targets(kind)
            .into_iter()
            .filter(|t| matches!(t, Target::Button(_)) && target_active(&view.state, *t))
            .map(target_label)
            .collect();
        if pressed.is_empty() {
            ui.label(RichText::new("なし").weak());
        } else {
            ui.label(RichText::new(pressed.join("  ")).strong().color(GREEN));
        }

        ui.add_space(8.0);
        ui.separator();
        let mut background = self.settings.background_keys;
        if ui
            .checkbox(
                &mut background,
                "他のウィンドウが前面でもキーボードで操作する",
            )
            .changed()
        {
            self.settings.background_keys = background;
            self.save_settings();
            self.shared.lock().unwrap().background_keys = background;
        }
        ui.label(
            RichText::new(
                "オフのときは、このウィンドウが前面のときだけキーボードが効きます。ゲームパッドはいつでも効きます。",
            )
            .small()
            .weak(),
        );
    }

    fn log_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.label(RichText::new("ログ").small().weak());
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let lines = self.logs.lock().unwrap();
                for line in lines.iter() {
                    let text = RichText::new(line).small();
                    if line.starts_with("[エラー]") {
                        ui.label(text.color(RED));
                    } else if line.starts_with("[警告]") {
                        ui.label(text.color(AMBER));
                    } else {
                        ui.label(text);
                    }
                }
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
        let max = egui::vec2(monitor.x - 24.0, monitor.y - 100.0);
        if inner.width() > max.x || inner.height() > max.y {
            let size = egui::vec2(inner.width().min(max.x), inner.height().min(max.y));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(12.0, 12.0)));
        }
    }

    /// 起動確認を 1 段ずつ進める。
    fn run_self_test(&mut self, ctx: &egui::Context) {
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
                    f.has_glyphs(&egui::FontId::proportional(14.0), "接続割り当て確認")
                });
                let ticks = self.shared.lock().unwrap().ticks;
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
                    self.connect(Start::Auto);
                }
            }
            // 偽の接続が「認識された」まで進み、入力が届くこと
            1 => {
                let ready = self.was_ready;
                let received = test.received.lock().unwrap().len();
                if ready && received > 0 {
                    log::info!("self-test: connected, received={received}");
                    test.stage = 2;
                    self.disconnect();
                } else if self.session.is_none() {
                    let why = self
                        .error
                        .clone()
                        .or_else(|| choose_device(&self.devices, self.settings.device).err())
                        .unwrap_or_default();
                    fail(test, &format!("接続を始められません: {why}"));
                }
            }
            // 切断して元に戻ること
            2 if self.session.is_none() => {
                let (poll_max, pad) = {
                    let sh = self.shared.lock().unwrap();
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
}

/// スティックの位置を丸の中の点で表す。
fn stick_view(ui: &mut egui::Ui, (x, y): (f32, f32)) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(76.0, 76.0), egui::Sense::hover());
    let center = rect.center();
    let radius = 34.0;
    let line = ui.visuals().widgets.noninteractive.bg_stroke;
    let painter = ui.painter();
    painter.circle_stroke(center, radius, line);
    painter.line_segment(
        [
            center - egui::vec2(radius, 0.0),
            center + egui::vec2(radius, 0.0),
        ],
        line,
    );
    painter.line_segment(
        [
            center - egui::vec2(0.0, radius),
            center + egui::vec2(0.0, radius),
        ],
        line,
    );
    let moved = x != 0.0 || y != 0.0;
    let color = if moved { GREEN } else { GRAY };
    // 画面の座標は下が正なので、上下を逆にする
    let dot = center + egui::vec2(x, -y) * (radius - 6.0);
    painter.circle_filled(dot, 6.0, color);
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
