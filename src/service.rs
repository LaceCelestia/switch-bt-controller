//! 接続と入力のまとめ役。画面・ローカル API・MCP サーバーが同じ `Service` を共有する。
//!
//! 接続の開始と終了、使うドングルの選択、割り当て表の保存、API からの入力 (スクリプトの実行) を
//! ここで受け持つ。どのスレッドから呼んでもよい。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::console::Action;
use crate::engine::{self, Hints, Options, Phase, Start, Status};
use crate::files;
use crate::mapping::Mapping;
use crate::mixer::{Remote, Shared};
use crate::msg::{ConsoleMsg, Msg};
use crate::notify::Notifier;
use crate::procon::Kind;
use crate::session::{Session, Starter};
use crate::storage::WakeController;
use crate::usb;

/// スクリプトの `waitready` が待つ長さの上限
const WAIT_READY_LIMIT: Duration = Duration::from_secs(180);
const STOPPED: &str = "中止されました";
/// 終了するときに、切断を待つ長さの上限
const CLOSE_LIMIT: Duration = Duration::from_millis(1500);
/// 起こしている途中で終了するときに、ドングルを元のアドレスに戻し終わるのを待つ長さの上限。
/// Windows は、ウィンドウを閉じてから約 5 秒でプロセスを止めるので、それより短くする
const RESTORE_LIMIT: Duration = Duration::from_millis(4500);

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
pub type Lister = Box<dyn FnMut() -> Result<Vec<DeviceEntry>, String> + Send>;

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

/// 動作確認用の、偽のデバイス一覧 (PC 内蔵の Bluetooth と専用ドングル)。
pub fn fake_devices() -> Vec<DeviceEntry> {
    vec![
        DeviceEntry {
            id: (0x0E8D, 0x0717),
            name: "Wireless_Device".to_string(),
            usable: false,
        },
        DeviceEntry {
            id: (0x2357, 0x0604),
            name: "TP-Link UB500 Adapter".to_string(),
            usable: true,
        },
    ]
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

/// 始めるときに決めること。
pub struct Config {
    /// 設定・割り当て・ペアリング情報を置く場所 (普通は exe と同じ場所)
    pub base: PathBuf,
    pub kind: Kind,
    /// 使うドングル。None なら自動
    pub device: Option<(u16, u16)>,
    pub fw: Option<PathBuf>,
    pub fw_config: Option<PathBuf>,
    /// ペアリング情報の保存先。None なら base の下の既定の場所
    pub pairing_file: Option<PathBuf>,
    /// 起こすときにまねるコントローラーの保存先。None なら base の下の既定の場所
    pub wake_file: Option<PathBuf>,
    pub hints: Hints,
    /// キーボードとゲームパッドを読む (画面付き版)。API だけで操作するなら false
    pub local_input: bool,
}

impl Config {
    pub fn new(base: PathBuf, kind: Kind) -> Config {
        Config {
            base,
            kind,
            device: None,
            fw: None,
            fw_config: None,
            pairing_file: None,
            wake_file: None,
            hints: Hints::Gui,
            local_input: true,
        }
    }
}

/// ある時点の接続まわりの状態。
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub kind: Kind,
    /// 使うと決めたドングル。None なら自動
    pub device: Option<(u16, u16)>,
    pub devices: Vec<DeviceEntry>,
    /// 接続の進み具合。None なら接続していない
    pub status: Option<Status>,
    /// 切断を頼んで、止まるのを待っている
    pub stopping: bool,
    /// ペアリング済みの Switch がある
    pub paired: bool,
    /// スリープから起こすときにまねるコントローラー。登録していなければ None
    pub wake_controller: Option<WakeController>,
    /// 接続まわりのエラー
    pub error: Option<String>,
    /// 割り当てファイルまわりの知らせ
    pub map_notice: Option<String>,
}

impl Snapshot {
    /// ドングルの準備ができていなければ、何をすればよいかの説明。
    pub fn device_problem(&self) -> Option<String> {
        choose_device(&self.devices, self.device).err()
    }

    pub fn phase(&self) -> Option<&Phase> {
        self.status.as_ref().map(|s| &s.phase)
    }

    pub fn is_ready(&self) -> bool {
        !self.stopping && matches!(self.phase(), Some(Phase::Ready { .. }))
    }

