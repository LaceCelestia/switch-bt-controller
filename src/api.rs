//! AI や外部ツールからの操作の受け口。
//! ローカル API (`http`) と MCP サーバー (`mcp`) が、同じ `call` を通して `Service` を動かす。
//!
//! 操作の名前と引数:
//!   status      今の状態と、次にやること
//!   connect     接続を始める         { "mode": "auto" | "pair", "wait_ms": 認識されるまで待つ長さ }
//!   wake        スリープ中の Switch 2 を起こしてからつなぐ
//!                                    { "unlock": true にするとロック画面を閉じる A も押す, "wait_ms": connect と同じ }
//!   disconnect  切断する
//!   press       ボタンを押して離す   { "buttons": "a" | ["l", "r"], "duration_ms": 100 }
//!   hold        押しっぱなしにする   { "buttons": ... }
//!   release     離す                 { "buttons": 省略すると全部 }
//!   stick       スティックを倒す     { "stick": "l" | "r", "x": -100..100, "y": -100..100,
//!                                      "direction": "up" など, "duration_ms": 省略すると倒したまま }
//!   run         スクリプトを実行する { "script": "a; wait 500; b", "wait": true }
//!   stop        実行中のスクリプトを止めて、全部離す
//!   help        使い方の説明

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::console::{self, TAP_MS, parse_script, total_wait_ms};
use crate::engine::{Phase, Start};
use crate::procon::{Buttons, Kind};
use crate::service::{Service, Snapshot};
use crate::wake::Outcome;

/// 応答に入れるプログラムの名前 (同じポートで別のプログラムが動いていないかの確認に使う)。
pub const APP: &str = "switch-bt-controller";
/// ローカル API の既定のポート。
pub const DEFAULT_PORT: u16 = 39715;

/// 操作の一覧 (名前, 説明)。
pub const METHODS: &[(&str, &str)] = &[
    ("status", "今の状態と、次にやることを返す"),
    ("connect", "Switch への接続を始める"),
    ("wake", "スリープ中の Switch 2 を起こして、接続する"),
    ("disconnect", "切断する"),
    ("press", "ボタンを押して離す"),
    ("hold", "ボタンを押しっぱなしにする"),
    ("release", "ボタンを離す"),
    ("stick", "スティックを倒す"),
    ("run", "スクリプトを実行する"),
    ("stop", "実行中のスクリプトを止めて、全部離す"),
    ("help", "使い方の説明を返す"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct ApiError {
    /// bad_request (引数やスクリプトの間違い) / unknown_method / failed (今は実行できない、途中で止まった)
    pub code: &'static str,
    pub message: String,
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError {
        code: "bad_request",
        message: message.into(),
    }
}

fn failed(message: impl Into<String>) -> ApiError {
    ApiError {
        code: "failed",
        message: message.into(),
    }
}

pub type ApiResult = Result<Value, ApiError>;

/// 操作を 1 つ実行する。終わるまで戻らない (押している時間やスクリプトの長さだけ掛かる)。
pub fn call(service: &Arc<Service>, method: &str, params: &Value) -> ApiResult {
    let empty = Map::new();
    let params = match params {
        Value::Null => &empty,
        Value::Object(map) => map,
        _ => return Err(bad("引数は JSON のオブジェクトで指定してください")),
    };
    match method {
        "status" => Ok(status(service)),
        "connect" => connect(service, params),
        "wake" => wake(service, params),
        "disconnect" => disconnect(service),
        "press" => press(service, params),
        "hold" => hold(service, params),
        "release" => release(service, params),
        "stick" => stick(service, params),
        "run" => run(service, params),
        "stop" => {
            service.note("stop");
            service.stop_scripts();
            Ok(json!({
                "message": "実行中のスクリプトを止め、API から押していた入力をすべて離しました"
            }))
        }
        "help" => Ok(json!({ "text": help(service.kind()) })),
        other => Err(ApiError {
            code: "unknown_method",
            message: format!(
                "不明な操作: {other} (使える操作: {})",
                METHODS
                    .iter()
                    .map(|(name, _)| *name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }),
    }
}

fn text<'a>(params: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, ApiError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(bad(format!("{key} は文字列で指定してください"))),
    }
}

fn number(params: &Map<String, Value>, key: &str) -> Result<Option<f64>, ApiError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            // 数値を文字列で渡してくる呼び出し元もあるので、それも受け付ける
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| bad(format!("{key} は数値で指定してください"))),
    }
}

