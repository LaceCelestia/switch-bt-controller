//! Switch との接続を保つ本体。ドングルを初期化し、ペアリング・再接続・入力レポートの送信を回し続ける。
//! コマンドライン版と画面付き版の両方がこれを使う。

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::hci::{self, BdAddr};
use crate::host::{Host, HostEvent};
use crate::msg::{ConsoleMsg, Incoming, Msg};
use crate::procon::{self, Kind, ProCon};
use crate::storage::Pairing;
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

pub struct Options {
    pub kind: Kind,
    /// 使うドングルの VID:PID。None なら自動で選ぶ
    pub device: Option<(u16, u16)>,
    pub fw: Option<PathBuf>,
    pub fw_config: Option<PathBuf>,
    pub pairing_file: PathBuf,
    pub start: Start,
    pub hints: Hints,
}

/// 接続の進み具合。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    /// ドングルを初期化している
    #[default]
    Starting,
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
    kind: Kind,
    host: Host,
    procon: ProCon,
    mode: Mode,
    pairing: Option<Pairing>,
    pairing_path: PathBuf,
    next_report: Instant,
    retry_at: Option<Instant>,
    attempts: u32,
    ready_announced: bool,
    hints: Hints,
    /// 状態の変化を書き込む先と、書き込んだことを知らせる関数 (画面付き版と API)
    status: Option<StatusSink>,
    last_status: Status,
}

/// 状態を書き込む先と、書き込んだことを知らせる関数。
type StatusSink = (Arc<Mutex<Status>>, Box<dyn Fn() + Send>);

const PAIR_GUIDE: &str = "Switch の HOME メニューで「コントローラー」→「持ちかた/順番を変える」を開いてください。\n接続を待っています…";

impl Engine {
    /// ドングルを開いて初期化し、接続を始められる状態にする。
    /// tx は USB の受信スレッドがメッセージを送る先、rx はその受け口。
    pub fn start(opts: Options, tx: Sender<Msg>, rx: &Receiver<Msg>) -> Result<Engine> {
        let kind = opts.kind;
        let transport = usb::UsbTransport::open(opts.device, tx)?;
        let setup_opts = setup::Options {
            name: kind.device_name(),
            fw: opts.fw,
            fw_config: opts.fw_config,
            search_dirs: setup::default_search_dirs(),
        };
        let info = setup::init(&transport, rx, &setup_opts)?;
        log::info!(
            "ドングルを {} として初期化しました (アドレス {})",
            kind.device_name(),
            info.addr
        );

        let mut pairing = Pairing::load(&opts.pairing_file);
        if let Some(p) = pairing.as_ref().filter(|p| p.adapter != info.addr) {
            log::warn!(
                "保存済みのペアリング情報は別のドングル ({}) のものなので使いません",
                p.adapter
            );
            pairing = None;
        }
        let mode = match (opts.start, &pairing) {
            (Start::Pair, _) | (Start::Auto, None) => Mode::Pair,
            (Start::Connect, None) => {
                bail!("ペアリング情報がありません。先にペアリングしてください")
            }
            _ => Mode::Connect,
        };

        let mut host = Host::new(Box::new(transport), info.clone());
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
            pairing_path: opts.pairing_file,
            next_report: Instant::now(),
            retry_at: None,
            attempts: 0,
            ready_announced: false,
            hints: opts.hints,
            status: None,
            last_status: Status::default(),
        })
    }

    /// 状態が変わるたびに書き込む先と、そのとき呼ぶ関数を設定する。
    pub fn set_status_sink(&mut self, sink: Arc<Mutex<Status>>, changed: Box<dyn Fn() + Send>) {
        self.status = Some((sink, changed));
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
        }
    }

    fn publish_status(&mut self) {
        let Some((sink, changed)) = &self.status else {
            return;
        };
        let now = self.status();
        if now != self.last_status {
            *sink.lock().unwrap() = now.clone();
            self.last_status = now;
            changed();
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
                match p.save(&self.pairing_path) {
                    Ok(()) => log::info!(
                        "ペアリング完了。情報を {} に保存しました",
                        self.pairing_path.display()
                    ),
                    Err(e) => log::warn!("ペアリングは完了しましたが保存に失敗しました: {e}"),
                }
                self.pairing = Some(p);
            }
            HostEvent::HidOpen { .. } => {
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
                    console::READY.store(true, Ordering::Relaxed);
                    let n = self
                        .procon
                        .player_lights
                        .and_then(procon::player_number)
                        .map(|n| format!(" (プレイヤー {n})"))
                        .unwrap_or_default();
                    match self.hints {
                        Hints::Commands => log::info!(
                            "コントローラーとして認識されました{n}。コマンドを入力できます (help で一覧、play でキーボード・ゲームパッド操作、quit で終了)"
                        ),
                        _ => log::info!("コントローラーとして認識されました{n}"),
                    }
                    if self.mode == Mode::Pair {
                        let hint = match (self.kind, self.hints) {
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
                self.ready_announced = false;
                console::READY.store(false, Ordering::Relaxed);
                self.reset_procon();
                if self.pairing.is_some() {
                    // 一度ペアリングできていれば、以後はこちらから再接続する
                    self.mode = Mode::Connect;
                    self.host.pairing_mode = false;
                    self.attempts = 0;
                    self.retry_at = Some(now + Duration::from_secs(2));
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

    fn on_console(&mut self, m: ConsoleMsg) -> bool {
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
            ConsoleMsg::Quit => return false,
        }
        true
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

    pub fn run(&mut self, rx: &Receiver<Msg>) -> Result<()> {
        self.begin();
        self.publish_status();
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
                Ok(Msg::Console(m)) => {
                    if !self.on_console(m) {
                        self.hang_up(rx);
                        return Ok(());
                    }
                }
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
                let report = self.procon.input_report();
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
