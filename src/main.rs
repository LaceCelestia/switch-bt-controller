//! switch-bt-controller: Windows から Nintendo Switch を Bluetooth の Pro Controller / Joy-Con として操作する。
//!
//! 専用の USB Bluetooth ドングルを WinUSB 経由で直接叩き (Windows の Bluetooth スタックは使わない)、
//! HCI / L2CAP / SDP / HID を自前で話す。

mod console;
mod gamepad;
mod hci;
mod host;
mod logger;
mod mapping;
mod msg;
mod play;
mod procon;
mod realtek;
mod sdp;
mod setup;
mod storage;
#[cfg(test)]
mod tests;
mod usb;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};

use host::{Host, HostEvent};
use mapping::{Mapping, Target};
use msg::{ConsoleMsg, Incoming, Msg};
use procon::{Kind, ProCon};
use storage::Pairing;

const USAGE: &str = "\
switch-bt-controller - Switch を Bluetooth の Pro Controller / Joy-Con として操作する

使い方:
  switch-bt-controller [コマンド] [オプション]

コマンド:
  (省略)    ペアリング済みなら再接続、まだならペアリング待ち受け
  pair      ペアリングし直す (Switch の「持ちかた/順番を変える」画面で待ち受け)
  connect   ペアリング済みの Switch へ再接続する
  list      使えそうな USB Bluetooth ドングルを一覧表示する
  map       キーボードとゲームパッドの割り当てを表示する。割り当てファイルが無ければ既定の内容で作る
  assign [操作...]  割り当てを変える。操作ごとに使いたいキーやパッドのボタンを押して選ぶ
            (省略時は全操作を順に。例: assign a b lstick-up)
  inputs    押したキーやパッドのボタンの名前を表示する (割り当てファイルを手で書くとき用)
  help      この説明を表示する
  ※ map / assign / inputs はドングルが無くても使えます

オプション:
  --controller 種類     pro (既定) / joycon-l / joycon-r
  --play                Switch に認識されたら、すぐ操作モード (キーボードとゲームパッドで
                        そのまま操作) に入る。Esc でコマンド入力に戻る
  --map PATH            割り当てファイル (既定: exe と同じ場所の mapping.txt。
                        Joy-Con は mapping-joycon-l.txt / mapping-joycon-r.txt)
  --sideways            Joy-Con を横持ち (1 本で使う) 向きの既定の割り当てにする
                        (割り当てファイルがまだ無いときだけ意味があります)
  --device VID:PID      使うドングルを指定 (例: 0A12:0001)。1 個だけなら不要
  --fw PATH             Realtek 用ファームウェア (既定: firmware\\rtl8761bu_fw.bin)
  --fw-config PATH      Realtek 用設定ファイル (既定: firmware\\rtl8761bu_config.bin)
  --pairing-file PATH   ペアリング情報の保存先 (既定: exe と同じ場所の pairing.txt。
                        Joy-Con は pairing-joycon-l.txt / pairing-joycon-r.txt)
  --log PATH            詳細ログの出力先 (既定: exe と同じ場所の switch-bt-controller.log。
                        Joy-Con は switch-bt-controller-joycon-l.log など)
  --no-log              詳細ログをファイルに書かない
  -v, --verbose         画面にも詳細を表示 (-vv で HCI パケットまで)

接続後は a / b / home / stick l up などのコマンドを入力するか、play で操作モードに入ります (help で一覧)。";

#[derive(PartialEq, Eq, Clone, Copy)]
enum Cmd {
    Auto,
    Pair,
    Connect,
    List,
    Map,
    Assign,
    Inputs,
    Help,
}

struct Args {
    cmd: Cmd,
    kind: Kind,
    play: bool,
    sideways: bool,
    map_file: Option<PathBuf>,
    /// assign コマンドの対象
    targets: Vec<String>,
    device: Option<(u16, u16)>,
    fw: Option<PathBuf>,
    fw_config: Option<PathBuf>,
    pairing_file: Option<PathBuf>,
    log_file: Option<PathBuf>,
    no_log: bool,
    verbose: u8,
}