/// 0 以上の整数 (ミリ秒など)。
fn millis(params: &Map<String, Value>, key: &str, max: u64) -> Result<Option<u64>, ApiError> {
    match number(params, key)? {
        None => Ok(None),
        Some(n) if n >= 0.0 && n <= max as f64 => Ok(Some(n.round() as u64)),
        Some(_) => Err(bad(format!(
            "{key} は 0 から {max} の範囲で指定してください"
        ))),
    }
}

fn flag(params: &Map<String, Value>, key: &str) -> Result<Option<bool>, ApiError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad(format!("{key} は true か false で指定してください"))),
    }
}

/// ボタンの名前の並び。"a b"、"l+r"、["l", "r"] のどれでもよい。
fn buttons(params: &Map<String, Value>, kind: Kind) -> Result<Vec<String>, ApiError> {
    let mut names: Vec<String> = Vec::new();
    let mut push = |token: &str| {
        let token = token.trim();
        // "+" と "-" はそれ自体がボタンの名前。"l+r" のような書き方は同時押し
        if token == "+" || token == "-" {
            names.push(token.to_string());
        } else {
            names.extend(
                token
                    .split('+')
                    .filter(|t| !t.is_empty())
                    .map(|t| t.to_ascii_lowercase()),
            );
        }
    };
    match params.get("buttons").or_else(|| params.get("button")) {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => s
            .split(|c: char| c.is_whitespace() || c == ',')
            .for_each(&mut push),
        Some(Value::Array(list)) => {
            for item in list {
                let Value::String(s) = item else {
                    return Err(bad("buttons にはボタンの名前を文字列で並べてください"));
                };
                s.split(|c: char| c.is_whitespace() || c == ',')
                    .for_each(&mut push);
            }
        }
        Some(_) => {
            return Err(bad(
                "buttons は \"a\" や [\"l\", \"r\"] のように指定してください",
            ));
        }
    }
    for name in &names {
        Buttons::lookup(name, kind).map_err(|e| {
            bad(format!(
                "{e} (使えるボタン: {})",
                Buttons::names(kind).join(" ")
            ))
        })?;
    }
    Ok(names)
}