    /// スリープ中の Switch 2 を起こす用意ができているか。
    pub fn can_wake(&self) -> bool {
        self.paired && self.wake_controller.is_some()
    }

    /// 「持ちかた/順番を変える」の画面で、登録のためのボタンを押す場面か。
    pub fn registering(&self) -> bool {
        self.is_ready() && self.status.as_ref().is_some_and(|s| s.registering)
    }

    /// 状態を表す短い名前 (API 用)。
    pub fn state_name(&self) -> &'static str {
        if self.stopping {
            return "stopping";
        }
        match self.phase() {
            None => "idle",
            Some(Phase::Starting) => "starting",
            Some(Phase::Waking) => "waking",
            Some(Phase::Searching) => "searching",
            Some(Phase::Pairing) => "pairing",
            Some(Phase::Connecting) => "connecting",
            Some(Phase::Handshake) => "handshake",
            Some(Phase::Ready { .. }) => "ready",
        }
    }

    /// 状態の一言。
    pub fn label(&self) -> String {
        if self.stopping {
            return "切断しています…".to_string();
        }
        match self.phase() {
            None => "未接続".to_string(),
            Some(Phase::Starting) => "ドングルを準備しています…".to_string(),
            Some(Phase::Waking) => "Switch 2 を起こしています…".to_string(),
            Some(Phase::Searching) => "プロコン2 を探しています…".to_string(),
            Some(Phase::Pairing) => "Switch からの接続を待っています".to_string(),
            Some(Phase::Connecting) => "Switch へ接続しています…".to_string(),
            Some(Phase::Handshake) => "Switch とやり取りしています…".to_string(),
            Some(Phase::Ready { player: Some(n) }) => format!("接続中 (プレイヤー {n})"),
            Some(Phase::Ready { player: None }) => "接続中".to_string(),
        }
    }
}

/// API からの操作の記録 (画面に出す)。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    /// これまでに受けた操作の数
    pub count: u64,
    /// 最後の操作と、その時刻
    pub last: Option<(Instant, String)>,
}

struct Inner {
    kind: Kind,
    device: Option<(u16, u16)>,
    starter: Starter,
    lister: Lister,
    devices: Vec<DeviceEntry>,
    session: Option<Session>,
    stopping: bool,
    paired: bool,
    wake_controller: Option<WakeController>,
    error: Option<String>,
    map_notice: Option<String>,
}

pub struct Service {
    base: PathBuf,
    fw: Option<PathBuf>,
    fw_config: Option<PathBuf>,
    pairing_file: Option<PathBuf>,
    wake_file: Option<PathBuf>,
    hints: Hints,
    shared: Arc<Mutex<Shared>>,
    inner: Mutex<Inner>,
    notifier: Notifier,
    /// スクリプトは 1 本ずつ、届いた順に実行する
    script_turn: Mutex<()>,
    /// 実行中と順番待ちのスクリプトの数
    scripts: AtomicUsize,
    /// `stop_scripts` のたびに増える。実行中と順番待ちのスクリプトは、これが変わったら止まる
    stop_gen: AtomicU64,
    activity: Mutex<Activity>,
}