fn parse_args() -> Result<Args> {
    let mut a = Args {
        cmd: Cmd::Auto,
        kind: Kind::Pro,
        play: false,
        sideways: false,
        map_file: None,
        targets: Vec::new(),
        device: None,
        fw: None,
        fw_config: None,
        pairing_file: None,
        log_file: None,
        no_log: false,
        verbose: 0,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| anyhow!("{name} には値が必要です"));
        match arg.as_str() {
            "pair" => a.cmd = Cmd::Pair,
            "connect" | "reconnect" => a.cmd = Cmd::Connect,
            "list" => a.cmd = Cmd::List,
            "map" | "mapping" => a.cmd = Cmd::Map,
            "assign" => a.cmd = Cmd::Assign,
            "inputs" => a.cmd = Cmd::Inputs,
            "--play" => a.play = true,
            "--sideways" => a.sideways = true,
            "--map" => a.map_file = Some(value("--map")?.into()),
            "help" | "-h" | "--help" | "/?" => a.cmd = Cmd::Help,
            "--controller" | "-c" => {
                let v = value("--controller")?;
                a.kind = Kind::parse(&v).ok_or_else(|| {
                    anyhow!("--controller は pro / joycon-l / joycon-r のいずれかです: {v}")
                })?;
            }
            "--device" | "-d" => {
                let v = value("--device")?;
                a.device = Some(usb::parse_vid_pid(&v).ok_or_else(|| {
                    anyhow!("--device は VID:PID (16 進) で指定してください: {v}")
                })?);
            }
            "--fw" => a.fw = Some(value("--fw")?.into()),
            "--fw-config" => a.fw_config = Some(value("--fw-config")?.into()),
            "--pairing-file" => a.pairing_file = Some(value("--pairing-file")?.into()),
            "--log" => a.log_file = Some(value("--log")?.into()),
            "--no-log" => a.no_log = true,
            "-v" | "--verbose" => a.verbose += 1,
            "-vv" => a.verbose += 2,
            // assign の後ろに並べた名前は、割り当てる操作
            other if a.cmd == Cmd::Assign && !other.starts_with('-') => {
                a.targets.push(other.to_string())
            }
            other => bail!("不明な引数: {other}\n\n{USAGE}"),
        }
    }
    Ok(a)
}

#[cfg(windows)]
fn raise_timer_resolution() {
    // 既定のタイマー精度 (約 15.6ms) では 15ms 周期のレポートが揃わないので 1ms に上げる
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
    }
    unsafe {
        timeBeginPeriod(1);
    }
}

#[cfg(not(windows))]
fn raise_timer_resolution() {}

/// Ctrl+C やウィンドウを閉じる操作でも、切断とリセットを済ませてから終了する。
#[cfg(windows)]
fn install_ctrl_handler(tx: mpsc::Sender<Msg>) {
    use std::sync::{Mutex, OnceLock};
    static TX: OnceLock<Mutex<mpsc::Sender<Msg>>> = OnceLock::new();
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    unsafe extern "system" fn handler(_ctrl_type: u32) -> i32 {
        if let Some(tx) = TX.get() {
            let _ = tx.lock().unwrap().send(Msg::Console(ConsoleMsg::Quit));
            // メインスレッドが片付ける時間を待つ (戻るとプロセスが終了させられる場合がある)
            std::thread::sleep(Duration::from_millis(1500));
        }
        1
    }
    if TX.set(Mutex::new(tx)).is_ok() {
        unsafe {
            SetConsoleCtrlHandler(Some(handler), 1);
        }
    }
}

#[cfg(not(windows))]
fn install_ctrl_handler(_tx: mpsc::Sender<Msg>) {}

fn list() -> Result<()> {
    let devs = usb::list_devices()?;
    if devs.is_empty() {
        println!("USB Bluetooth ドングルが見つかりません。");
        return Ok(());
    }
    println!("見つかった USB Bluetooth デバイス:");
    for d in &devs {
        println!("  {}", usb::describe(d));
    }
    #[cfg(windows)]
    println!(
        "\ndriver が WinUSB になっているものが使えます。BTHUSB のままのものは Windows が使用中なので、\n専用にするドングルだけ Zadig で WinUSB に置き換えてください。"
    );
    Ok(())
}

