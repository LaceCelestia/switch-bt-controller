//! Switch との接続を保つ本体。ドングルを初期化し、ペアリング・再接続・入力レポートの送信を回し続ける。
//! コマンドライン版と画面付き版の両方がこれを使う。

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use crate::hci::{self, BdAddr, op};
use crate::host::{ControllerInfo, Host, HostEvent, Transport};
use crate::msg::{ConsoleMsg, Incoming, Msg};
use crate::notify::Notifier;
use crate::procon::{self, Buttons, Kind, ProCon};
use crate::setup::Link;
use crate::storage::{Pairing, WakeController};
use crate::wake::{self, Outcome, Timing};
use crate::{console, setup, usb};

/// 起動時の動作。
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Start {
    /// ペアリング済みなら再接続、まだならペアリング待ち受け
    Auto,
    /// ペアリングし直す
    Pair,
    /// ペアリング済みの Switch へ再接続する (情報が無ければエラー)
    Connect,
    /// スリープ中の Switch 2 を起こしてから、ペアリング済みの相手として接続する。
    /// unlock: 認識されたあと A を 1 回押して、ロック画面を閉じる
    Wake { unlock: bool },
    /// 起こすときにまねるコントローラーを探して登録する。Switch にはつながない
    FindController,
}

/// 認識されたときに出す案内の種類。
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Hints {
    /// コマンドを入力して操作する
    Commands,
    /// 操作モード (キーボードとゲームパッド) にすぐ入る
    PlayMode,
    /// 画面付き版 (案内は画面側が出す)
    Gui,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub kind: Kind,
    /// 使うドングルの VID:PID。None なら自動で選ぶ
    pub device: Option<(u16, u16)>,
    pub fw: Option<PathBuf>,
    pub fw_config: Option<PathBuf>,
    pub pairing_file: PathBuf,
    /// スリープから起こすときにまねるコントローラーの保存先
    pub wake_file: PathBuf,
    pub start: Start,
    pub hints: Hints,
}

/// 接続の進み具合。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    /// ドングルを初期化している
    #[default]
    Starting,
    /// スリープ中の Switch 2 を起こしている
    Waking,
    /// 起こすときにまねるコントローラーを探している
    Searching,
    /// 検出可能にして Switch からの接続を待っている
    Pairing,
    /// ペアリング済みの Switch へ接続を試みている
    Connecting,
    /// つながり、Switch と初期化のやり取りをしている
    Handshake,
    /// コントローラーとして認識された
    Ready { player: Option<u8> },
}

/// 画面表示用の状態。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Status {
    pub phase: Phase,
    /// ドングルのアドレス
    pub adapter: Option<BdAddr>,
    /// ペアリング済みの Switch のアドレス
    pub switch: Option<BdAddr>,
    /// 今回の起動でペアリングした (Switch は「持ちかた/順番を変える」画面にいる)
    pub registering: bool,
    /// 起こしてからつなぐときの、起動信号への反応。起こしていなければ None
    pub wake: Option<Outcome>,
    /// つながった直後に、Switch 側から切られることが続いている
    pub refused: bool,
}

/// 状態を書き込む先と、書き込んだことを知らせる口 (画面付き版と API)。
#[derive(Clone)]
pub struct StatusSink {
    pub status: Arc<Mutex<Status>>,
    pub changed: Notifier,
}

impl StatusSink {
    fn put(&self, status: Status) {
        *self.status.lock().unwrap() = status;
        self.changed.notify();
    }
}

#[cfg(windows)]
pub fn raise_timer_resolution() {
    use std::ffi::c_void;

    // 既定のタイマー精度 (約 15.6ms) では 15ms 周期のレポートが揃わないので 1ms に上げる
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn SetProcessInformation(
            process: *mut c_void,
            class: u32,
            information: *const c_void,
            size: u32,
        ) -> i32;
    }
    /// PROCESS_POWER_THROTTLING_STATE
    #[repr(C)]
    struct PowerThrottling {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }
    const PROCESS_POWER_THROTTLING: u32 = 4;
    const CURRENT_VERSION: u32 = 1;
    const EXECUTION_SPEED: u32 = 0x1;
    const IGNORE_TIMER_RESOLUTION: u32 = 0x4;
    unsafe {
        timeBeginPeriod(1);
        // Windows 11 は、ウィンドウが最小化されたり他のウィンドウに隠れたりしたプログラムの
        // タイマー精度の指定を無視し、省電力向けに処理を遅くすることがある。
        // ゲームの画面を前に出して遊ぶ間もレポートの間隔が乱れないよう、どちらも対象から外してもらう。
        // (Windows 10 にはこの指定が無く、失敗するだけで害は無い)
        for mask in [IGNORE_TIMER_RESOLUTION, EXECUTION_SPEED] {
            let state = PowerThrottling {
                version: CURRENT_VERSION,
                control_mask: mask,
                state_mask: 0,
            };
            SetProcessInformation(
                GetCurrentProcess(),
                PROCESS_POWER_THROTTLING,
                (&raw const state).cast(),
                size_of::<PowerThrottling>() as u32,
            );
        }
    }
}

