//! switch-bt-controller (コマンドライン版)。

use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};

use switch_bt_controller::engine::{self, Engine, Hints, Start};
use switch_bt_controller::mapping::{Mapping, Target};
use switch_bt_controller::msg::Msg;
use switch_bt_controller::procon::Kind;
use switch_bt_controller::service::{self, Service};
use switch_bt_controller::storage::WakeController;
use switch_bt_controller::{api, console, files, http, logger, mcp, mixer, play, session, usb};

const USAGE: &str = "\
switch-bt-controller - Switch を Bluetooth の Pro Controller / Joy-Con として操作する

使い方:
  switch-bt-controller [コマンド] [オプション]

コマンド:
  (省略)    ペアリング済みなら再接続、まだならペアリング待ち受け
  pair      ペアリングし直す (Switch の「持ちかた/順番を変える」画面で待ち受け)
  connect   ペアリング済みの Switch へ再接続する
  wake      スリープ中の Switch 2 を起こしてから、つなぐ (先に wake-setup が必要。
            --unlock を付けると、起きたあと A を 1 回押してロック画面を閉じる)
  wake-setup [アドレス]  起こすときに信号をまねるコントローラー (Switch 2 に登録してある
            プロコン2) を登録する。アドレスを省略すると、信号を受信して探す (Switch 2 を
            スリープにしてから、プロコン2 の HOME を押す)。wake-setup clear で登録を消す
  list      使えそうな USB Bluetooth ドングルを一覧表示する
  map       キーボードとゲームパッドの割り当てを表示する。割り当てファイルが無ければ既定の内容で作る
  assign [操作...]  割り当てを変える。操作ごとに使いたいキーやパッドのボタンを押して選ぶ
            (省略時は全操作を順に。例: assign a b lstick-up)
  inputs    押したキーやパッドのボタンの名前を表示する (割り当てファイルを手で書くとき用)
  help      この説明を表示する
  ※ map / assign / inputs はドングルが無くても使えます

