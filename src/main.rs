//! switch-bt-controller (コマンドライン版)。

use std::path::PathBuf;
use std::sync::mpsc;

use anyhow::{Result, anyhow, bail};

use switch_bt_controller::engine::{self, Engine, Hints, Start};
use switch_bt_controller::mapping::{Mapping, Target};
use switch_bt_controller::msg::Msg;
use switch_bt_controller::procon::Kind;
use switch_bt_controller::{console, files, logger, play, usb};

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

/// Ctrl+C やウィンドウを閉じる操作でも、切断とリセットを済ませてから終了する。
#[cfg(windows)]
fn install_ctrl_handler(tx: mpsc::Sender<Msg>) {
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use switch_bt_controller::msg::ConsoleMsg;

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

/// 割り当てファイルを読む。無ければ既定の割り当てを使う。
/// 戻り値は (割り当て, ファイルの場所, ファイルがあったか)。
fn load_mapping(args: &Args) -> Result<(Mapping, PathBuf, bool)> {
    let path = args
        .map_file
        .clone()
        .unwrap_or_else(|| files::mapping_path(&files::base_dir(), args.kind));
    let (map, existed) = files::load_mapping(&path, args.kind, args.sideways)?;
    if existed && args.sideways {
        println!(
            "割り当てファイル {} があるので、--sideways は使いません",
            path.display()
        );
    }
    Ok((map, path, existed))
}

/// map コマンド: 割り当てを表示し、ファイルが無ければ既定の内容で作る。
fn show_map(args: &Args) -> Result<()> {
    let (map, path, existed) = load_mapping(args)?;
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
    let (mapping, map_path, _) = load_mapping(args)?;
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
    let (map, _, _) = load_mapping(args)?;
    play::monitor(&map);
    Ok(())
}

fn run(args: Args) -> Result<()> {
    let kind = args.kind;
    let base = files::base_dir();
    // 割り当てファイルの書き間違いは、ドングルに触る前に知らせる
    let (mapping, map_path, _) = load_mapping(&args)?;
    let log_path = (!args.no_log).then(|| {
        args.log_file
            .clone()
            .unwrap_or_else(|| files::log_path(&base, kind))
    });
    let level = match args.verbose {
        0 => log::LevelFilter::Info,
        1 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    logger::init(level, log_path.as_deref());
    log::debug!("switch-bt-controller {}", env!("CARGO_PKG_VERSION"));

    let (tx, rx) = mpsc::channel();
    let opts = engine::Options {
        kind,
        device: args.device,
        fw: args.fw,
        fw_config: args.fw_config,
        pairing_file: args
            .pairing_file
            .unwrap_or_else(|| files::pairing_path(&base, kind)),
        start: match args.cmd {
            Cmd::Pair => Start::Pair,
            Cmd::Connect => Start::Connect,
            _ => Start::Auto,
        },
        hints: if args.play {
            Hints::PlayMode
        } else {
            Hints::Commands
        },
    };
    let mut engine = Engine::start(opts, tx.clone(), &rx)?;
    engine::raise_timer_resolution();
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
    if args.play {
        log::info!("Switch に認識されたら操作モードに入ります (中止は Ctrl+C)");
    }
    let result = engine.run(&rx);
    play::restore_console();
    engine.shutdown();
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