#[cfg(not(windows))]
pub fn raise_timer_resolution() {}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    /// 検出可能にして Switch からの接続を待つ
    Pair,
    /// ペアリング済みの Switch へこちらから接続する
    Connect,
}

pub struct Engine {
    opts: Options,
    kind: Kind,
    host: Host,
    procon: ProCon,
    mode: Mode,
    pairing: Option<Pairing>,
    next_report: Instant,
    retry_at: Option<Instant>,
    attempts: u32,
    ready_announced: bool,
    /// 今の接続で、HID のチャンネルまで開いた
    hid_opened: bool,
    /// 認識される前に Switch 側から切られた回数。認識されると 0 に戻る
    refusals: u32,
    /// ドングルの準備をしている間に届いた操作。動き始めたら、届いた順に反映する
    deferred: Vec<ConsoleMsg>,
    /// 起こしてからつないでいるときの、起動信号への反応
    wake: Option<Outcome>,
    /// ロック画面を閉じるために A を押しておく間 (始まり, 終わり)
    unlock_press: Option<(Instant, Instant)>,
    timing: Timing,
    /// 状態の変化を書き込む先
    sink: Option<StatusSink>,
    last_status: Status,
}

/// 動き続けるのをやめる理由。
enum Exit {
    Quit,
    /// 起こしてからつなぎ直す
    Wake {
        unlock: bool,
    },
}

/// この回数だけ続けて切られたら、断られているとみなして案内を出す。
const REFUSED_AFTER: u32 = 2;

/// この回数だけ続けて返事が無ければ、断られていたのは前の話とみなす (スリープに入ったなど)。
const REFUSAL_FORGOTTEN_AFTER: u32 = 5;

const PAIR_GUIDE: &str = "Switch の HOME メニューで「コントローラー」→「持ちかた/順番を変える」を開いてください。\n接続を待っています…";

/// ペアリング済みの Switch の情報を読む。
fn load_pairing(path: &Path) -> Result<Pairing> {
    Pairing::load(path).ok_or_else(|| {
        anyhow!("Switch とまだペアリングしていません。Switch を起こした状態で、先に普段の接続を済ませてください")
    })
}

/// スリープから起こすのに必要な情報を集める。足りなければ、何をすればよいかをエラーで返す。
pub fn wake_target(pairing_file: &Path, wake_file: &Path) -> Result<wake::Target> {
    let pairing = load_pairing(pairing_file)?;
    let controller = WakeController::load(wake_file).ok_or_else(|| {
        anyhow!("起こすときに信号をまねるコントローラーが、まだ登録されていません。Switch 2 に登録してあるプロコン2 を、画面付き版の「スリープから起こす」か、コマンドの wake-setup で登録してください")
    })?;
    Ok(wake::Target {
        controller,
        switch: pairing.switch,
    })
}

fn setup_options(opts: &Options) -> setup::Options {
    setup::Options {
        name: opts.kind.device_name(),
        fw: opts.fw.clone(),
        fw_config: opts.fw_config.clone(),
        search_dirs: setup::default_search_dirs(),
    }
}