AI や外部ツールから操作するためのコマンド (詳しくは docs/ai.md):
  serve     画面無しで起動し、ローカル API (http://127.0.0.1:39715/) からの操作を受け付ける
            (serve pair でペアリングし直すところから、serve wake で起こすところから始める)
  mcp       MCP サーバーとして動く。AI アプリ (Claude Desktop や Claude Code など) の設定に登録して使う
  send スクリプト    起動中の画面付き版 (「AI・外部ツールからの操作」がオン) か serve に、
            スクリプトを送って実行する (例: send \"l r; wait 500; a\")。省略すると標準入力から読む
  call 操作 [引数]   起動中の画面付き版か serve のローカル API を呼び、応答の JSON を表示する
            (例: call status、call connect wait_ms=30000、call press buttons=a duration_ms=500)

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
  --wake-file PATH      wake-setup で登録したコントローラーの保存先
                        (既定: exe と同じ場所の wake-controller.txt)
  --log PATH            詳細ログの出力先 (既定: exe と同じ場所の switch-bt-controller.log。
                        Joy-Con は switch-bt-controller-joycon-l.log など)
  --no-log              詳細ログをファイルに書かない
  --port N              ローカル API のポート (既定: 39715)
  --no-connect          serve: 起動時には接続を始めない (API の connect で始める)
  -v, --verbose         画面にも詳細を表示 (-vv で HCI パケットまで)

接続後は a / b / home / stick l up などのコマンドを入力するか、play で操作モードに入ります (help で一覧)。";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Cmd {
    Auto,
    Pair,
    Connect,
    Wake,
    WakeSetup,
    List,
    Map,
    Assign,
    Inputs,
    Help,
    Serve,
    Mcp,
    Send,
    Call,
}

struct Args {
    cmd: Cmd,
    kind: Kind,
    play: bool,
    sideways: bool,
    map_file: Option<PathBuf>,
    /// assign コマンドの対象
    targets: Vec<String>,
    /// send / call コマンドに続けて書いた言葉、wake-setup に続けて書いたアドレスなど
    words: Vec<String>,
    port: u16,
    no_connect: bool,
    /// serve: ペアリングし直すところから始める
    pair: bool,
    /// serve: スリープ中の Switch 2 を起こすところから始める
    wake: bool,
    /// 起こしてつないだあと、A を 1 回押してロック画面を閉じる
    unlock: bool,
    /// ドングルも Switch も使わず、接続の進み方だけをまねる (動作確認用)
    fake_engine: bool,
    device: Option<(u16, u16)>,
    fw: Option<PathBuf>,
    fw_config: Option<PathBuf>,
    pairing_file: Option<PathBuf>,
    wake_file: Option<PathBuf>,
    log_file: Option<PathBuf>,
    no_log: bool,
    verbose: u8,
}

fn parse_args() -> Result<Args> {
    parse(std::env::args().skip(1))
}

fn parse(mut it: impl Iterator<Item = String>) -> Result<Args> {
    let mut a = Args {
        cmd: Cmd::Auto,
        kind: Kind::Pro,
        play: false,
        sideways: false,
        map_file: None,
        targets: Vec::new(),
        words: Vec::new(),
        port: api::DEFAULT_PORT,
        no_connect: false,
        pair: false,
        wake: false,
        unlock: false,
        fake_engine: false,
        device: None,
        fw: None,
        fw_config: None,
        pairing_file: None,
        wake_file: None,
        log_file: None,
        no_log: false,
        verbose: 0,
    };
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| anyhow!("{name} には値が必要です"));
        match arg.as_str() {
            // send / call の後ろに並べた言葉は、スクリプトや操作の名前 (connect などもそのまま渡す)
            other if matches!(a.cmd, Cmd::Send | Cmd::Call) && !other.starts_with("--") => {
                a.words.push(other.to_string())
            }
            "serve" => {
                // 「pair serve」や「wake serve」の順でも同じ
                a.pair |= a.cmd == Cmd::Pair;
                a.wake |= a.cmd == Cmd::Wake;
                a.cmd = Cmd::Serve;
            }
            "pair" if a.cmd == Cmd::Serve => a.pair = true,
            "wake" if a.cmd == Cmd::Serve => a.wake = true,
            "mcp" => a.cmd = Cmd::Mcp,
            "send" => a.cmd = Cmd::Send,
            "call" => a.cmd = Cmd::Call,
            "--port" => {
                let v = value("--port")?;
                a.port = v
                    .parse()
                    .map_err(|_| anyhow!("--port は 1 から 65535 の数値で指定してください: {v}"))?;
            }
            "--no-connect" => a.no_connect = true,
            "--fake-engine" => a.fake_engine = true,
            "pair" => a.cmd = Cmd::Pair,
            "connect" | "reconnect" => a.cmd = Cmd::Connect,
            "wake" => a.cmd = Cmd::Wake,
            "wake-setup" => a.cmd = Cmd::WakeSetup,
            "--unlock" => a.unlock = true,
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
            "--wake-file" => a.wake_file = Some(value("--wake-file")?.into()),
            "--log" => a.log_file = Some(value("--log")?.into()),
            "--no-log" => a.no_log = true,
            "-v" | "--verbose" => a.verbose += 1,
            "-vv" => a.verbose += 2,
            // assign の後ろに並べた名前は、割り当てる操作
            other if a.cmd == Cmd::Assign && !other.starts_with('-') => {
                a.targets.push(other.to_string())
            }
            // wake-setup の後ろは、コントローラーのアドレスか clear
            other if a.cmd == Cmd::WakeSetup && !other.starts_with('-') && a.words.is_empty() => {
                a.words.push(other.to_string())
            }
            other => bail!("不明な引数: {other}\n\n{USAGE}"),
        }
    }
    Ok(a)
}

/// 終了を頼まれてから、片付けを待つ長さの上限。先に終わればそこで終了する。
/// 起こしている途中なら、ドングルを元のアドレスに戻すのに 1 秒ほど掛かる。
/// Windows は、ウィンドウを閉じてから約 5 秒でプロセスを止める。
#[cfg(windows)]
const CLEANUP_TIME: Duration = Duration::from_millis(4800);