impl Service {
    pub fn new(config: Config, starter: Starter, lister: Lister) -> Arc<Service> {
        let notifier = Notifier::default();
        let mut shared = Shared::new(Mapping::default_for(config.kind, false));
        shared.local_input = config.local_input;
        shared.notifier = notifier.clone();
        let service = Arc::new(Service {
            base: config.base,
            fw: config.fw,
            fw_config: config.fw_config,
            pairing_file: config.pairing_file,
            wake_file: config.wake_file,
            hints: config.hints,
            shared: Arc::new(Mutex::new(shared)),
            inner: Mutex::new(Inner {
                kind: config.kind,
                device: config.device,
                starter,
                lister,
                devices: Vec::new(),
                session: None,
                stopping: false,
                paired: false,
                wake_controller: None,
                error: None,
                map_notice: None,
            }),
            notifier,
            script_turn: Mutex::new(()),
            scripts: AtomicUsize::new(0),
            stop_gen: AtomicU64::new(0),
            activity: Mutex::default(),
        });
        {
            let mut inner = service.lock();
            service.load_mapping(&mut inner);
            Self::list_devices(&mut inner);
        }
        service
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 入力スレッドと共有する状態。
    pub fn shared(&self) -> Arc<Mutex<Shared>> {
        self.shared.clone()
    }

    /// 状態が変わったことを知らせる先。画面はここに「描き直して」と頼む関数を入れる。
    pub fn notifier(&self) -> Notifier {
        self.notifier.clone()
    }

    pub fn base(&self) -> &Path {
        &self.base
    }

    pub fn kind(&self) -> Kind {
        self.lock().kind
    }

    fn pairing_path(&self, kind: Kind) -> PathBuf {
        self.pairing_file
            .clone()
            .unwrap_or_else(|| files::pairing_path(&self.base, kind))
    }

    fn wake_path(&self) -> PathBuf {
        self.wake_file
            .clone()
            .unwrap_or_else(|| files::wake_path(&self.base))
    }

    pub fn mapping_path(&self) -> PathBuf {
        files::mapping_path(&self.base, self.kind())
    }

    /// ペアリング済みか、起こすときのコントローラーを登録してあるかを、ファイルから調べ直す。
    fn check_files(&self, inner: &mut Inner) {
        inner.paired = self.pairing_path(inner.kind).exists();
        inner.wake_controller = WakeController::load(&self.wake_path());
    }

    /// 今のコントローラーの割り当てファイルを読み込む。
    fn load_mapping(&self, inner: &mut Inner) {
        let kind = inner.kind;
        let local = self.shared.lock().unwrap().local_input;
        // キーボードとゲームパッドを読まないなら、割り当てファイルは使わない
        let loaded = if local {
            files::load_mapping(&files::mapping_path(&self.base, kind), kind, false).map(|m| m.0)
        } else {
            Ok(Mapping::default_for(kind, false))
        };
        let (mapping, notice) = match loaded {
            Ok(m) => (m, None),
            Err(e) => (
                Mapping::default_for(kind, false),
                Some(format!(
                    "{e:#}。既定の割り当てを表示しています (ここで変更するとファイルを上書きします)"
                )),
            ),
        };
        inner.map_notice = notice;
        self.check_files(inner);
        let mut sh = self.shared.lock().unwrap();
        sh.mapping = mapping;
        sh.mapping_gen += 1;
        sh.capture = None;
        sh.captured = None;
        sh.remote = Remote::default();
        sh.wake();
    }

    fn list_devices(inner: &mut Inner) {
        match (inner.lister)() {
            Ok(list) => inner.devices = list,
            Err(e) => {
                inner.devices.clear();
                inner.error = Some(e);
            }
        }
    }

    /// 接続が終わっていたら片付ける。
    fn poll(&self, inner: &mut Inner) {
        let Some(result) = inner.session.as_ref().and_then(Session::finished) else {
            return;
        };
        if let Err(e) = result {
            inner.error = Some(e);
        }
        inner.session = None;
        inner.stopping = false;
        self.check_files(inner);
        let mut sh = self.shared.lock().unwrap();
        sh.engine = None;
        sh.wake();
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut inner = self.lock();
        self.poll(&mut inner);
        Snapshot {
            kind: inner.kind,
            device: inner.device,
            devices: inner.devices.clone(),
            status: inner.session.as_ref().map(Session::status),
            stopping: inner.stopping,
            paired: inner.paired,
            wake_controller: inner.wake_controller,
            error: inner.error.clone(),
            map_notice: inner.map_notice.clone(),
        }
    }

    /// Switch にコントローラーとして認識されているか。
    pub fn is_ready(&self) -> bool {
        let mut inner = self.lock();
        self.poll(&mut inner);
        !inner.stopping
            && inner
                .session
                .as_ref()
                .is_some_and(|s| matches!(s.status().phase, Phase::Ready { .. }))
    }

    /// コントローラーの種類を変える。接続中は変えられない (false を返す)。
    pub fn set_kind(&self, kind: Kind) -> bool {
        let mut inner = self.lock();
        self.poll(&mut inner);
        if inner.session.is_some() {
            return false;
        }
        if kind != inner.kind {
            inner.kind = kind;
            self.load_mapping(&mut inner);
        }
        drop(inner);
        self.notifier.notify();
        true
    }

    pub fn set_device(&self, device: Option<(u16, u16)>) {
        self.lock().device = device;
        self.notifier.notify();
    }

    /// ドングルを探し直す。
    pub fn refresh_devices(&self) {
        let mut inner = self.lock();
        inner.error = None;
        Self::list_devices(&mut inner);
        drop(inner);
        self.notifier.notify();
    }

    /// 接続を始める。ドングルに問題があるときは始めず、何が問題かを返す。
    pub fn connect(&self, start: Start) -> Result<(), String> {
        let mut inner = self.lock();
        self.poll(&mut inner);
        if inner.session.is_some() {
            return Err(
                "すでに接続しているか、接続の途中です。やり直すときは先に切断してください"
                    .to_string(),
            );
        }
        inner.error = None;
        Self::list_devices(&mut inner);
        let device = choose_device(&inner.devices, inner.device)?;
        let kind = inner.kind;
        let session = (inner.starter)(
            Options {
                kind,
                device: Some(device),
                fw: self.fw.clone(),
                fw_config: self.fw_config.clone(),
                pairing_file: self.pairing_path(kind),
                wake_file: self.wake_path(),
                start,
                hints: self.hints,
            },
            self.notifier.clone(),
        );
        {
            let mut sh = self.shared.lock().unwrap();
            sh.engine = Some(session.tx.clone());
            sh.engine_gen += 1;
            sh.wake();
        }
        inner.session = Some(session);
        inner.stopping = false;
        drop(inner);
        self.notifier.notify();
        Ok(())
    }

    /// スリープ中の Switch 2 を起こして、つなぐ。つなぎに行っている途中なら、起こしてからつなぎ直す。
    /// もうつながっているか、起こしている途中なら、何もしない。
    /// unlock: つながったあと A を 1 回押して、ロック画面を閉じる
    pub fn wake(&self, unlock: bool) -> Result<(), String> {
        let mut inner = self.lock();
        self.poll(&mut inner);
        engine::wake_target(&self.pairing_path(inner.kind), &self.wake_path())
            .map_err(|e| format!("{e:#}"))?;
        let Some(session) = &inner.session else {
            drop(inner);
            return self.connect(Start::Wake { unlock });
        };
        if inner.stopping {
            return Err("切断しているところです。終わってからやり直してください".to_string());
        }
        match session.status().phase {
            Phase::Waking | Phase::Handshake | Phase::Ready { .. } => Ok(()),
            Phase::Starting | Phase::Connecting => {
                let _ = session.tx.send(Msg::Console(ConsoleMsg::Wake { unlock }));
                Ok(())
            }
            Phase::Pairing | Phase::Searching => Err(
                "ペアリングの途中か、コントローラーを探しているところです。先に切断 (中止) してください"
                    .to_string(),
            ),
        }
    }

    /// 起こすときにまねるコントローラーを探して登録する (そのコントローラーの HOME を押してもらう)。
    /// 終わったかどうかは `snapshot` で分かる。
    pub fn find_controller(&self) -> Result<(), String> {
        if !self.snapshot().paired {
            return Err(
                "先に普段の接続を済ませてください (起こす相手の Switch を、ペアリングの情報から選びます)"
                    .to_string(),
            );
        }
        self.connect(Start::FindController)
    }

    /// 起こすときにまねるコントローラーを登録する。None なら登録を消す。
    pub fn set_wake_controller(&self, controller: Option<WakeController>) -> Result<(), String> {
        let path = self.wake_path();
        match controller {
            Some(c) => c.save(&path).map_err(|e| format!("{e:#}"))?,
            None => match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("{} を消せません: {e}", path.display()));
                }
                _ => {}
            },
        }
        self.check_files(&mut self.lock());
        self.notifier.notify();
        Ok(())
    }

    /// 切断を頼む。接続していなければ false。止まったかどうかは `snapshot` で分かる。
    pub fn disconnect(&self) -> bool {
        let mut inner = self.lock();
        self.poll(&mut inner);
        let Some(session) = &inner.session else {
            return false;
        };
        session.request_stop();
        inner.stopping = true;
        drop(inner);
        self.stop_scripts();
        self.notifier.notify();
        true
    }

    /// 終了するとき: スクリプトを止め、接続を切り、入力スレッドを止める。
    pub fn shutdown(&self) {
        self.stop_scripts();
        let session = {
            let mut inner = self.lock();
            inner.stopping = true;
            inner.session.take()
        };
        if let Some(session) = session {
            // 起こしている途中なら、ドングルを元のアドレスに戻し終わるまで待つ
            let limit = if session.status().phase == Phase::Waking {
                RESTORE_LIMIT
            } else {
                CLOSE_LIMIT
            };
            session.request_stop();
            let deadline = Instant::now() + limit;
            while session.finished().is_none() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        }
        self.lock().stopping = false;
        let mut sh = self.shared.lock().unwrap();
        sh.engine = None;
        sh.quit = true;
        sh.wake();
    }

    /// 割り当てを書き換えて、ファイルに保存する。
    pub fn edit_mapping(&self, edit: impl FnOnce(&mut Mapping)) {
        let mut inner = self.lock();
        let path = files::mapping_path(&self.base, inner.kind);
        let mut sh = self.shared.lock().unwrap();
        edit(&mut sh.mapping);
        sh.mapping_gen += 1;
        inner.map_notice = sh.mapping.save(&path).err();
    }

    /// API からの入力を書き換える。すぐ Switch へ送られる。
    pub fn remote(&self, change: impl FnOnce(&mut Remote)) {
        let mut sh = self.shared.lock().unwrap();
        change(&mut sh.remote);
        sh.wake();
    }

    /// API からの操作を記録する (画面に出す)。
    pub fn note(&self, what: &str) {
        {
            let mut activity = self.activity.lock().unwrap();
            activity.count += 1;
            activity.last = Some((Instant::now(), what.to_string()));
        }
        self.notifier.notify();
    }

    pub fn activity(&self) -> Activity {
        self.activity.lock().unwrap().clone()
    }

    /// 実行中か順番待ちのスクリプトがあるか。
    pub fn script_running(&self) -> bool {
        self.scripts.load(Ordering::SeqCst) > 0
    }

    /// 実行中と順番待ちのスクリプトをすべて止め、API から押している入力をすべて離す。
    pub fn stop_scripts(&self) {
        self.stop_gen.fetch_add(1, Ordering::SeqCst);
        self.remote(|r| *r = Remote::default());
    }

    /// 動作の列を順に実行する。待ち時間はこのスレッドで眠って作るので、終わるまで戻らない。
    /// 他のスクリプトが実行中なら、それが終わるまで待つ。
    /// 途中で止まった (中止された、接続が切れた) ときは、押していた入力をすべて離してエラーを返す。
    pub fn run(&self, actions: &[Action]) -> Result<(), String> {
        let generation = self.stop_gen.load(Ordering::SeqCst);
        self.scripts.fetch_add(1, Ordering::SeqCst);
        let result = {
            let _turn = self.script_turn.lock().unwrap_or_else(|e| e.into_inner());
            let stopped = || self.stop_gen.load(Ordering::SeqCst) != generation;
            let result = self.run_actions(actions, &stopped);
            if result.is_err() {
                // 順番を持っている間に離す (次のスクリプトの入力は消さない)
                self.remote(|r| *r = Remote::default());
            }
            result
        };
        self.scripts.fetch_sub(1, Ordering::SeqCst);
        result
    }

    fn run_actions(&self, actions: &[Action], stopped: &dyn Fn() -> bool) -> Result<(), String> {
        if stopped() {
            return Err(STOPPED.to_string());
        }
        // 離すだけなら、つながっていなくてもよい。waitready で始まるなら、そこで待つ
        let only_release = actions
            .iter()
            .all(|a| matches!(a, Action::Release(_) | Action::ReleaseAll));
        if !only_release && !matches!(actions.first(), Some(Action::WaitReady)) {
            self.require_ready()?;
        }
        // 待ち時間は予定の時刻で数える (1 回ごとの遅れを積み重ねない)
        let mut at = Instant::now();
        for action in actions {
            if stopped() {
                return Err(STOPPED.to_string());
            }
            match action {
                Action::Press(b) => self.remote(|r| r.buttons.insert(*b)),
                Action::Release(b) => self.remote(|r| r.buttons.remove(*b)),
                Action::ReleaseAll => self.remote(|r| *r = Remote::default()),
                Action::Stick { right, x, y } => self.remote(|r| {
                    if *right {
                        r.right = (*x, *y);
                    } else {
                        r.left = (*x, *y);
                    }
                }),
                Action::Wait(ms) => {
                    at += Duration::from_millis(*ms);
                    self.sleep_until(at, stopped)?;
                }
                Action::WaitReady => {
                    self.wait_ready(WAIT_READY_LIMIT, stopped)?;
                    at = Instant::now();
                }
                other => return Err(format!("この動作は実行できません: {other:?}")),
            }
        }
        Ok(())
    }

    fn require_ready(&self) -> Result<(), String> {
        let snapshot = self.snapshot();
        if snapshot.is_ready() {
            return Ok(());
        }
        Err(match snapshot.phase() {
            None => "Switch に接続していません。先に接続 (connect) してください".to_string(),
            Some(_) => format!(
                "まだ Switch に認識されていません (今の状態: {})。認識されるまで待ってからやり直してください",
                snapshot.label()
            ),
        })
    }

    fn sleep_until(&self, deadline: Instant, stopped: &dyn Fn() -> bool) -> Result<(), String> {
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Ok(());
            }
            if stopped() {
                return Err(STOPPED.to_string());
            }
            if !self.is_ready() {
                return Err("途中で Switch との接続が切れました".to_string());
            }
            thread::sleep((deadline - now).min(Duration::from_millis(10)));
        }
    }

    /// Switch に認識されるまで待つ。
    pub fn wait_ready(&self, limit: Duration, stopped: &dyn Fn() -> bool) -> Result<(), String> {
        let deadline = Instant::now() + limit;
        loop {
            let snapshot = self.snapshot();
            if snapshot.is_ready() {
                return Ok(());
            }
            if snapshot.status.is_none() {
                return Err(match snapshot.error {
                    Some(e) => format!("接続できませんでした: {e}"),
                    None => {
                        "Switch に接続していません。先に接続 (connect) してください".to_string()
                    }
                });
            }
            if stopped() {
                return Err(STOPPED.to_string());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "{} 秒待ちましたが、Switch に認識されませんでした (今の状態: {})",
                    limit.as_secs(),
                    snapshot.label()
                ));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! テスト用: 偽の接続と偽のドングルで動く `Service`。

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{Config, DeviceEntry, Service};
    use crate::files;
    use crate::hci::BdAddr;
    use crate::mixer;
    use crate::msg::ConsoleMsg;
    use crate::procon::Kind;
    use crate::session;
    use crate::storage::Pairing;

    pub struct Rig {
        pub service: Arc<Service>,
        /// 偽の接続が受け取った入力
        pub received: Arc<Mutex<Vec<ConsoleMsg>>>,
        dir: std::path::PathBuf,
        input: Option<std::thread::JoinHandle<()>>,
    }

    pub fn dongle() -> DeviceEntry {
        DeviceEntry {
            id: (0x2357, 0x0604),
            name: "TP-Link UB500 Adapter".to_string(),
            usable: true,
        }
    }

    impl Rig {
        /// 画面無し (キーボードとゲームパッドは読まない) の構成で始める。
        pub fn new(name: &str, devices: Vec<DeviceEntry>) -> Rig {
            Rig::with_step(name, devices, Duration::from_millis(5))
        }

        /// step: 偽の接続が 1 段階進むのに掛かる時間
        pub fn with_step(name: &str, devices: Vec<DeviceEntry>, step: Duration) -> Rig {
            let dir = std::env::temp_dir().join(format!("sbc-svc-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let received = Arc::new(Mutex::new(Vec::new()));
            let sink = received.clone();
            let mut config = Config::new(dir.clone(), Kind::Pro);
            config.local_input = false;
            let service = Service::new(
                config,
                Box::new(move |opts, notifier| session::fake(opts, notifier, step, sink.clone())),
                Box::new(move || Ok(devices.clone())),
            );
            let input = mixer::spawn(service.shared(), None);
            Rig {
                service,
                received,
                dir,
                input: Some(input),
            }
        }

        /// ペアリング済みにする (架空のアドレスとリンクキー)。
        pub fn pair(&self) {
            Pairing {
                adapter: BdAddr::parse("00:1A:7D:DA:71:13").unwrap(),
                switch: BdAddr::parse("98:B6:E9:12:34:56").unwrap(),
                link_key: [0x5A; 16],
            }
            .save(&files::pairing_path(&self.dir, self.service.kind()))
            .unwrap();
            self.service.check_files(&mut self.service.lock());
        }

        /// 偽の接続に届いたボタンの状態を、読みやすい文字列で取り出す。
        pub fn buttons(&self) -> Vec<String> {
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

    impl Drop for Rig {
        fn drop(&mut self) {
            self.service.shutdown();
            if let Some(input) = self.input.take() {
                let _ = input.join();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{Rig, dongle};
    use super::*;
    use crate::console::parse_script;
    use crate::session;

    fn actions(script: &str) -> Vec<Action> {
        parse_script(script, Kind::Pro).unwrap()
    }

    fn never() -> bool {
        false
    }

    #[test]
    fn connects_runs_scripts_and_disconnects() {
        let rig = Rig::new("run", vec![dongle()]);
        let service = &rig.service;
        assert_eq!(service.snapshot().label(), "未接続");
        assert_eq!(service.snapshot().state_name(), "idle");

        // つながっていない間は、押す操作はエラーで知らせる。離すだけなら通る
        let e = service.run(&actions("a")).unwrap_err();
        assert!(e.contains("接続していません"), "{e}");
        service.run(&actions("release")).unwrap();

        service.connect(Start::Auto).unwrap();
        assert!(service.connect(Start::Auto).is_err(), "二重には始めない");
        service.wait_ready(Duration::from_secs(10), &never).unwrap();
        let snapshot = service.snapshot();
        assert_eq!(snapshot.label(), "接続中 (プレイヤー 1)");
        assert_eq!(snapshot.state_name(), "ready");
        // 偽の接続は、ペアリング情報が無ければ「登録の画面にいる」ものとして振る舞う
        assert!(snapshot.registering());

        rig.received.lock().unwrap().clear();
        let started = Instant::now();
        service.run(&actions("l r 30ms; wait 20; a 30ms")).unwrap();
        let took = started.elapsed();
        // 30 + 100 + 20 + 30 + 100 ミリ秒
        assert!(took >= Duration::from_millis(280), "{took:?}");
        assert!(took < Duration::from_millis(1500), "{took:?}");
        assert_eq!(rig.buttons(), ["r+l", "", "a", ""]);

        // 押しっぱなしは、スクリプトが終わっても残る
        service.run(&actions("hold zl; stick l up")).unwrap();
        let sh = service.shared();
        assert_eq!(sh.lock().unwrap().remote.left, (0.0, 1.0));
        assert!(!sh.lock().unwrap().remote.buttons.pressed_names().is_empty());
        service.run(&actions("release")).unwrap();
        assert_eq!(sh.lock().unwrap().remote, Remote::default());

        assert!(service.disconnect());
        let deadline = Instant::now() + Duration::from_secs(10);
        while service.snapshot().status.is_some() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(service.snapshot().label(), "未接続");
        assert!(!service.disconnect());
        assert!(service.shared().lock().unwrap().engine.is_none());
    }

    #[test]
    fn stop_cancels_running_and_queued_scripts_and_releases_everything() {
        let rig = Rig::new("stop", vec![dongle()]);
        let service = rig.service.clone();
        service.connect(Start::Auto).unwrap();
        service.wait_ready(Duration::from_secs(10), &never).unwrap();

        let long = {
            let service = service.clone();
            thread::spawn(move || service.run(&actions("hold a; wait 30000")))
        };
        let queued = {
            let service = service.clone();
            thread::spawn(move || {
                // 先のスクリプトが始まってから並ぶ
                thread::sleep(Duration::from_millis(50));
                service.run(&actions("b"))
            })
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while service.scripts.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(service.script_running());
        assert_eq!(
            service
                .shared()
                .lock()
                .unwrap()
                .remote
                .buttons
                .pressed_names(),
            ["a"]
        );

        service.stop_scripts();
        assert_eq!(long.join().unwrap().unwrap_err(), STOPPED);
        assert_eq!(queued.join().unwrap().unwrap_err(), STOPPED);
        assert!(!service.script_running());
        assert_eq!(service.shared().lock().unwrap().remote, Remote::default());
        // 止めたあとは、また実行できる
        service.run(&actions("x 10ms")).unwrap();
    }

    #[test]
    fn scripts_stop_when_the_connection_ends() {
        let rig = Rig::new("lost", vec![dongle()]);
        let service = rig.service.clone();
        service.connect(Start::Auto).unwrap();
        service.wait_ready(Duration::from_secs(10), &never).unwrap();
        let running = {
            let service = service.clone();
            thread::spawn(move || service.run(&actions("hold a; wait 30000")))
        };
        thread::sleep(Duration::from_millis(50));
        service.disconnect();
        let e = running.join().unwrap().unwrap_err();
        assert!(e == STOPPED || e.contains("切れました"), "{e}");
        assert_eq!(service.shared().lock().unwrap().remote, Remote::default());
    }

    #[test]
    fn dongle_problems_stop_connect_with_an_explanation() {
        let rig = Rig::new("nodongle", Vec::new());
        let e = rig.service.connect(Start::Auto).unwrap_err();
        assert!(e.contains("見つかりません"), "{e}");
        assert_eq!(rig.service.snapshot().device_problem(), Some(e));
        assert!(rig.service.snapshot().status.is_none());
        // waitready で始まるスクリプトは、接続していなければすぐエラーになる
        let e = rig.service.run(&actions("waitready; a")).unwrap_err();
        assert!(e.contains("接続していません"), "{e}");
    }

    /// 接続が終わる (未接続に戻る) まで待つ。
    fn wait_idle(service: &Service) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshot = service.snapshot();
            if snapshot.status.is_none() {
                return snapshot;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn waking_needs_a_pairing_and_a_registered_controller() {
        let rig = Rig::new("wake", vec![dongle()]);
        let service = &rig.service;
        let limit = Duration::from_secs(10);

        // 足りないものを、順に案内する
        assert!(!service.snapshot().can_wake());
        assert!(service.wake(false).unwrap_err().contains("ペアリング"));
        assert!(service.find_controller().unwrap_err().contains("接続"));
        rig.pair();
        assert!(!service.snapshot().can_wake());
        assert!(service.wake(false).unwrap_err().contains("登録"));
        assert!(service.snapshot().status.is_none(), "始めていない");

        // 探すと登録される。Switch にはつながらない
        service.find_controller().unwrap();
        let snapshot = wait_idle(service);
        assert_eq!(snapshot.error, None);
        assert_eq!(snapshot.wake_controller, Some(session::fake_controller()));
        assert!(snapshot.can_wake());

        service.wake(true).unwrap();
        service.wait_ready(limit, &never).unwrap();
        let status = service.snapshot().status.unwrap();
        assert_eq!(status.wake, Some(crate::wake::Outcome::Answered));
        assert!(!status.registering, "ペアリングし直しではない");
        // もうつながっているときに頼まれても、そのまま
        service.wake(true).unwrap();
        assert!(service.is_ready());
        service.disconnect();
        wait_idle(service);

        // 登録を消すと、起こせなくなる。2 回消しても困らない
        service.set_wake_controller(None).unwrap();
        service.set_wake_controller(None).unwrap();
        assert!(!service.snapshot().can_wake());
        assert!(service.wake(false).is_err());
    }

    #[test]
    fn waking_can_start_while_connecting() {
        let rig = Rig::with_step("wake-later", vec![dongle()], Duration::from_millis(400));
        let service = &rig.service;
        rig.pair();
        service
            .set_wake_controller(Some(session::fake_controller()))
            .unwrap();
        service.connect(Start::Auto).unwrap();
        let wait = |name: &str| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while service.snapshot().state_name() != name {
                assert!(Instant::now() < deadline, "{name}");
                thread::sleep(Duration::from_millis(2));
            }
        };
        wait("connecting");
        service.wake(false).unwrap();
        wait("waking");
        // 重ねて頼まれても困らない
        service.wake(false).unwrap();
        // 探すのは、接続を終えてから
        assert!(service.find_controller().is_err());
    }

    #[test]
    fn choosing_a_dongle() {
        let internal = DeviceEntry {
            id: (0x0E8D, 0x0717),
            name: "Wireless_Device".to_string(),
            usable: false,
        };
        let one = [dongle()];
        let both = [internal.clone(), dongle()];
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
            choose_device(&[internal], None)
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
            dongle(),
            DeviceEntry {
                id: (1, 2),
                ..dongle()
            },
        ];
        assert!(choose_device(&two, None).unwrap_err().contains("複数"));
    }
}