/// ドングルを初期化する。
/// 起こす途中で強制終了されたなどで、まねたアドレスのまま残っていたら、元に戻してから初期化し直す。
fn init_dongle(link: &Link, opts: &Options, timing: &Timing) -> Result<ControllerInfo> {
    let setup_opts = setup_options(opts);
    let info = setup::init(link, &setup_opts)?;
    let imitated = WakeController::load(&opts.wake_file).map(|c| c.addr);
    if Some(info.addr) != imitated {
        return Ok(info);
    }
    log::info!("ドングルに、前に起こしたときのアドレスが残っています。元に戻します");
    wake::restore(link, timing)?;
    let info = setup::init(link, &setup_opts)?;
    if Some(info.addr) == imitated {
        log::warn!(
            "起こすときにまねるコントローラーとして、このドングル自身のアドレスが登録されています。登録し直してください"
        );
    }
    Ok(info)
}

/// 起こすときにまねるコントローラーを、その信号を受信して探し、登録する。
pub fn find_controller(
    opts: &Options,
    tx: Sender<Msg>,
    rx: &Receiver<Msg>,
    sink: Option<&StatusSink>,
) -> Result<WakeController> {
    // 足りないものがあれば、ドングルに触る前に知らせる
    load_pairing(&opts.pairing_file)?;
    let transport = usb::UsbTransport::open(opts.device, tx)?;
    search_controller(&transport, opts, rx, sink, &Timing::default())
}

pub(crate) fn search_controller(
    transport: &dyn Transport,
    opts: &Options,
    rx: &Receiver<Msg>,
    sink: Option<&StatusSink>,
    timing: &Timing,
) -> Result<WakeController> {
    let pairing = load_pairing(&opts.pairing_file)?;
    let link = Link::new(transport, rx);
    let found = init_dongle(&link, opts, timing).and_then(|info| {
        if let Some(sink) = sink {
            sink.put(Status {
                phase: Phase::Searching,
                adapter: Some(info.addr),
                switch: Some(pairing.switch),
                ..Status::default()
            });
        }
        log::info!(
            "Switch 2 をスリープにしてから、プロコン2 をドングルの近くに置いて、HOME ボタンを押してください ({} 秒以内)…",
            timing.find_limit.as_secs()
        );
        wake::find_controller(&link, pairing.switch, timing)
    });
    let _ = transport.send_command(&hci::command(op::RESET, &[]));
    let found = found?;
    found.save(&opts.wake_file)?;
    log::info!(
        "{} を登録しました。スリープ中の Switch 2 を起こせます",
        found.label()
    );
    Ok(found)
}

impl Engine {
    /// ドングルを開いて初期化し、接続を始められる状態にする。
    /// tx は USB の受信スレッドがメッセージを送る先、rx はその受け口。
    pub fn start(
        opts: Options,
        tx: Sender<Msg>,
        rx: &Receiver<Msg>,
        sink: Option<StatusSink>,
    ) -> Result<Engine> {
        // 足りないものがあれば、ドングルに触る前に知らせる
        if matches!(opts.start, Start::Wake { .. }) {
            wake_target(&opts.pairing_file, &opts.wake_file)?;
        }
        let transport = usb::UsbTransport::open(opts.device, tx)?;
        Engine::prepare(Box::new(transport), opts, rx, sink, Timing::default())
    }