/// Ctrl+C やウィンドウを閉じる操作でも、切断とリセットを済ませてから終了する。
#[cfg(windows)]
fn install_ctrl_handler(tx: mpsc::Sender<Msg>) {
    use std::sync::{Mutex, OnceLock};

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
            std::thread::sleep(CLEANUP_TIME);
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

/// Ctrl+C やウィンドウを閉じる操作で立つ旗を用意する (serve 用)。
#[cfg(windows)]
fn quit_flag() -> Arc<AtomicBool> {
    use std::sync::OnceLock;

    static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    unsafe extern "system" fn handler(_ctrl_type: u32) -> i32 {
        if let Some(flag) = FLAG.get() {
            flag.store(true, Ordering::SeqCst);
            // メインスレッドが片付ける時間を待つ (戻るとプロセスが終了させられる場合がある)
            std::thread::sleep(CLEANUP_TIME);
        }
        1
    }
    let flag = FLAG.get_or_init(Arc::default).clone();
    unsafe {
        SetConsoleCtrlHandler(Some(handler), 1);
    }
    flag
}

#[cfg(not(windows))]
fn quit_flag() -> Arc<AtomicBool> {
    Arc::default()
}

/// serve と mcp で使う、画面無しの `Service` を作る。
fn headless_service(args: &Args) -> Arc<Service> {
    let mut config = service::Config::new(files::base_dir(), args.kind);
    config.device = args.device;
    config.fw = args.fw.clone();
    config.fw_config = args.fw_config.clone();
    config.pairing_file = args.pairing_file.clone();
    config.wake_file = args.wake_file.clone();
    config.local_input = false;
    if args.fake_engine {
        Service::new(
            config,
            Box::new(|opts, notifier| {
                session::fake(opts, notifier, Duration::from_millis(300), Arc::default())
            }),
            Box::new(|| Ok(service::fake_devices())),
        )
    } else {
        Service::new(
            config,
            Box::new(session::real),
            Box::new(service::real_devices),
        )
    }
}

fn init_log(args: &Args, default_name: PathBuf) {
    let log_path = (!args.no_log).then(|| args.log_file.clone().unwrap_or(default_name));
    let level = match args.verbose {
        0 => log::LevelFilter::Info,
        1 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    logger::init(level, log_path.as_deref());
    log::debug!("switch-bt-controller {}", env!("CARGO_PKG_VERSION"));
}

/// serve コマンド: 画面無しで、ローカル API からの操作を受け付ける。
fn serve(args: Args) -> Result<()> {
    init_log(&args, files::log_path(&files::base_dir(), args.kind));
    let service = headless_service(&args);
    engine::raise_timer_resolution();
    let quit = quit_flag();
    let input = mixer::spawn(service.shared(), None);
    let server = http::Server::start(service.clone(), args.port).map_err(|e| {
        anyhow!(
            "ローカル API をポート {} で始められません: {e} (画面付き版や別の serve が動いていませんか。--port で変えられます)",
            args.port
        )
    })?;
    log::info!(
        "使い方は http://127.0.0.1:{}/help で読めます。終了は Ctrl+C",
        server.port()
    );
    if !args.no_connect {
        let started = if args.wake {
            service.wake(args.unlock)
        } else {
            service.connect(if args.pair { Start::Pair } else { Start::Auto })
        };
        if let Err(e) = started {
            log::warn!("{e}");
            log::info!("準備ができたら、API の connect で接続を始められます");
        }
    }
    while !quit.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(server);
    service.shutdown();
    let _ = input.join();
    log::logger().flush();
    Ok(())
}

/// mcp コマンド: 標準入出力で MCP のやり取りをする。標準出力には MCP のメッセージだけを書く。
fn run_mcp(args: Args) -> Result<()> {
    let base = files::base_dir();
    init_log(&args, base.join("switch-bt-controller-mcp.log"));
    let service = headless_service(&args);
    engine::raise_timer_resolution();
    let input = mixer::spawn(service.shared(), None);
    log::info!(
        "MCP サーバーを始めました。画面付き版が「AI・外部ツールからの操作」をオンにして起動していれば、そちらを通して操作します"
    );
    let backend = Arc::new(mcp::Auto {
        service: service.clone(),
        port: args.port,
    });
    let server = mcp::Server::new(backend, Box::new(std::io::stdout()));
    server.run(std::io::stdin().lock());
    // 入力が閉じられた (AI アプリが終了した)
    service.shutdown();
    let _ = input.join();
    log::logger().flush();
    Ok(())
}

const NOT_RUNNING: &str = "画面付き版を起動して「AI・外部ツールからの操作」をオンにするか、別のウィンドウで switch-bt-controller serve を起動してください";

/// call コマンドの引数 (JSON か、名前=値 の並び) を JSON のオブジェクトにする。
fn call_params(words: &[String]) -> Result<Value> {
    if let [one] = words
        && one.trim_start().starts_with('{')
    {
        return serde_json::from_str(one)
            .map_err(|e| anyhow!("引数を JSON として解釈できません: {e}"));
    }
    let mut map = Map::new();
    for word in words {
        let (name, value) = word
            .split_once('=')
            .ok_or_else(|| anyhow!("引数は 名前=値 の形で指定してください: {word}"))?;
        // 数値や true / false はそのまま、それ以外は文字列として渡す
        let value = match serde_json::from_str::<Value>(value) {
            Ok(v) if !v.is_string() => v,
            _ => Value::String(value.to_string()),
        };
        map.insert(name.to_string(), value);
    }
    Ok(Value::Object(map))
}

/// call コマンド: 起動中の画面付き版か serve のローカル API を呼ぶ。
fn call(args: &Args) -> Result<()> {
    let Some((method, rest)) = args.words.split_first() else {
        bail!(
            "使い方: call 操作 [名前=値 ...]\n操作: {}",
            api::METHODS
                .iter()
                .map(|(name, what)| format!("{name} ({what})"))
                .collect::<Vec<_>>()
                .join("、")
        );
    };
    let params = call_params(rest)?;
    let pretty = |v: &Value| serde_json::to_string_pretty(v).unwrap_or_default();
    match http::call(args.port, method, &params, None) {
        Ok(value) => {
            println!("{}", pretty(&value));
            Ok(())
        }
        Err(http::CallError::Api(e)) => {
            println!(
                "{}",
                pretty(&json!({ "ok": false, "error": { "code": e.code, "message": e.message } }))
            );
            std::process::exit(1);
        }
        Err(http::CallError::Unreachable(e)) => bail!("{e}\n{NOT_RUNNING}"),
        Err(e) => bail!("{e}"),
    }
}

/// send コマンド: 起動中の画面付き版か serve にスクリプトを送って、終わるまで待つ。
fn send(args: &Args) -> Result<()> {
    let script = if args.words.is_empty() {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| anyhow!("標準入力からスクリプトを読めません: {e}"))?;
        text.trim_start_matches('\u{feff}').to_string()
    } else {
        args.words.join(" ")
    };
    if script.trim().is_empty() {
        bail!("使い方: send スクリプト (例: send \"l r; wait 500; a\")");
    }
    match http::call(args.port, "run", &json!({ "script": script }), None) {
        Ok(value) => {
            println!(
                "{} ({} ミリ秒)",
                value["message"].as_str().unwrap_or("実行しました"),
                value["duration_ms"].as_u64().unwrap_or(0)
            );
            Ok(())
        }
        Err(http::CallError::Unreachable(e)) => bail!("{e}\n{NOT_RUNNING}"),
        Err(e) => bail!("{e}"),
    }
}

/// 接続に使う設定。
fn engine_options(args: &Args, start: Start) -> engine::Options {
    let base = files::base_dir();
    let or = |path: &Option<PathBuf>, default: PathBuf| path.clone().unwrap_or(default);
    engine::Options {
        kind: args.kind,
        device: args.device,
        fw: args.fw.clone(),
        fw_config: args.fw_config.clone(),
        pairing_file: or(&args.pairing_file, files::pairing_path(&base, args.kind)),
        wake_file: or(&args.wake_file, files::wake_path(&base)),
        start,
        hints: if args.play {
            Hints::PlayMode
        } else {
            Hints::Commands
        },
    }
}

/// wake-setup コマンド: 起こすときに信号をまねるコントローラーを登録する。
fn wake_setup(args: &Args) -> Result<()> {
    let opts = engine_options(args, Start::FindController);
    match args.words.first().map(String::as_str) {
        None => {
            init_log(args, files::log_path(&files::base_dir(), args.kind));
            let (tx, rx) = mpsc::channel();
            install_ctrl_handler(tx.clone());
            engine::find_controller(&opts, tx, &rx, None)?;
            log::logger().flush();
        }
        Some("clear") => {
            match std::fs::remove_file(&opts.wake_file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    bail!("{} を消せません: {e}", opts.wake_file.display())
                }
                _ => {}
            }
            println!("登録を消しました");
        }
        Some(address) => {
            let controller = WakeController::from_address(address).ok_or_else(|| {
                anyhow!("アドレスは 11:22:33:44:55:66 の形で指定してください: {address}")
            })?;
            controller.save(&opts.wake_file)?;
            println!("{} を登録しました", controller.label());
        }
    }
    Ok(())
}