fn shown(names: &[String]) -> String {
    names
        .iter()
        .map(|n| n.to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join("+")
}

/// スクリプトを解釈して実行する。
fn run_script(service: &Arc<Service>, script: &str, note: &str) -> Result<(), ApiError> {
    let actions = parse_script(script, service.kind()).map_err(bad)?;
    service.note(note);
    service.run(&actions).map_err(failed)
}

fn press(service: &Arc<Service>, params: &Map<String, Value>) -> ApiResult {
    let names = buttons(params, service.kind())?;
    if names.is_empty() {
        return Err(bad("buttons に押すボタンを指定してください (例: \"a\")"));
    }
    let duration = millis(params, "duration_ms", 60_000)?
        .unwrap_or(TAP_MS)
        .max(1);
    let script = format!("{} {duration}ms", names.join(" "));
    run_script(service, &script, &format!("press {}", shown(&names)))?;
    Ok(json!({
        "message": format!("{} を {duration} ミリ秒押しました", shown(&names))
    }))
}

fn hold(service: &Arc<Service>, params: &Map<String, Value>) -> ApiResult {
    let names = buttons(params, service.kind())?;
    if names.is_empty() {
        return Err(bad("buttons に押すボタンを指定してください (例: \"zl\")"));
    }
    let script = format!("hold {}", names.join(" "));
    run_script(service, &script, &format!("hold {}", shown(&names)))?;
    Ok(json!({
        "message": format!("{} を押しっぱなしにしました (release で離します)", shown(&names))
    }))
}

fn release(service: &Arc<Service>, params: &Map<String, Value>) -> ApiResult {
    let names = buttons(params, service.kind())?;
    if names.is_empty() {
        run_script(service, "release", "release")?;
        return Ok(json!({
            "message": "API から押していたボタンをすべて離し、スティックを中心に戻しました"
        }));
    }
    let script = format!("release {}", names.join(" "));
    run_script(service, &script, &format!("release {}", shown(&names)))?;
    Ok(json!({ "message": format!("{} を離しました", shown(&names)) }))
}

fn stick(service: &Arc<Service>, params: &Map<String, Value>) -> ApiResult {
    let kind = service.kind();
    let side = match text(params, "stick")?
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None => match kind {
            Kind::Pro => return Err(bad("stick に \"l\" か \"r\" を指定してください")),
            Kind::JoyConL => "l",
            Kind::JoyConR => "r",
        },
        Some("l" | "left") => "l",
        Some("r" | "right") => "r",
        Some(_) => return Err(bad("stick は \"l\" か \"r\" です")),
    };
    let position = match text(params, "direction")?
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some(d @ ("up" | "down" | "left" | "right" | "center")) => d.to_string(),
        Some("centre" | "neutral") => "center".to_string(),
        Some(_) => {
            return Err(bad(
                "direction は up / down / left / right / center のどれかです",
            ));
        }
        None => {
            let x = number(params, "x")?.unwrap_or(0.0);
            let y = number(params, "y")?.unwrap_or(0.0);
            format!("{x} {y}")
        }
    };
    let duration = millis(params, "duration_ms", 600_000)?;
    let mut script = format!("stick {side} {position}");
    if let Some(ms) = duration {
        script.push_str(&format!(" {ms}ms"));
    }
    run_script(service, &script, &script)?;
    let name = if side == "r" { "R" } else { "L" };
    Ok(json!({
        "message": match duration {
            Some(ms) => format!("{name} スティックを {position} に {ms} ミリ秒倒して、中心に戻しました"),
            None => format!("{name} スティックを {position} に倒しました (release か center で戻します)"),
        }
    }))
}

fn run(service: &Arc<Service>, params: &Map<String, Value>) -> ApiResult {
    let script = text(params, "script")?.ok_or_else(|| {
        bad("script に実行するスクリプトを指定してください (例: \"a; wait 500; b\")")
    })?;
    let wait = flag(params, "wait")?.unwrap_or(true);
    let actions = parse_script(script, service.kind()).map_err(bad)?;
    let total = total_wait_ms(&actions);
    let first = script.lines().next().unwrap_or("").trim();
    let mut note = format!("run: {}", first.chars().take(36).collect::<String>());
    if first.chars().count() > 36 || script.lines().count() > 1 {
        note.push('…');
    }
    service.note(&note);
    if wait {
        service.run(&actions).map_err(failed)?;
        return Ok(json!({
            "message": "スクリプトを最後まで実行しました",
            "actions": actions.len(),
            "duration_ms": total,
        }));
    }
    let background = service.clone();
    thread::Builder::new()
        .name("script".into())
        .spawn(move || {
            if let Err(e) = background.run(&actions) {
                log::warn!("スクリプトが途中で止まりました: {e}");
            }
        })
        .map_err(|e| failed(format!("スクリプトを始められません: {e}")))?;
    Ok(json!({
        "message": "スクリプトを始めました (stop で止められます。終わったかどうかは status の script_running で分かります)",
        "started": true,
        "duration_ms": total,
    }))
}