    /// 開いたドングルを初期化して、接続を始められる状態にする。
    /// 起こしてからつなぐときは、先に起動信号を送る。
    pub(crate) fn prepare(
        transport: Box<dyn Transport>,
        opts: Options,
        rx: &Receiver<Msg>,
        sink: Option<StatusSink>,
        timing: Timing,
    ) -> Result<Engine> {
        let kind = opts.kind;
        let put = |status: Status| {
            if let Some(sink) = &sink {
                sink.put(status);
            }
        };
        let link = Link::new(transport.as_ref(), rx);
        let mut outcome = None;
        if matches!(opts.start, Start::Wake { .. }) {
            let target = wake_target(&opts.pairing_file, &opts.wake_file)?;
            put(Status {
                phase: Phase::Waking,
                switch: Some(target.switch),
                ..Status::default()
            });
            log::info!("スリープ中の Switch 2 を起こします…");
            let woke = wake::wake(&link, &setup_options(&opts), &target, &timing)
                .context("Switch 2 を起こせませんでした")?;
            if woke == Outcome::NoAnswer {
                log::warn!(
                    "起動信号に Switch が反応しませんでした。もう起きているかもしれないので、このままつなぎに行きます"
                );
            }
            outcome = Some(woke);
        }
        put(Status {
            wake: outcome,
            ..Status::default()
        });
        let info = init_dongle(&link, &opts, &timing)?;
        log::info!(
            "ドングルを {} として初期化しました (アドレス {})",
            kind.device_name(),
            info.addr
        );

        let mut pairing = Pairing::load(&opts.pairing_file);
        let mut unpaired = "ペアリング情報がありません。先にペアリングしてください";
        if let Some(p) = pairing.as_ref().filter(|p| p.adapter != info.addr) {
            log::warn!(
                "保存済みのペアリング情報は別のドングル ({}) のものなので使いません",
                p.adapter
            );
            unpaired = "保存済みのペアリング情報は、別のドングルのものです。このドングルでペアリングし直してください";
            pairing = None;
        }
        let mode = match (opts.start, &pairing) {
            (Start::Pair, _) | (Start::Auto, None) => Mode::Pair,
            (_, None) => bail!(unpaired),
            _ => Mode::Connect,
        };

        let mut deferred = link.take_deferred();
        if outcome.is_some() {
            // 起こしている間に重ねて頼まれた分は、もう済んでいる
            deferred.retain(|m| !matches!(m, ConsoleMsg::Wake { .. }));
        }
        let mut host = Host::new(transport, info.clone());
        host.product_id = kind.product_id();
        if let Some(p) = &pairing {
            host.set_link_key(p.switch, p.link_key);
        }
        Ok(Engine {
            host,
            kind,
            procon: ProCon::new(kind, info.addr.to_be_bytes()),
            mode,
            pairing: if mode == Mode::Pair { None } else { pairing },
            next_report: Instant::now(),
            retry_at: None,
            attempts: 0,
            ready_announced: false,
            hid_opened: false,
            refusals: 0,
            deferred,
            wake: outcome,
            unlock_press: None,
            timing,
            sink,
            last_status: Status::default(),
            opts,
        })
    }

    /// 起こしてからつなぎ直す。押しているボタンとスティックの位置は引き継ぐ。
    fn wake_again(mut self, unlock: bool, rx: &Receiver<Msg>) -> Result<Engine> {
        let inputs = (
            self.procon.buttons,
            self.procon.left_stick,
            self.procon.right_stick,
        );
        let opts = Options {
            start: Start::Wake { unlock },
            ..self.opts
        };
        let transport = self.host.into_transport();
        let mut engine = Engine::prepare(transport, opts, rx, self.sink, self.timing)?;
        (
            engine.procon.buttons,
            engine.procon.left_stick,
            engine.procon.right_stick,
        ) = inputs;
        // 起こす前に届いていて、まだ反映していない操作を先にする
        self.deferred.append(&mut engine.deferred);
        engine.deferred = self.deferred;
        Ok(engine)
    }

    /// ドングルをリセットして止める。
    pub fn shutdown(&mut self) {
        self.host.shutdown();
    }

    pub fn status(&self) -> Status {
        let phase = if self.procon.is_ready() && self.host.hid_open() {
            Phase::Ready {
                player: self.procon.player_lights.and_then(procon::player_number),
            }
        } else if self.host.is_connected() {
            Phase::Handshake
        } else if self.mode == Mode::Pair {
            Phase::Pairing
        } else {
            Phase::Connecting
        };
        Status {
            phase,
            adapter: Some(self.host.info.addr),
            switch: self.pairing.as_ref().map(|p| p.switch),
            registering: self.mode == Mode::Pair,
            wake: self.wake,
            refused: self.refusals >= REFUSED_AFTER,
        }
    }

    fn publish_status(&mut self) {
        let now = self.status();
        if let Some(sink) = &self.sink
            && now != self.last_status
        {
            sink.put(now.clone());
            self.last_status = now;
        }
    }

    fn begin(&mut self) {
        match self.mode {
            Mode::Pair => {
                self.host.pairing_mode = true;
                self.host.set_scan(3);
                log::info!("{PAIR_GUIDE}");
            }
            Mode::Connect => {
                self.host.pairing_mode = false;
                self.try_connect();
            }
        }
    }

    fn try_connect(&mut self) {
        let Some(p) = &self.pairing else { return };
        if self.attempts == 0 {
            log::info!("Switch ({}) へ接続しています…", p.switch);
        }
        self.attempts += 1;
        self.retry_at = None;
        self.host.connect(p.switch);
    }