fn run(args: Args) -> Result<()> {
    let kind = args.kind;
    // 割り当てファイルの書き間違いは、ドングルに触る前に知らせる
    let (mapping, map_path, _) = load_mapping(&args)?;
    init_log(&args, files::log_path(&files::base_dir(), kind));

    let (tx, rx) = mpsc::channel();
    let start = match args.cmd {
        Cmd::Pair => Start::Pair,
        Cmd::Connect => Start::Connect,
        Cmd::Wake => Start::Wake {
            unlock: args.unlock,
        },
        _ => Start::Auto,
    };
    // 起こしている途中で終了を頼まれても、ドングルを元に戻してから終わる
    install_ctrl_handler(tx.clone());
    let engine = Engine::start(engine_options(&args, start), tx.clone(), &rx, None)?;
    engine::raise_timer_resolution();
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
        Cmd::Serve => serve(args),
        Cmd::Mcp => run_mcp(args),
        Cmd::Send => send(&args),
        Cmd::Call => call(&args),
        Cmd::WakeSetup => wake_setup(&args),
        Cmd::Auto | Cmd::Pair | Cmd::Connect | Cmd::Wake => run(args),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Args {
        parse(line.split_whitespace().map(str::to_string)).unwrap_or_else(|e| panic!("{line}: {e}"))
    }

    #[test]
    fn serve_can_start_from_pairing() {
        let a = args("serve");
        assert_eq!((a.cmd, a.pair, a.no_connect), (Cmd::Serve, false, false));
        assert_eq!(a.port, api::DEFAULT_PORT);
        // どちらの順で書いても、画面無しでペアリングし直すところから始める
        for line in ["serve pair", "pair serve"] {
            let a = args(line);
            assert_eq!((a.cmd, a.pair), (Cmd::Serve, true), "{line}");
        }
        let a = args("serve --no-connect --port 40000 --controller joycon-l");
        assert_eq!((a.cmd, a.no_connect, a.port), (Cmd::Serve, true, 40000));
        assert_eq!(a.kind, Kind::JoyConL);
        // serve を付けなければ、これまでどおりのペアリング
        let a = args("pair");
        assert_eq!((a.cmd, a.pair), (Cmd::Pair, false));
    }

    #[test]
    fn waking_commands() {
        let a = args("wake --unlock");
        assert_eq!((a.cmd, a.unlock), (Cmd::Wake, true));
        for line in ["serve wake", "wake serve"] {
            let a = args(line);
            assert_eq!((a.cmd, a.wake, a.pair), (Cmd::Serve, true, false), "{line}");
        }
        assert!(!args("serve").wake);
        let a = args("wake-setup --wake-file w.txt");
        assert_eq!((a.cmd, a.words.len()), (Cmd::WakeSetup, 0));
        assert_eq!(a.wake_file, Some("w.txt".into()));
        assert_eq!(
            args("wake-setup 11:22:33:44:55:66").words,
            ["11:22:33:44:55:66"]
        );
        // 余分な言葉は、書き間違いとして知らせる
        let extra = "wake-setup clear now"
            .split_whitespace()
            .map(str::to_string);
        assert!(parse(extra).is_err());
        // API の操作の名前としての wake は、そのまま渡す
        let a = args("call wake unlock=true");
        assert_eq!((a.cmd, a.words.len()), (Cmd::Call, 2));
    }

    #[test]
    fn words_after_send_and_call_are_passed_through() {
        // connect や pair といった言葉も、コマンドではなく中身として渡す
        let a = args("call connect mode=pair wait_ms=30000 --port 40001");
        assert_eq!(a.cmd, Cmd::Call);
        assert_eq!(a.words, ["connect", "mode=pair", "wait_ms=30000"]);
        assert_eq!(a.port, 40001);
        let a = args("send l r; wait 500; a");
        assert_eq!(a.cmd, Cmd::Send);
        assert_eq!(a.words.join(" "), "l r; wait 500; a");
        assert!(parse(["--port".to_string()].into_iter()).is_err());
        assert!(parse(["--nonsense".to_string()].into_iter()).is_err());
    }
}