/// 接続が終わる (未接続に戻る) まで待つ。
fn wait_idle(service: &Service, limit: Duration) -> Snapshot {
    let deadline = Instant::now() + limit;
    loop {
        let snapshot = service.snapshot();
        if snapshot.status.is_none() || Instant::now() >= deadline {
            return snapshot;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn connect(service: &Arc<Service>, params: &Map<String, Value>) -> ApiResult {
    let start = match text(params, "mode")?.unwrap_or("auto") {
        "auto" => Start::Auto,
        "pair" => Start::Pair,
        _ => {
            return Err(bad(
                "mode は auto (ペアリング済みなら再接続、まだならペアリング) か pair (ペアリングし直す) です",
            ));
        }
    };
    let wait = wait_ms(params)?;
    service.note(if start == Start::Pair {
        "connect (pair)"
    } else {
        "connect"
    });
    if settled(service).status.is_none() {
        service.connect(start).map_err(failed)?;
    } else if start == Start::Pair {
        return Err(failed(
            "すでに接続しているか、接続の途中です。ペアリングし直すときは、先に disconnect を呼んでください",
        ));
    }
    wait_connected(service, wait)
}

/// スリープ中の Switch 2 を起こして、つなぐ。もうつながっていれば何もしない。
fn wake(service: &Arc<Service>, params: &Map<String, Value>) -> ApiResult {
    let unlock = flag(params, "unlock")?.unwrap_or(false);
    let wait = wait_ms(params)?;
    service.note("wake");
    settled(service);
    service.wake(unlock).map_err(failed)?;
    wait_connected(service, wait)
}

/// 認識されるまで待つ長さ。
fn wait_ms(params: &Map<String, Value>) -> Result<Duration, ApiError> {
    let wait = millis(params, "wait_ms", 300_000)?.unwrap_or(0);
    Ok(Duration::from_millis(wait))
}

/// 切断の途中なら、止まるのを待つ。
fn settled(service: &Service) -> Snapshot {
    let snapshot = service.snapshot();
    if snapshot.stopping {
        return wait_idle(service, Duration::from_secs(5));
    }
    snapshot
}

/// 接続を始めたあと、認識されるまで `wait` を上限に待って、状態を返す。
fn wait_connected(service: &Service, wait: Duration) -> ApiResult {
    // ドングルを開けないといった失敗はすぐ分かるので、少しだけ様子を見てから返す
    let deadline = Instant::now() + wait.max(Duration::from_millis(400));
    loop {
        let snapshot = service.snapshot();
        if snapshot.status.is_none() {
            return Err(failed(match snapshot.error {
                Some(e) => format!("接続できませんでした: {e}"),
                None => "接続が終わりました".to_string(),
            }));
        }
        if snapshot.is_ready() || Instant::now() >= deadline {
            return Ok(status(service));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn disconnect(service: &Arc<Service>) -> ApiResult {
    service.note("disconnect");
    if service.disconnect() {
        wait_idle(service, Duration::from_secs(5));
    }
    Ok(status(service))
}

/// 次にやることの案内 (AI や外部ツール向け)。
pub fn next_step(snapshot: &Snapshot) -> String {
    const CHANGE_GRIP: &str =
        "Switch の HOME メニューから「コントローラー」→「持ちかた/順番を変える」の画面";
    if snapshot.stopping {
        return "切断が終わるのを待ってください".to_string();
    }
    let Some(status) = &snapshot.status else {
        if let Some(problem) = snapshot.device_problem() {
            return format!("{problem} (人の手が必要です)");
        }
        return if snapshot.can_wake() {
            "connect を呼ぶと、前回ペアリングした Switch へつなぎます。Switch 2 がスリープしているときは、代わりに wake を呼ぶと、起こしてからつなぎます"
                .to_string()
        } else if snapshot.paired {
            "connect を呼ぶと、前回ペアリングした Switch へつなぎます。Switch の電源を入れておいてください"
                .to_string()
        } else {
            format!(
                "初めての接続です。人に頼んで、{CHANGE_GRIP}を開いてもらってから connect を呼んでください"
            )
        };
    };
    match status.phase {
        Phase::Starting => "ドングルを準備しています。数秒待って status を確かめてください".to_string(),
        Phase::Pairing => format!(
            "Switch からの接続を待っています。人に頼んで、{CHANGE_GRIP}を開いてもらってください。開くと自動でつながります"
        ),
        Phase::Waking => {
            "Switch 2 を起こしています。数秒待って status を確かめてください".to_string()
        }
        Phase::Searching => {
            "起こすときに信号をまねるコントローラーを探しています。人に頼んで、Switch 2 をスリープにしてから、プロコン2 をドングルの近くに置いて HOME ボタンを押してもらってください"
                .to_string()
        }
        Phase::Connecting | Phase::Handshake if status.refused => {
            "つながった直後に、Switch 側から切られることが続いています。ほかのコントローラー (プロコン2 など) がつながっていると断られることがあるので、人に頼んで、そのシンクロボタンを 1 回短く押して切ってもらってください。切れると自動でつながります。それでも駄目なら disconnect してから connect を mode=pair で呼び、ペアリングし直します"
                .to_string()
        }
        Phase::Connecting => format!(
            "Switch へ接続しています。{}つながらないときは、Switch の電源が入っていて近くにあるかを人に確かめてもらってください。それでも駄目なら disconnect してから connect を mode=pair で呼び、ペアリングし直します",
            if snapshot.can_wake() && status.wake.is_none() {
                "Switch 2 がスリープしているなら、wake を呼ぶと起こせます。"
            } else {
                ""
            }
        ),
        Phase::Handshake => "Switch とやり取りしています。少し待って status を確かめてください".to_string(),
        Phase::Ready { .. } if status.registering => match snapshot.kind {
            Kind::Pro => {
                "Switch は「持ちかた/順番を変える」の画面にいます。press で l と r を同時に押し、そのあと a を押して画面を閉じてください"
                    .to_string()
            }
            Kind::JoyConL => {
                "Switch は「持ちかた/順番を変える」の画面にいます。press で sl と sr を同時に押すと横持ちの 1 本として登録されます (横持ちでの A は down)"
                    .to_string()
            }
            Kind::JoyConR => {
                "Switch は「持ちかた/順番を変える」の画面にいます。press で sl と sr を同時に押すと横持ちの 1 本として登録されます (横持ちでの A は x)"
                    .to_string()
            }
        },
        Phase::Ready { .. } => "操作できます (press / hold / release / stick / run)".to_string(),
    }
}

/// 今の状態。
pub fn status(service: &Service) -> Value {
    let snapshot = service.snapshot();
    let kind = snapshot.kind;
    let (state, remote) = {
        let shared = service.shared();
        let sh = shared.lock().unwrap();
        (sh.state, sh.remote)
    };
    let percent =
        |(x, y): (f32, f32)| json!([(x * 100.0).round() as i32, (y * 100.0).round() as i32]);
    let id = |(vid, pid): (u16, u16)| format!("{vid:04X}:{pid:04X}");
    let player = match snapshot.phase() {
        Some(Phase::Ready { player }) => *player,
        _ => None,
    };
    json!({
        "app": APP,
        "version": env!("CARGO_PKG_VERSION"),
        "state": snapshot.state_name(),
        "connected": snapshot.is_ready(),
        "message": snapshot.label(),
        "next_step": next_step(&snapshot),
        "controller": kind.slug(),
        "controller_name": kind.device_name(),
        "player": player,
        "registering": snapshot.registering(),
        // つながった直後に、Switch 側から切られることが続いている
        "refused": snapshot.status.as_ref().is_some_and(|s| s.refused),
        "paired": snapshot.paired,
        // スリープ中の Switch 2 を起こす機能 (コントローラーのアドレスは出さない)
        "wake": {
            "available": snapshot.can_wake(),
            "controller": snapshot.wake_controller.map(|c| c.product_name()),
            // 今の接続の前に起こしたときの、Switch 2 の反応
            "result": snapshot.status.as_ref().and_then(|s| s.wake).map(|o| match o {
                Outcome::Answered => "answered",
                Outcome::NoAnswer => "no_answer",
            }),
        },
        "error": snapshot.error,
        "dongle": {
            "selected": snapshot.device.map(id),
            "problem": snapshot.device_problem(),
            "devices": snapshot.devices.iter().map(|d| json!({
                "id": id(d.id),
                "name": d.name,
                "usable": d.usable,
            })).collect::<Vec<_>>(),
        },
        // Switch へ送っている入力 (手元のキーボードやゲームパッドと、API からの入力を合わせたもの)
        "input": {
            "buttons": state.buttons.pressed_names(),
            "left_stick": percent(state.left),
            "right_stick": percent(state.right),
        },
        // そのうち API から押しているもの
        "held_by_api": {
            "buttons": remote.buttons.pressed_names(),
            "left_stick": percent(remote.left),
            "right_stick": percent(remote.right),
        },
        "script_running": service.script_running(),
        "buttons": Buttons::names(kind),
    })
}

/// 使い方の説明 (AI や外部ツール向け)。
pub fn help(kind: Kind) -> String {
    format!(
        "\
switch-bt-controller: この PC を Nintendo Switch の {name} として動かすツールです。

使い方の流れ:
  1. status で今の状態を確かめる。next_step に、次にやることが書いてある。
  2. state が idle なら connect を呼ぶ。初めての接続では、人が Switch の
     「コントローラー」→「持ちかた/順番を変える」の画面を開いておく必要がある。
     Switch 2 がスリープしているときは、connect の代わりに wake を呼ぶと、起こしてからつなぐ
     (status の wake.available が true のとき。false なら、人がプロコン2 を登録する必要がある)。
  3. state が ready になったら操作できる。registering が true の間は登録の画面にいるので、
     next_step のとおりにボタンを押して画面を閉じる。
  4. press / hold / release / stick で 1 つずつ操作するか、run でスクリプトをまとめて実行する。
     タイミングが大事な操作は、run で 1 回にまとめると正確に実行される。
  5. 途中で止めたいときは stop。終わったら disconnect (つないだままでもよい)。

操作:
  status
  connect     mode: \"auto\" (既定) か \"pair\" (ペアリングし直す)、wait_ms: 認識されるまで待つ長さ
  wake        unlock: true にすると、起きたあと A を 1 回押してロック画面を閉じる、wait_ms: 認識されるまで待つ長さ
  disconnect
  press       buttons: \"a\" や [\"l\", \"r\"] (同時押し)、duration_ms: 押している長さ (既定 100)
  hold        buttons
  release     buttons (省略すると全部離し、スティックも中心に戻す)
  stick       stick: \"l\" か \"r\"、x と y: -100..100 (右と上が正) か direction: up / down / left / right / center、
              duration_ms: 倒している長さ (省略すると倒したまま)
  run         script: スクリプト、wait: false にすると終わるのを待たずに返る
  stop

手元のキーボードやゲームパッドの入力と、ここからの入力は重ねて送られます
(ボタンはどちらかが押していれば押され、スティックは大きく倒している方が使われます)。

{script}",
        name = kind.device_name(),
        script = console::script_help(kind),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Status;
    use crate::service::testing::{Rig, dongle};

    fn ok(rig: &Rig, method: &str, params: Value) -> Value {
        call(&rig.service, method, &params).unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }

    fn err(rig: &Rig, method: &str, params: Value) -> ApiError {
        call(&rig.service, method, &params).expect_err(method)
    }

    #[test]
    fn a_whole_session_through_the_api() {
        let rig = Rig::new("api", vec![dongle()]);
        let s = ok(&rig, "status", Value::Null);
        assert_eq!(s["app"], APP);
        assert_eq!(s["state"], "idle");
        assert_eq!(s["connected"], false);
        assert_eq!(s["message"], "未接続");
        assert!(
            s["next_step"]
                .as_str()
                .unwrap()
                .contains("持ちかた/順番を変える")
        );
        assert_eq!(s["controller"], "pro");
        assert_eq!(s["dongle"]["devices"][0]["id"], "2357:0604");
        assert!(s["buttons"].as_array().unwrap().contains(&json!("zl")));

        // つながる前に押そうとすると、何をすればよいかを返す
        let e = err(&rig, "press", json!({ "buttons": "a" }));
        assert_eq!(e.code, "failed");
        assert!(e.message.contains("connect"), "{}", e.message);

        let s = ok(&rig, "connect", json!({ "wait_ms": 10000 }));
        assert_eq!(s["state"], "ready");
        assert_eq!(s["connected"], true);
        assert_eq!(s["player"], 1);
        assert_eq!(s["registering"], true);
        assert!(s["next_step"].as_str().unwrap().contains("l と r"));
        // もう一度呼んでも困らない
        assert_eq!(ok(&rig, "connect", json!({}))["state"], "ready");
        assert_eq!(
            err(&rig, "connect", json!({ "mode": "pair" })).code,
            "failed"
        );

        rig.received.lock().unwrap().clear();
        let r = ok(
            &rig,
            "press",
            json!({ "buttons": ["l", "r"], "duration_ms": 20 }),
        );
        assert_eq!(r["message"], "L+R を 20 ミリ秒押しました");
        ok(&rig, "press", json!({ "buttons": "A" }));
        ok(
            &rig,
            "press",
            json!({ "buttons": "+", "duration_ms": "15" }),
        );
        ok(&rig, "press", json!({ "button": "x+y, b" }));
        assert_eq!(rig.buttons(), ["r+l", "", "a", "", "plus", "", "y+x+b", ""]);

        ok(&rig, "hold", json!({ "buttons": "zl zr" }));
        ok(&rig, "stick", json!({ "stick": "l", "x": 50, "y": -100 }));
        // Switch へ送る入力には、入力スレッドが次に回ったときに反映される
        let deadline = Instant::now() + Duration::from_secs(10);
        while ok(&rig, "status", json!({}))["input"]["buttons"] != json!(["zr", "zl"]) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let s = ok(&rig, "status", json!({}));
        assert_eq!(s["held_by_api"]["buttons"], json!(["zr", "zl"]));
        assert_eq!(s["held_by_api"]["left_stick"], json!([50, -100]));
        ok(&rig, "release", json!({ "buttons": "zl" }));
        assert_eq!(
            ok(&rig, "status", json!({}))["held_by_api"]["buttons"],
            json!(["zr"])
        );
        ok(
            &rig,
            "stick",
            json!({ "stick": "r", "direction": "up", "duration_ms": 20 }),
        );
        ok(&rig, "release", json!({}));
        let s = ok(&rig, "status", json!({}));
        assert_eq!(s["held_by_api"]["buttons"], json!([]));
        assert_eq!(s["held_by_api"]["left_stick"], json!([0, 0]));

        let r = ok(&rig, "run", json!({ "script": "a 10ms\nwait 5; b 10ms" }));
        assert_eq!(r["actions"], 9);
        assert_eq!(r["duration_ms"], 10 + 100 + 5 + 10 + 100);
        let r = ok(
            &rig,
            "run",
            json!({ "script": "hold x; wait 60000", "wait": false }),
        );
        assert_eq!(r["started"], true);
        let deadline = Instant::now() + Duration::from_secs(10);
        while ok(&rig, "status", json!({}))["held_by_api"]["buttons"] != json!(["x"]) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(ok(&rig, "status", json!({}))["script_running"], true);
        ok(&rig, "stop", json!({}));
        let deadline = Instant::now() + Duration::from_secs(10);
        while ok(&rig, "status", json!({}))["script_running"] == true {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            ok(&rig, "status", json!({}))["held_by_api"]["buttons"],
            json!([])
        );

        assert_eq!(ok(&rig, "disconnect", json!({}))["state"], "idle");
        assert_eq!(rig.service.activity().last.unwrap().1, "disconnect");
        assert!(rig.service.activity().count >= 10);
    }

    #[test]
    fn mistakes_are_explained() {
        let rig = Rig::new("api-bad", vec![dongle()]);
        ok(&rig, "connect", json!({ "wait_ms": 10000 }));
        let e = err(&rig, "press", json!({ "buttons": "q" }));
        assert_eq!(e.code, "bad_request");
        assert!(
            e.message.contains("不明なボタン") && e.message.contains("zl"),
            "{}",
            e.message
        );
        assert_eq!(err(&rig, "press", json!({})).code, "bad_request");
        assert_eq!(
            err(&rig, "press", json!({ "buttons": 5 })).code,
            "bad_request"
        );
        assert_eq!(
            err(&rig, "press", json!({ "buttons": "a", "duration_ms": -1 })).code,
            "bad_request"
        );
        assert_eq!(err(&rig, "press", json!("a")).code, "bad_request");
        assert_eq!(err(&rig, "stick", json!({ "x": 10 })).code, "bad_request");
        assert_eq!(
            err(&rig, "stick", json!({ "stick": "l", "x": 300 })).code,
            "bad_request"
        );
        assert_eq!(
            err(&rig, "stick", json!({ "stick": "l", "direction": "north" })).code,
            "bad_request"
        );
        let e = err(&rig, "run", json!({ "script": "a\nplay" }));
        assert_eq!(e.code, "bad_request");
        assert!(e.message.starts_with("2 行目"), "{}", e.message);
        assert_eq!(err(&rig, "run", json!({})).code, "bad_request");
        let e = err(&rig, "jump", json!({}));
        assert_eq!(e.code, "unknown_method");
        assert!(e.message.contains("press"));
        // 間違った呼び出しでは何も押さない
        assert!(
            rig.buttons().iter().all(String::is_empty),
            "{:?}",
            rig.buttons()
        );
        assert!(help(Kind::Pro).contains("waitready"));
        assert!(
            ok(&rig, "help", json!({}))["text"]
                .as_str()
                .unwrap()
                .contains("press")
        );
    }

    #[test]
    fn a_sleeping_console_is_woken_before_connecting() {
        let rig = Rig::new("api-wake", vec![dongle()]);
        rig.pair();
        let s = ok(&rig, "status", json!({}));
        assert_eq!(s["wake"]["available"], false);
        assert_eq!(s["wake"]["controller"], Value::Null);
        assert!(!s["next_step"].as_str().unwrap().contains("wake"));
        let e = err(&rig, "wake", json!({}));
        assert_eq!(e.code, "failed");
        assert!(e.message.contains("wake-setup"), "{}", e.message);
        assert_eq!(
            err(&rig, "wake", json!({ "unlock": 1 })).code,
            "bad_request"
        );

        let controller = crate::session::fake_controller();
        rig.service.set_wake_controller(Some(controller)).unwrap();
        let s = ok(&rig, "status", json!({}));
        assert_eq!(s["wake"]["available"], true);
        assert_eq!(s["wake"]["controller"], "プロコン2");
        assert!(s["next_step"].as_str().unwrap().contains("wake"));

        let s = ok(&rig, "wake", json!({ "unlock": true, "wait_ms": 10000 }));
        assert_eq!(s["state"], "ready");
        assert_eq!(s["wake"]["result"], "answered");
        assert_eq!(rig.service.activity().last.unwrap().1, "wake");
        // もう一度呼んでも困らない
        assert_eq!(ok(&rig, "wake", json!({}))["state"], "ready");
        // アドレスは応答に出さない (AI のやり取りの記録などに残らないように)
        let text = s.to_string();
        for address in ["11:22:33", "98:B6:E9", "00:1A:7D"] {
            assert!(!text.contains(address), "{text}");
        }
        assert!(help(Kind::Pro).contains("wake"));
    }

    #[test]
    fn being_turned_away_is_explained() {
        let rig = Rig::new("api-refused", vec![dongle()]);
        rig.pair();
        assert_eq!(ok(&rig, "status", json!({}))["refused"], false);
        let mut snapshot = rig.service.snapshot();
        for phase in [Phase::Connecting, Phase::Handshake] {
            snapshot.status = Some(Status {
                phase,
                refused: true,
                ..Status::default()
            });
            let text = next_step(&snapshot);
            assert!(text.contains("ほかのコントローラー"), "{text}");
        }
    }

    #[test]
    fn connect_reports_why_it_cannot_start() {
        let rig = Rig::new("api-nodongle", Vec::new());
        let e = err(&rig, "connect", json!({}));
        assert_eq!(e.code, "failed");
        assert!(e.message.contains("見つかりません"), "{}", e.message);
        let s = ok(&rig, "status", json!({}));
        assert!(
            s["dongle"]["problem"]
                .as_str()
                .unwrap()
                .contains("見つかりません")
        );
        assert!(s["next_step"].as_str().unwrap().contains("人の手"));
        assert_eq!(ok(&rig, "disconnect", json!({}))["state"], "idle");
    }

    #[test]
    fn joycon_stick_needs_no_side() {
        let rig = Rig::new("api-joycon", vec![dongle()]);
        assert!(rig.service.set_kind(Kind::JoyConR));
        ok(&rig, "connect", json!({ "wait_ms": 10000 }));
        ok(&rig, "stick", json!({ "direction": "left" }));
        assert_eq!(
            rig.service.shared().lock().unwrap().remote.right,
            (-1.0, 0.0)
        );
        assert_eq!(
            err(&rig, "stick", json!({ "stick": "l", "direction": "up" })).code,
            "bad_request"
        );
        assert_eq!(
            err(&rig, "press", json!({ "buttons": "l" })).code,
            "bad_request"
        );
        let s = ok(&rig, "status", json!({}));
        assert!(s["next_step"].as_str().unwrap().contains("sl と sr"));
    }
}