    fn on_host_event(&mut self, ev: HostEvent) {
        let now = Instant::now();
        match ev {
            HostEvent::Connected { peer, incoming } => {
                self.attempts = 0;
                if incoming {
                    log::info!("Switch ({peer}) から接続されました。ペアリング中…");
                } else {
                    log::info!("Switch ({peer}) とつながりました。認証中…");
                }
            }
            HostEvent::LinkKey { peer, key } => {
                let p = Pairing {
                    adapter: self.host.info.addr,
                    switch: peer,
                    link_key: key,
                };
                match p.save(&self.opts.pairing_file) {
                    Ok(()) => log::info!(
                        "ペアリング完了。情報を {} に保存しました",
                        self.opts.pairing_file.display()
                    ),
                    Err(e) => log::warn!("ペアリングは完了しましたが保存に失敗しました: {e}"),
                }
                self.pairing = Some(p);
            }
            HostEvent::HidOpen { .. } => {
                self.hid_opened = true;
                // つながる途中で押されていたボタンやスティックは、そのまま引き継ぐ
                self.reset_procon();
                self.next_report = now;
                log::info!("HID チャンネルが開きました。Switch の応答を待っています…");
            }
            HostEvent::Interrupt(data) => {
                let was_talking = self.procon.got_output;
                if let Some(reply) = self.procon.handle_output(&data) {
                    self.host.send_interrupt(&reply, false);
                    self.next_report = now + self.procon.report_interval();
                } else if !was_talking {
                    self.next_report = now;
                }
                if self.procon.is_ready() && !self.ready_announced {
                    self.ready_announced = true;
                    self.refusals = 0;
                    console::READY.store(true, Ordering::Relaxed);
                    let n = self
                        .procon
                        .player_lights
                        .and_then(procon::player_number)
                        .map(|n| format!(" (プレイヤー {n})"))
                        .unwrap_or_default();
                    match self.opts.hints {
                        Hints::Commands => log::info!(
                            "コントローラーとして認識されました{n}。コマンドを入力できます (help で一覧、play でキーボード・ゲームパッド操作、quit で終了)"
                        ),
                        _ => log::info!("コントローラーとして認識されました{n}"),
                    }
                    if self.mode == Mode::Pair {
                        let hint = match (self.kind, self.opts.hints) {
                            (Kind::Pro, Hints::Commands) => {
                                "まず `l r` で L+R を押し、`a` で画面を閉じてください"
                            }
                            (Kind::Pro, Hints::PlayMode) => {
                                "まず L+R を押し、A で画面を閉じてください (割り当て表のキーやボタンで操作します)"
                            }
                            (Kind::Pro, Hints::Gui) => "まず L+R を押し、A で画面を閉じてください",
                            (Kind::JoyConL, Hints::Commands) => {
                                "`sl sr` で SL+SR を押すと横持ちの 1 本として登録されます (横持ちの A は `down`)"
                            }
                            (Kind::JoyConR, Hints::Commands) => {
                                "`sl sr` で SL+SR を押すと横持ちの 1 本として登録されます (横持ちの A は `x`)"
                            }
                            (_, Hints::PlayMode) => {
                                "SL+SR を押すと横持ちの 1 本として登録されます (割り当て表のキーやボタンで操作します)"
                            }
                            (_, Hints::Gui) => "SL+SR を押すと横持ちの 1 本として登録されます",
                        };
                        log::info!("「持ちかた/順番を変える」画面では、{hint}");
                    }
                    self.schedule_unlock(now);
                }
            }
            HostEvent::Control(data) => log::debug!("HID Control: {:02X?}", data),
            HostEvent::ConnectFailed { status } => {
                if self.attempts == 1 || self.attempts.is_multiple_of(10) {
                    log::info!(
                        "Switch に接続できません: {} (0x{status:02X})。Switch の電源が入っていて近くにあるか確認してください。再試行を続けます…",
                        hci::status_name(status)
                    );
                }
                if self.attempts >= REFUSAL_FORGOTTEN_AFTER {
                    self.refusals = 0;
                }
                self.retry_at = Some(now + Duration::from_secs(3));
            }
            HostEvent::AuthFailed { status } => {
                log::warn!(
                    "認証に失敗しました: {} (0x{status:02X})。Switch 側の登録が消えているようなので、ペアリングからやり直します",
                    hci::status_name(status)
                );
                self.pairing = None;
                self.mode = Mode::Pair;
            }
            HostEvent::Disconnected { reason } => {
                log::info!(
                    "切断されました: {} (0x{reason:02X})",
                    hci::status_name(reason)
                );
                let opened = std::mem::take(&mut self.hid_opened);
                if std::mem::take(&mut self.ready_announced) {
                    // 起こしてつなぐのは、もう済んでいる
                    self.wake = None;
                } else if opened && reason == hci::REMOTE_TERMINATED {
                    self.refusals += 1;
                    if self.refusals == REFUSED_AFTER {
                        log::warn!(
                            "つながった直後に、Switch 側から切られることが続いています。プロコン2 など、ほかのコントローラーがつながっていると断られることがあります。そのコントローラーのシンクロボタンを 1 回短く押して切ると、自動でつなぎ直します"
                        );
                    }
                }
                console::READY.store(false, Ordering::Relaxed);
                self.unlock_press = None;
                self.reset_procon();
                if self.pairing.is_some() {
                    // 一度ペアリングできていれば、以後はこちらから再接続する
                    self.mode = Mode::Connect;
                    self.host.pairing_mode = false;
                    self.attempts = 0;
                    self.retry_at = Some(now + self.timing.reconnect_delay);
                } else {
                    self.begin();
                }
            }
        }
    }