/// exe と同じ場所 (設定やログの既定の置き場)。
fn base_dir() -> PathBuf {
    setup::default_search_dirs()
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Joy-Con はファイル名に種類を入れ、Pro Controller や左右を同時に動かしても混ざらないようにする。
fn file_suffix(kind: Kind) -> String {
    match kind {
        Kind::Pro => String::new(),
        _ => format!("-{}", kind.slug()),
    }
}

/// 割り当てファイルを読む。無ければ既定の割り当てを使う。
/// 戻り値は (割り当て, ファイルの場所, ファイルがあったか)。
fn load_mapping(args: &Args, base: &Path) -> Result<(Mapping, PathBuf, bool)> {
    let kind = args.kind;
    let path = args
        .map_file
        .clone()
        .unwrap_or_else(|| base.join(format!("mapping{}.txt", file_suffix(kind))));
    match std::fs::read(&path) {
        Ok(bytes) => {
            let map = mapping::decode_text(&bytes)
                .and_then(|text| Mapping::parse(&text, kind))
                .map_err(|e| anyhow!("割り当てファイル {}: {e}", path.display()))?;
            if args.sideways {
                println!(
                    "割り当てファイル {} があるので、--sideways は使いません",
                    path.display()
                );
            }
            Ok((map, path, true))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok((Mapping::default_for(kind, args.sideways), path, false))
        }
        Err(e) => Err(anyhow!(
            "割り当てファイル {} を読めません: {e}",
            path.display()
        )),
    }
}

/// map コマンド: 割り当てを表示し、ファイルが無ければ既定の内容で作る。
fn show_map(args: &Args) -> Result<()> {
    let (map, path, existed) = load_mapping(args, &base_dir())?;
    if existed {
        println!("割り当てファイル: {}", path.display());
    } else {
        map.save(&path).map_err(|e| anyhow!(e))?;
        println!(
            "既定の割り当てで {} を作りました。メモ帳などで編集するか、assign コマンドで変更できます",
            path.display()
        );
    }
    println!("{}", map.describe());
    Ok(())
}

/// assign コマンド: 押して選ぶ対話式の割り当て。
fn assign(args: &Args) -> Result<()> {
    let (mapping, map_path, _) = load_mapping(args, &base_dir())?;
    let targets = args
        .targets
        .iter()
        .map(|t| Target::parse(t, args.kind))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| anyhow!(e))?;
    let mut ctx = console::Ctx {
        kind: args.kind,
        mapping,
        map_path,
    };
    ctx.assign(&targets);
    Ok(())
}

/// inputs コマンド: 押した入力の名前を表示する。
fn inputs(args: &Args) -> Result<()> {
    let (map, _, _) = load_mapping(args, &base_dir())?;
    play::monitor(&map);
    Ok(())
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    /// 検出可能にして Switch からの接続を待つ
    Pair,
    /// ペアリング済みの Switch へこちらから接続する
    Connect,
}

struct App {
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
    /// 認識されたらすぐ操作モードに入る (--play)
    auto_play: bool,
}

const PAIR_GUIDE: &str = "Switch の HOME メニューで「コントローラー」→「持ちかた/順番を変える」を開いてください。\n接続を待っています…";