    /// Switch とのやり取りの状態を最初からにする。押しているボタンとスティックの位置は残す。
    fn reset_procon(&mut self) {
        let (buttons, l, r) = (
            self.procon.buttons,
            self.procon.left_stick,
            self.procon.right_stick,
        );
        self.procon = ProCon::new(self.kind, self.host.info.addr.to_be_bytes());
        (
            self.procon.buttons,
            self.procon.left_stick,
            self.procon.right_stick,
        ) = (buttons, l, r);
    }

    /// 起こしてつないだときに頼まれていれば、ロック画面を閉じるために A を 1 回だけ押す用意をする。
    fn schedule_unlock(&mut self, now: Instant) {
        let Start::Wake { unlock: true } = self.opts.start else {
            return;
        };
        // つなぎ直したときに、もう一度押さないようにする
        self.opts.start = Start::Connect;
        if self.wake != Some(Outcome::Answered) {
            // 初めから起きていたのなら、A はゲームに届いてしまう
            log::info!("起動信号への反応が無かったので、ロック画面を閉じる A は押しません");
            return;
        }
        let from = now + self.timing.unlock_delay;
        self.unlock_press = Some((from, from + Duration::from_millis(console::TAP_MS)));
    }

    /// Switch へ送る入力レポート。ロック画面を閉じる A は、手元の入力に重ねる。
    fn input_report(&mut self, now: Instant) -> Vec<u8> {
        let held = self.procon.buttons;
        match self.unlock_press {
            Some((_, until)) if now >= until => {
                self.unlock_press = None;
                log::info!("ロック画面を閉じるために、A を 1 回押しました");
            }
            Some((from, _)) if now >= from => {
                // A の無い Joy-Con (L) では、横持ちで A の位置に来る下ボタン
                let name = if self.kind == Kind::JoyConL {
                    "down"
                } else {
                    "a"
                };
                if let Ok(a) = Buttons::lookup(name, self.kind) {
                    self.procon.buttons.insert(a);
                }
            }
            _ => {}
        }
        let report = self.procon.input_report();
        self.procon.buttons = held;
        report
    }

    /// 操作を反映する。動き続けるのをやめる操作なら、その理由を返す。
    fn on_console(&mut self, m: ConsoleMsg) -> Option<Exit> {
        match m {
            ConsoleMsg::Press(b) => self.procon.buttons.insert(b),
            ConsoleMsg::Release(b) => self.procon.buttons.remove(b),
            ConsoleMsg::SetButtons(b) => self.procon.buttons = b,
            // 付いていない側のスティックは動かさない (0 のまま送る)
            ConsoleMsg::Stick { right: false, x, y } if self.kind.has_left_stick() => {
                self.procon.left_stick = (x, y)
            }
            ConsoleMsg::Stick { right: true, x, y } if self.kind.has_right_stick() => {
                self.procon.right_stick = (x, y)
            }
            ConsoleMsg::Stick { .. } => {}
            ConsoleMsg::Status => self.print_status(),
            ConsoleMsg::Wake { unlock } => {
                if self.host.is_connected() {
                    log::info!("Switch とつながっているので、起こす必要はありません");
                } else {
                    match wake_target(&self.opts.pairing_file, &self.opts.wake_file) {
                        Ok(_) => return Some(Exit::Wake { unlock }),
                        Err(e) => log::warn!("{e:#}"),
                    }
                }
            }
            ConsoleMsg::Quit => return Some(Exit::Quit),
        }
        None
    }

    pub fn print_status(&self) {
        let state = if self.procon.is_ready() && self.host.hid_open() {
            match self.procon.player_lights.and_then(procon::player_number) {
                Some(n) => format!("接続中 (プレイヤー {n})"),
                None => "接続中".to_string(),
            }
        } else if self.host.hid_open() {
            "Switch と初期化のやり取り中".to_string()
        } else if self.host.is_connected() {
            "リンク確立、HID チャンネル待ち".to_string()
        } else if self.mode == Mode::Pair {
            "ペアリング待ち受け中".to_string()
        } else {
            "再接続を試行中".to_string()
        };
        println!("コントローラー: {}", self.kind.device_name());
        println!("状態: {state}");
        println!("ドングル: {}", self.host.info.addr);
        if let Some(p) = &self.pairing {
            println!("Switch: {}", p.switch);
        }
        let pressed = self.procon.buttons.pressed_names();
        println!(
            "押しているボタン: {}",
            if pressed.is_empty() {
                "なし".to_string()
            } else {
                pressed.join(" ")
            }
        );
    }

    /// 終了時に Switch へ切断を伝える (黙って消えると Switch 側はしばらく接続中のままになる)。
    fn hang_up(&mut self, rx: &Receiver<Msg>) {
        if !self.host.is_connected() {
            return;
        }
        self.host.disconnect();
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.host.is_connected() {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Msg::Hci(Incoming::Event(e))) => self.host.on_event(&e),
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    /// 終了を頼まれるまで動かし続け、最後にドングルをリセットする。
    pub fn run(mut self, rx: &Receiver<Msg>) -> Result<()> {
        loop {
            match self.keep_connected(rx) {
                Ok(Exit::Quit) => {
                    self.shutdown();
                    return Ok(());
                }
                Ok(Exit::Wake { unlock }) => self = self.wake_again(unlock, rx)?,
                Err(e) => {
                    self.shutdown();
                    return Err(e);
                }
            }
        }
    }

    fn keep_connected(&mut self, rx: &Receiver<Msg>) -> Result<Exit> {
        self.begin();
        self.publish_status();
        let mut deferred = std::mem::take(&mut self.deferred).into_iter();
        while let Some(m) = deferred.next() {
            if let Some(exit) = self.on_console(m) {
                self.deferred = deferred.collect();
                return Ok(exit);
            }
        }
        loop {
            let now = Instant::now();
            let mut deadline = now + Duration::from_millis(500);
            if self.host.hid_open() {
                deadline = deadline.min(self.next_report);
            }
            if let Some(t) = self.retry_at {
                deadline = deadline.min(t);
            }
            match rx.recv_timeout(deadline.saturating_duration_since(now)) {
                Ok(Msg::Hci(Incoming::Event(e))) => self.host.on_event(&e),
                Ok(Msg::Hci(Incoming::Acl(a))) => self.host.on_acl(&a),
                Ok(Msg::Hci(Incoming::Error(s))) => bail!(s),
                Ok(Msg::Console(m)) => match self.on_console(m) {
                    Some(Exit::Quit) => {
                        self.hang_up(rx);
                        return Ok(Exit::Quit);
                    }
                    Some(exit) => return Ok(exit),
                    None => {}
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("受信スレッドが終了しました"),
            }
            while let Some(ev) = self.host.poll() {
                self.on_host_event(ev);
            }
            self.publish_status();
            if let Some(e) = self.host.fatal.take() {
                bail!(e);
            }
            let now = Instant::now();
            if self.host.hid_open() && now >= self.next_report {
                let report = self.input_report(now);
                self.host.send_interrupt(&report, true);
                self.next_report = now + self.procon.report_interval();
            }
            if self.retry_at.is_some_and(|t| now >= t)
                && !self.host.is_connected()
                && !self.host.is_connecting()
            {
                self.try_connect();
            }
        }
    }
}