impl App {
    fn start(&mut self) {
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
                self.procon = ProCon::new(self.kind, self.host.info.addr.to_be_bytes());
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
                    if self.auto_play {
                        log::info!("コントローラーとして認識されました{n}");
                    } else {
                        log::info!(
                            "コントローラーとして認識されました{n}。コマンドを入力できます (help で一覧、play でキーボード・ゲームパッド操作、quit で終了)"
                        );
                    }
                    if self.mode == Mode::Pair {
                        let hint = match (self.kind, self.auto_play) {
                            (Kind::Pro, false) => {
                                "まず `l r` で L+R を押し、`a` で画面を閉じてください"
                            }
                            (Kind::Pro, true) => {
                                "まず L+R を押し、A で画面を閉じてください (割り当て表のキーやボタンで操作します)"
                            }
                            (Kind::JoyConL, false) => {
                                "`sl sr` で SL+SR を押すと横持ちの 1 本として登録されます (横持ちの A は `down`)"
                            }
                            (Kind::JoyConR, false) => {
                                "`sl sr` で SL+SR を押すと横持ちの 1 本として登録されます (横持ちの A は `x`)"
                            }
                            (_, true) => {
                                "SL+SR を押すと横持ちの 1 本として登録されます (割り当て表のキーやボタンで操作します)"
                            }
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
                if self.pairing.is_some() {
                    // 一度ペアリングできていれば、以後はこちらから再接続する
                    self.mode = Mode::Connect;
                    self.host.pairing_mode = false;
                    self.attempts = 0;
                    self.retry_at = Some(now + Duration::from_secs(2));
                } else {
                    self.start();
                }
            }
        }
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

    fn print_status(&self) {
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
    fn hang_up(&mut self, rx: &mpsc::Receiver<Msg>) {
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

    fn run(&mut self, rx: &mpsc::Receiver<Msg>) -> Result<()> {
        self.start();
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

fn run(args: Args) -> Result<()> {
    let kind = args.kind;
    let dirs = setup::default_search_dirs();
    let base = base_dir();
    let suffix = file_suffix(kind);
    // 割り当てファイルの書き間違いは、ドングルに触る前に知らせる
    let (mapping, map_path, _) = load_mapping(&args, &base)?;
    let log_path = (!args.no_log).then(|| {
        args.log_file
            .clone()
            .unwrap_or_else(|| base.join(format!("switch-bt-controller{suffix}.log")))
    });
    let level = match args.verbose {
        0 => log::LevelFilter::Info,
        1 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    logger::init(level, log_path.as_deref());
    log::debug!("switch-bt-controller {}", env!("CARGO_PKG_VERSION"));

    let (tx, rx) = mpsc::channel();
    let transport = usb::UsbTransport::open(args.device, tx.clone())?;
    let opts = setup::Options {
        name: kind.device_name(),
        fw: args.fw,
        fw_config: args.fw_config,
        search_dirs: dirs,
    };
    let info = setup::init(&transport, &rx, &opts)?;
    log::info!(
        "ドングルを {} として初期化しました (アドレス {})",
        kind.device_name(),
        info.addr
    );

    let pairing_path = args
        .pairing_file
        .unwrap_or_else(|| base.join(format!("pairing{suffix}.txt")));
    let mut pairing = Pairing::load(&pairing_path);
    if let Some(p) = pairing.as_ref().filter(|p| p.adapter != info.addr) {
        log::warn!(
            "保存済みのペアリング情報は別のドングル ({}) のものなので使いません",
            p.adapter
        );
        pairing = None;
    }
    let mode = match (args.cmd, &pairing) {
        (Cmd::Pair, _) | (Cmd::Auto, None) => Mode::Pair,
        (Cmd::Connect, None) => bail!("ペアリング情報がありません。先に `pair` を実行してください"),
        _ => Mode::Connect,
    };

    let mut host = Host::new(Box::new(transport), info.clone());
    host.product_id = kind.product_id();
    if let Some(p) = &pairing {
        host.set_link_key(p.switch, p.link_key);
    }
    raise_timer_resolution();
    install_ctrl_handler(tx.clone());
    let ctx = console::Ctx {
        kind,
        mapping,
        map_path,
    };
    let initial = if args.play {
        vec![console::Action::WaitReady, console::Action::Play]
    } else {
        Vec::new()
    };
    console::spawn(tx, ctx, initial);

    let mut app = App {
        host,
        kind,
        procon: ProCon::new(kind, info.addr.to_be_bytes()),
        mode,
        pairing: if mode == Mode::Pair { None } else { pairing },
        pairing_path,
        next_report: Instant::now(),
        retry_at: None,
        attempts: 0,
        ready_announced: false,
        auto_play: args.play,
    };
    if args.play {
        log::info!("Switch に認識されたら操作モードに入ります (中止は Ctrl+C)");
    }
    let result = app.run(&rx);
    play::restore_console();
    app.host.shutdown();
    log::logger().flush();
    result
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let result = match args.cmd {
        Cmd::Help => {
            println!("{USAGE}");
            Ok(())
        }
        Cmd::List => list(),
        Cmd::Map => show_map(&args),
        Cmd::Assign => assign(&args),
        Cmd::Inputs => inputs(&args),
        _ => run(args),
    };
    if let Err(e) = result {
        if log::max_level() == log::LevelFilter::Off {
            eprintln!("[エラー] {e:#}");
        } else {
            log::error!("{e:#}");
        }
        log::logger().flush();
        std::process::exit(1);
    }
}
