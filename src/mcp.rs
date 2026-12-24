//! MCP サーバー (stdio)。Claude Desktop や Claude Code などの AI が、ツールとして Switch を操作できるようにする。
//!
//! 1 行に 1 つの JSON-RPC メッセージを標準入力から読み、標準出力へ返す。標準出力にはそれ以外を書かない。
//! 新しい方式 (2026-07-28: 要求ごとの `_meta` にプロトコルの版を書く。`initialize` は無い) と、
//! 従来の方式 (2025-11-25 以前: 最初に `initialize` でやり取りを始める) の両方に応える。

use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Map, Value, json};

use crate::api::{self, ApiError};
use crate::http::{self, CallError};
use crate::service::Service;

/// 要求ごとに版を書く方式で対応している版
pub const MODERN_VERSION: &str = "2026-07-28";
/// `initialize` で始める方式で対応している版 (新しい順)
pub const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const UNSUPPORTED_VERSION: i64 = -32022;

/// 機能の一覧や道具の一覧を、相手が覚えておいてよい長さ (ミリ秒)。動いている間は内容が変わらない
const CACHE_TTL_MS: u64 = 300_000;

const INSTRUCTIONS: &str = "\
この PC を Nintendo Switch のコントローラー (Pro Controller か Joy-Con) として動かし、ボタンやスティックを操作します。
流れ: まず status で状態を確かめる。state が idle なら connect でつなぐ。state が ready になったら \
press / hold / release / stick / run_script で操作できる。status の next_step に、次にやることが書いてある。
初めての接続では、人が Switch の「コントローラー」→「持ちかた/順番を変える」の画面を開く必要がある。\
つながった直後に registering が true なら、その画面にいるので、next_step のとおりにボタンを押して閉じる。
Switch 2 がスリープしているときは、connect の代わりに wake を使うと、起こしてからつなぐ (status の wake.available が true のとき)。
タイミングが大事な操作や続けて行う操作は、run_script で 1 回にまとめると正確に実行される。\
Switch の画面は見えないので、結果は人に確かめてもらうこと。";

/// ツールの呼び出しを実際に実行する先。
pub trait Backend: Send + Sync {
    /// `api::call` と同じ名前と引数で操作を実行する。
    fn call(&self, method: &str, params: &Value) -> Result<Value, ApiError>;
}

/// このプロセスの中の `Service` を直接動かす。
pub struct Local(pub Arc<Service>);

impl Backend for Local {
    fn call(&self, method: &str, params: &Value) -> Result<Value, ApiError> {
        api::call(&self.0, method, params)
    }
}

/// 起動中の画面付き版 (または `serve`) がローカル API を開いていれば、そちらに頼む。
/// 無ければ、このプロセスの中でドングルを開いて動かす。
pub struct Auto {
    pub service: Arc<Service>,
    pub port: u16,
}

impl Backend for Auto {
    fn call(&self, method: &str, params: &Value) -> Result<Value, ApiError> {
        // 自分でつないでいる間は、自分で動かす
        if self.service.snapshot().status.is_none() {
            match http::call(self.port, method, params, None) {
                Ok(value) => return Ok(value),
                Err(CallError::Api(e)) => return Err(e),
                Err(CallError::Unreachable(_)) => {}
                Err(CallError::Protocol(e)) => log::warn!("{e}。このプロセスで動かします"),
            }
        }
        api::call(&self.service, method, params).map_err(|mut e| {
            // 画面付き版がドングルを使っていると、ここからは開けない
            if matches!(method, "connect" | "wake") && e.code == "failed" {
                e.message.push_str(GUI_HINT);
            }
            e
        })
    }
}

/// このプロセスで接続できなかったときに添える案内。
const GUI_HINT: &str = " (画面付き版を起動している場合は、その「AI・外部ツールからの操作を受け付ける」をオンにしてください。画面付き版を通して操作できるようになります)";

fn buttons_schema(what: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "description": format!(
            "{what}。複数並べると同時押し。Pro Controller の名前: a b x y l r zl zr plus minus home capture up down left right lstick rstick (up などは十字ボタン、lstick / rstick はスティックの押し込み)。Joy-Con には sl と sr もある。使える名前は status の buttons で分かる"
        ),
    })
}

/// ツールの一覧。
pub fn tools() -> Value {
    let none = json!({ "type": "object", "properties": {}, "additionalProperties": false });
    json!([
        {
            "name": "status",
            "title": "状態を確かめる",
            "description": "Switch との接続の状態、次にやること (next_step)、今 Switch へ送っている入力、使えるボタンの名前を返す。最初に呼ぶ。",
            "inputSchema": none,
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "connect",
            "title": "Switch につなぐ",
            "description": "Switch への接続を始め、認識されるまで待ってから状態を返す。ペアリング済みなら再接続し、まだならペアリングを待ち受ける (人が Switch の「持ちかた/順番を変える」の画面を開く必要がある)。時間内に認識されなくても接続の試みは続くので、status で確かめ直す。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["auto", "pair"],
                        "description": "auto (既定): ペアリング済みなら再接続、まだならペアリング。pair: ペアリングし直す (Switch 側の登録が消えたときや、別の Switch につなぐとき)",
                    },
                    "wait_seconds": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 120,
                        "description": "認識されるまで待つ長さ (秒)。既定は 20",
                    },
                },
                "additionalProperties": false,
            },
        },
        {
            "name": "wake",
            "title": "スリープから起こしてつなぐ",
            "description": "スリープ中の Switch 2 を起こしてからつなぎ、認識されるまで待ってから状態を返す。もうつながっていれば何もしない。使えるのは、ペアリング済みで、起こすときに信号をまねるコントローラー (プロコン2) を人が登録してあるとき (status の wake.available が true)。初代の Switch は起こせない。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "unlock": {
                        "type": "boolean",
                        "description": "true にすると、起きてつながったあと A を 1 回押してロック画面を閉じ、スリープ前の画面に戻す。既定は false",
                    },
                    "wait_seconds": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 120,
                        "description": "認識されるまで待つ長さ (秒)。既定は 40",
                    },
                },
                "additionalProperties": false,
            },
        },
        {
            "name": "disconnect",
            "title": "切断する",
            "description": "Switch との接続を切る。ペアリングの情報は残るので、次は connect ですぐつながる。",
            "inputSchema": none,
        },
        {
            "name": "press",
            "title": "ボタンを押す",
            "description": "ボタンを押して離す。離したあと 0.1 秒待ってから戻る。例: {\"buttons\": [\"a\"]}、L と R の同時押しは {\"buttons\": [\"l\", \"r\"]}。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "buttons": buttons_schema("押すボタンの名前"),
                    "duration_ms": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 60000,
                        "description": "押している長さ (ミリ秒)。既定は 100",
                    },
                },
                "required": ["buttons"],
                "additionalProperties": false,
            },
        },
        {
            "name": "hold",
            "title": "ボタンを押しっぱなしにする",
            "description": "ボタンを押したままにする。release か stop を呼ぶまで続く。",
            "inputSchema": {
                "type": "object",
                "properties": { "buttons": buttons_schema("押しっぱなしにするボタンの名前") },
                "required": ["buttons"],
                "additionalProperties": false,
            },
        },
        {
            "name": "release",
            "title": "ボタンを離す",
            "description": "hold で押しているボタンを離す。buttons を省略すると、全部のボタンを離してスティックも中心に戻す。",
            "inputSchema": {
                "type": "object",
                "properties": { "buttons": buttons_schema("離すボタンの名前 (省略すると全部)") },
                "additionalProperties": false,
            },
        },
        {
            "name": "stick",
            "title": "スティックを倒す",
            "description": "スティックを倒す。direction か x と y で向きを決める。duration_ms を付けると、その時間だけ倒して中心に戻す。付けなければ倒したままになる (direction を center にするか release で戻す)。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "stick": {
                        "type": "string",
                        "enum": ["l", "r"],
                        "description": "l: 左スティック、r: 右スティック。Joy-Con では省略できる",
                    },
                    "direction": {
                        "type": "string",
                        "enum": ["up", "down", "left", "right", "center"],
                        "description": "いっぱいに倒す向き。斜めや弱く倒すときは x と y を使う",
                    },
                    "x": {
                        "type": "number",
                        "minimum": -100,
                        "maximum": 100,
                        "description": "左右の倒し具合。右が正 (-100..100)",
                    },
                    "y": {
                        "type": "number",
                        "minimum": -100,
                        "maximum": 100,
                        "description": "上下の倒し具合。上が正 (-100..100)",
                    },
                    "duration_ms": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 600000,
                        "description": "倒している長さ (ミリ秒)。省略すると倒したまま",
                    },
                },
                "additionalProperties": false,
            },
        },
        {
            "name": "run_script",
            "title": "スクリプトを実行する",
            "description": "ボタンやスティックの操作をまとめて、書いたとおりのタイミングで実行し、終わるまで待つ。; か改行で区切る。書き方: ボタンの名前を並べると 0.1 秒押して離し 0.1 秒待つ (同時押し。末尾に 500ms のように付けるとその間押す)。hold <ボタン...>、release [ボタン...]、stick <l|r> <up|down|left|right|center> [時間ms]、stick <l|r> <X> <Y> [時間ms] (X と Y は -100..100)、wait <ミリ秒>、waitready (認識されるまで待つ)、repeat <回数> <コマンド> (行の残りを繰り返す)。例: \"l r; wait 500; a\"、\"repeat 5 a; wait 300\"、\"stick l up 1000ms; b\"。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "script": { "type": "string", "description": "実行するスクリプト" },
                },
                "required": ["script"],
                "additionalProperties": false,
            },
        },
        {
            "name": "stop",
            "title": "止めて全部離す",
            "description": "実行中のスクリプトを止め、押しっぱなしのボタンとスティックをすべて元に戻す。",
            "inputSchema": none,
        },
    ])
}

fn server_info() -> Value {
    json!({
        "name": api::APP,
        "title": "Switch BT Controller",
        "version": env!("CARGO_PKG_VERSION"),
    })
}

/// 新しい方式 (2026-07-28) の結果に、決まりで必要な項目を足す。
///
/// どの結果にも resultType (これで完結した結果であること) が要る。機能の一覧と道具の一覧には、
/// 相手が覚えておいてよい長さ (ttlMs) と範囲 (cacheScope) も要り、無いと公式のクライアントは
/// 結果を受け付けない。
fn modern_result(mut result: Value, cacheable: bool) -> Value {
    result["resultType"] = json!("complete");
    result["_meta"][META_SERVER_INFO] = server_info();
    if cacheable {
        result["ttlMs"] = json!(CACHE_TTL_MS);
        // 利用者ごとに変わる内容ではない
        result["cacheScope"] = json!("public");
    }
    result
}

/// 状態のうち、AI に見せる部分。
fn status_text(status: &Value) -> String {
    let mut shown = Map::new();
    for key in [
        "state",
        "connected",
        "message",
        "next_step",
        "controller_name",
        "player",
        "registering",
        "refused",
        "paired",
        "wake",
        "error",
        "input",
        "held_by_api",
        "script_running",
        "buttons",
    ] {
        if let Some(value) = status.get(key).filter(|v| !v.is_null()) {
            shown.insert(key.to_string(), value.clone());
        }
    }
    if let Some(problem) = status["dongle"]["problem"].as_str() {
        shown.insert("dongle_problem".to_string(), json!(problem));
    }
    // 1 項目を 1 行に収める (読みやすく、短い)
    let lines: Vec<String> = shown
        .iter()
        .map(|(name, value)| format!("  {}: {value}", Value::String(name.clone())))
        .collect();
    format!("{{\n{}\n}}", lines.join(",\n"))
}

/// wait_seconds の値 (省略すると default 秒) を、ミリ秒にして返す。
fn wait_ms(args: &Value, default: f64) -> Result<f64, ApiError> {
    let seconds = match args.get("wait_seconds") {
        None | Some(Value::Null) => default,
        Some(v) => v
            .as_f64()
            .filter(|s| (0.0..=120.0).contains(s))
            .ok_or_else(|| ApiError {
                code: "bad_request",
                message: "wait_seconds は 0 から 120 の数値で指定してください".to_string(),
            })?,
    };
    Ok((seconds * 1000.0).round())
}

/// ツールを実行して、返す文章を作る。Err(None) は「そのツールは無い」。
fn run_tool(backend: &dyn Backend, name: &str, args: &Value) -> Result<String, Option<ApiError>> {
    let empty = json!({});
    let args = if args.is_null() { &empty } else { args };
    let message = |result: &Value| {
        result["message"]
            .as_str()
            .unwrap_or("実行しました")
            .to_string()
    };
    let text = match name {
        "status" => status_text(&backend.call("status", &empty)?),
        "connect" => {
            let mut params = json!({ "wait_ms": wait_ms(args, 20.0)? });
            if let Some(mode) = args.get("mode").filter(|m| !m.is_null()) {
                params["mode"] = mode.clone();
            }
            status_text(&backend.call("connect", &params)?)
        }
        "wake" => {
            let params = json!({
                "wait_ms": wait_ms(args, 40.0)?,
                "unlock": args.get("unlock"),
            });
            status_text(&backend.call("wake", &params)?)
        }
        "disconnect" => status_text(&backend.call("disconnect", &empty)?),
        "press" | "hold" | "release" | "stick" | "stop" => message(&backend.call(name, args)?),
        "run_script" => {
            let result = backend.call("run", &json!({ "script": args.get("script") }))?;
            format!(
                "{} ({} ミリ秒)",
                message(&result),
                result["duration_ms"].as_u64().unwrap_or(0)
            )
        }
        _ => return Err(None),
    };
    Ok(text)
}

type Output = Arc<Mutex<Box<dyn Write + Send>>>;

/// MCP のやり取りを 1 行ずつ処理する。
pub struct Server {
    backend: Arc<dyn Backend>,
    output: Output,
    /// 実行中のツール呼び出しの ID。取り消された要求はここから外し、応答を出さない
    running: Arc<Mutex<HashSet<String>>>,
}

fn key(id: &Value) -> String {
    id.to_string()
}

fn send(output: &Output, message: &Value) {
    let mut out = output.lock().unwrap_or_else(|e| e.into_inner());
    // serde_json は改行を必ずエスケープするので、1 メッセージは 1 行に収まる
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

impl Server {
    pub fn new(backend: Arc<dyn Backend>, output: Box<dyn Write + Send>) -> Server {
        Server {
            backend,
            output: Arc::new(Mutex::new(output)),
            running: Arc::default(),
        }
    }

    fn reply(&self, id: &Value, result: Value) {
        send(
            &self.output,
            &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        );
    }

    fn error(&self, id: &Value, code: i64, message: &str, data: Option<Value>) {
        let mut error = json!({ "code": code, "message": message });
        if let Some(data) = data {
            error["data"] = data;
        }
        send(
            &self.output,
            &json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        );
    }

    /// 入力が閉じられるまで読み続ける。
    pub fn run(&self, input: impl BufRead) {
        for line in input.lines() {
            match line {
                Ok(line) => self.handle_line(&line),
                Err(_) => break,
            }
        }
    }

    /// 受け取った 1 行を処理する。ツールの呼び出しは別スレッドで実行するので、すぐ戻る。
    pub fn handle_line(&self, line: &str) {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            return;
        }
        let message: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                self.error(
                    &Value::Null,
                    PARSE_ERROR,
                    &format!("JSON として解釈できません: {e}"),
                    None,
                );
                return;
            }
        };
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // こちらからは要求を送らないので、応答が来ることは無い。まとめ送りには対応しない
            if message.is_array() {
                self.error(
                    &Value::Null,
                    INVALID_REQUEST,
                    "メッセージは 1 行に 1 つずつ送ってください",
                    None,
                );
            }
            return;
        };
        let null = Value::Null;
        let params = message.get("params").unwrap_or(&null);
        let Some(id) = message.get("id").filter(|id| !id.is_null()) else {
            self.notification(method, params);
            return;
        };

        // 要求ごとの _meta に版が書いてあれば新しい方式、無ければ initialize で始める従来の方式
        // (server/discover は新しい方式にしか無い)
        let version = params.get("_meta").and_then(|m| m.get(META_VERSION));
        let modern = version.is_some() || method == "server/discover";
        if let Some(version) = version
            && version.as_str() != Some(MODERN_VERSION)
        {
            self.error(
                id,
                UNSUPPORTED_VERSION,
                "Unsupported protocol version",
                // requested は文字列で返す決まりなので、文字列でない値が来たときは JSON の表記にする
                Some(json!({
                    "supported": [MODERN_VERSION],
                    "requested": version.as_str().map_or_else(|| version.to_string(), str::to_string),
                })),
            );
            return;
        }
        let finish = move |result: Value, cacheable: bool| {
            if modern {
                modern_result(result, cacheable)
            } else {
                result
            }
        };
        match method {
            "initialize" => {
                let requested = params.get("protocolVersion").and_then(Value::as_str);
                let version = LEGACY_VERSIONS
                    .iter()
                    .find(|v| Some(**v) == requested)
                    .unwrap_or(&LEGACY_VERSIONS[0]);
                self.reply(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": {} },
                        "serverInfo": server_info(),
                        "instructions": INSTRUCTIONS,
                    }),
                );
            }
            "server/discover" => self.reply(
                id,
                finish(
                    json!({
                        // 従来の版は initialize で決めるので、ここには新しい方式の版だけを並べる
                        "supportedVersions": [MODERN_VERSION],
                        "capabilities": { "tools": {} },
                        "instructions": INSTRUCTIONS,
                    }),
                    true,
                ),
            ),
            "ping" => self.reply(id, finish(json!({}), false)),
            "tools/list" => self.reply(id, finish(json!({ "tools": tools() }), true)),
            "tools/call" => self.call_tool(id, params, modern),
            other => self.error(
                id,
                METHOD_NOT_FOUND,
                &format!("Method not found: {other}"),
                None,
            ),
        }
    }

    fn notification(&self, method: &str, params: &Value) {
        if method != "notifications/cancelled" {
            return;
        }
        let Some(id) = params.get("requestId") else {
            return;
        };
        // 取り消されたのが実行中のツールなら、押しているものを離して止める。その要求にはもう応答しない
        if self.running.lock().unwrap().remove(&key(id)) {
            log::info!("MCP: 要求 {id} が取り消されたので、操作を止めます");
            let _ = self.backend.call("stop", &json!({}));
        }
    }

    fn call_tool(&self, id: &Value, params: &Value, modern: bool) {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            self.error(id, INVALID_PARAMS, "name にツールの名前が必要です", None);
            return;
        };
        let (name, id) = (name.to_string(), id.clone());
        let args = params.get("arguments").cloned().unwrap_or(Value::Null);
        let (backend, output, running) = (
            self.backend.clone(),
            self.output.clone(),
            self.running.clone(),
        );
        running.lock().unwrap().insert(key(&id));
        let request = id.clone();
        // 押している間やスクリプトの実行中も、ほかの要求 (ping や取り消し) に応えられるようにする
        let spawned = thread::Builder::new()
            .name("mcp-tool".into())
            .spawn(move || {
                let outcome = run_tool(backend.as_ref(), &name, &args);
                if !running.lock().unwrap().remove(&key(&id)) {
                    // 取り消された
                    return;
                }
                let (text, is_error) = match outcome {
                    Ok(text) => (text, false),
                    Err(Some(e)) => (e.message, true),
                    Err(None) => {
                        let error = json!({
                            "code": INVALID_PARAMS,
                            "message": format!("Unknown tool: {name}"),
                        });
                        send(
                            &output,
                            &json!({ "jsonrpc": "2.0", "id": id, "error": error }),
                        );
                        return;
                    }
                };
                // 引数の間違いや「今は実行できない」は、AI が直せるようにツールの結果として返す
                let mut result = json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error,
                });
                if modern {
                    result = modern_result(result, false);
                }
                send(
                    &output,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                );
            });
        if spawned.is_err() {
            self.running.lock().unwrap().remove(&key(&request));
            self.error(&request, INVALID_REQUEST, "ツールを実行できません", None);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::service::testing::{Rig, dongle};

    /// 書き込まれた行を溜める出力先。
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct Client {
        server: Server,
        sink: Sink,
        next: u64,
    }

    impl Client {
        fn new(rig: &Rig) -> Client {
            let sink = Sink::default();
            Client {
                server: Server::new(Arc::new(Local(rig.service.clone())), Box::new(sink.clone())),
                sink,
                next: 0,
            }
        }

        /// 出力された行のうち、その ID への応答を待って返す。
        fn response(&self, id: &Value) -> Value {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let text = String::from_utf8(self.sink.0.lock().unwrap().clone()).unwrap();
                // まだ書いている途中の行は読まない
                let written = text.rfind('\n').map_or("", |end| &text[..end]);
                for line in written.lines() {
                    let v: Value = serde_json::from_str(line).expect("1 行に 1 つの JSON");
                    assert_eq!(v["jsonrpc"], "2.0");
                    if &v["id"] == id {
                        return v;
                    }
                }
                assert!(Instant::now() < deadline, "応答が来ません: {id}");
                thread::sleep(Duration::from_millis(5));
            }
        }

        fn request(&mut self, method: &str, params: Value) -> Value {
            self.next += 1;
            let id = json!(self.next);
            self.server.handle_line(
                &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
                    .to_string(),
            );
            self.response(&id)
        }

        /// 新しい方式 (要求ごとに版を書く) で送る。
        fn modern(&mut self, method: &str, mut params: Value) -> Value {
            params["_meta"] = json!({
                META_VERSION: MODERN_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {},
            });
            self.request(method, params)
        }

        fn tool(&mut self, name: &str, arguments: Value) -> (String, bool) {
            let r = self.request(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            );
            let result = &r["result"];
            assert!(result.is_object(), "{r}");
            assert!(result.get("resultType").is_none(), "従来の方式には付けない");
            (
                result["content"][0]["text"].as_str().unwrap().to_string(),
                result["isError"] == true,
            )
        }
    }

    #[test]
    fn legacy_clients_start_with_initialize() {
        let rig = Rig::new("mcp-legacy", vec![dongle()]);
        let mut c = Client::new(&rig);
        let r = c.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" },
            }),
        );
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(r["result"]["serverInfo"]["name"], api::APP);
        assert!(r["result"]["capabilities"]["tools"].is_object());
        assert!(
            r["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("status")
        );
        // 知らない版を言われたら、対応しているいちばん新しい版を返す
        let r = c.request("initialize", json!({ "protocolVersion": "2030-01-01" }));
        assert_eq!(r["result"]["protocolVersion"], LEGACY_VERSIONS[0]);
        // 通知には何も返さない
        c.server
            .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        assert_eq!(c.request("ping", json!({}))["result"], json!({}));

        let r = c.request("tools/list", json!({}));
        let tools = r["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "status",
                "connect",
                "wake",
                "disconnect",
                "press",
                "hold",
                "release",
                "stick",
                "run_script",
                "stop"
            ]
        );
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        }

        // ひと通り操作する
        let (text, error) = c.tool("status", json!({}));
        assert!(!error && text.contains("\"state\": \"idle\""), "{text}");
        let (text, error) = c.tool("press", json!({ "buttons": ["a"] }));
        assert!(error && text.contains("connect"), "{text}");
        let (text, error) = c.tool("connect", json!({ "wait_seconds": 10 }));
        assert!(!error && text.contains("\"state\": \"ready\""), "{text}");
        assert!(
            text.contains("\"registering\": true") && text.contains("l と r"),
            "{text}"
        );
        rig.received.lock().unwrap().clear();
        let (text, error) = c.tool("press", json!({ "buttons": ["l", "r"], "duration_ms": 10 }));
        assert_eq!(
            (text.as_str(), error),
            ("L+R を 10 ミリ秒押しました", false)
        );
        let (text, error) = c.tool("run_script", json!({ "script": "a 10ms; wait 5" }));
        assert!(!error && text.contains("115 ミリ秒"), "{text}");
        assert_eq!(rig.buttons(), ["r+l", "", "a", ""]);
        let (_, error) = c.tool("hold", json!({ "buttons": ["zl"] }));
        assert!(!error);
        let (_, error) = c.tool(
            "stick",
            json!({ "stick": "l", "direction": "up", "duration_ms": 10 }),
        );
        assert!(!error);
        let (text, _) = c.tool("status", json!({}));
        assert!(text.contains("\"zl\""), "{text}");
        let (_, error) = c.tool("stop", json!({}));
        assert!(!error);
        // 引数の間違いは、直せるようにツールの結果として返す
        let (text, error) = c.tool("press", json!({ "buttons": ["q"] }));
        assert!(error && text.contains("不明なボタン"), "{text}");
        let (text, error) = c.tool("run_script", json!({}));
        assert!(error && text.contains("script"), "{text}");
        let (text, error) = c.tool("disconnect", Value::Null);
        assert!(!error && text.contains("\"state\": \"idle\""), "{text}");

        // スリープから起こす
        rig.pair();
        let (text, error) = c.tool("wake", json!({}));
        assert!(error && text.contains("登録"), "{text}");
        rig.service
            .set_wake_controller(Some(crate::session::fake_controller()))
            .unwrap();
        let (text, _) = c.tool("status", json!({}));
        assert!(text.contains("\"available\":true"), "{text}");
        let (text, error) = c.tool("wake", json!({ "unlock": true, "wait_seconds": 10 }));
        assert!(!error && text.contains("\"state\": \"ready\""), "{text}");
        assert!(text.contains("\"result\":\"answered\""), "{text}");
        let (_, error) = c.tool("wake", json!({ "wait_seconds": 500 }));
        assert!(error);

        // 無いツールと無いメソッドはプロトコルのエラー
        let r = c.request("tools/call", json!({ "name": "jump" }));
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
        let r = c.request("resources/list", json!({}));
        assert_eq!(r["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn modern_clients_send_the_version_with_every_request() {
        let rig = Rig::new("mcp-modern", vec![dongle()]);
        let mut c = Client::new(&rig);
        let r = c.modern("server/discover", json!({}));
        let result = &r["result"];
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["supportedVersions"], json!([MODERN_VERSION]));
        assert!(result["capabilities"]["tools"].is_object());
        assert_eq!(result["_meta"][META_SERVER_INFO]["name"], api::APP);
        assert!(result["instructions"].as_str().is_some());
        // 覚えておいてよい長さと範囲が無いと、公式のクライアントは結果を受け付けない
        assert_eq!(result["ttlMs"], CACHE_TTL_MS);
        assert_eq!(result["cacheScope"], "public");
        // 版を書き忘れた server/discover にも、新しい方式の形で答える
        let r = c.request("server/discover", json!({}));
        assert_eq!(r["result"]["resultType"], "complete");
        assert_eq!(r["result"]["cacheScope"], "public");

        let r = c.modern("tools/list", json!({}));
        assert_eq!(r["result"]["resultType"], "complete");
        assert_eq!(r["result"]["tools"].as_array().unwrap().len(), 10);
        assert!(r["result"]["ttlMs"].is_u64(), "{}", r["result"]["ttlMs"]);
        assert_eq!(r["result"]["cacheScope"], "public");
        let r = c.modern("ping", json!({}));
        assert_eq!(r["result"]["resultType"], "complete");
        assert!(r["result"].get("ttlMs").is_none());
        let r = c.modern("tools/call", json!({ "name": "status", "arguments": {} }));
        assert_eq!(r["result"]["resultType"], "complete");
        assert_eq!(r["result"]["_meta"][META_SERVER_INFO]["name"], api::APP);
        assert!(r["result"].get("ttlMs").is_none());
        assert_eq!(r["result"]["isError"], false);
        assert!(
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("idle")
        );
        let r = c.modern(
            "tools/call",
            json!({ "name": "press", "arguments": { "buttons": ["a"] } }),
        );
        assert_eq!(r["result"]["resultType"], "complete");
        assert_eq!(r["result"]["isError"], true);

        // 対応していない版には、対応している版を知らせる
        let r = c.request(
            "tools/list",
            json!({ "_meta": { META_VERSION: "1900-01-01" } }),
        );
        assert_eq!(r["error"]["code"], UNSUPPORTED_VERSION);
        assert_eq!(r["error"]["data"]["supported"], json!([MODERN_VERSION]));
        assert_eq!(r["error"]["data"]["requested"], "1900-01-01");
        let r = c.request("tools/list", json!({ "_meta": { META_VERSION: 5 } }));
        assert_eq!(r["error"]["data"]["requested"], "5");
    }

    #[test]
    fn broken_input_and_cancellation() {
        let rig = Rig::new("mcp-cancel", vec![dongle()]);
        let mut c = Client::new(&rig);
        c.server.handle_line("{oops");
        assert_eq!(c.response(&Value::Null)["error"]["code"], PARSE_ERROR);
        c.server.handle_line("");
        c.server
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);

        let (_, error) = c.tool("connect", json!({ "wait_seconds": 10 }));
        assert!(!error);
        // 長いスクリプトの途中でも、ほかの要求に応える
        let id = json!("long");
        c.server.handle_line(
            &json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": "run_script", "arguments": { "script": "hold a; wait 60000" } },
            })
            .to_string(),
        );
        let held = || {
            let shared = rig.service.shared();
            shared.lock().unwrap().remote.buttons.pressed_names()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while held() != ["a"] {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(c.request("ping", json!({}))["result"], json!({}));
        // 取り消されたら止めて、押していたものを離す。取り消した要求にはもう応答しない
        let cancel = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id },
        });
        c.server.run(format!("{cancel}\n").as_bytes());
        let deadline = Instant::now() + Duration::from_secs(10);
        while rig.service.script_running() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(held().is_empty());
        thread::sleep(Duration::from_millis(50));
        let text = String::from_utf8(c.sink.0.lock().unwrap().clone()).unwrap();
        assert!(!text.contains("\"long\""), "{text}");
    }

    #[test]
    fn uses_a_running_instance_when_its_api_is_open() {
        // 画面付き版の役
        let gui = Rig::new("mcp-proxy-gui", vec![dongle()]);
        let server = http::Server::start(gui.service.clone(), 0).unwrap();
        // MCP サーバーの役 (自分のドングルは無い)
        let own = Rig::new("mcp-proxy-own", Vec::new());
        let auto = Auto {
            service: own.service.clone(),
            port: server.port(),
        };
        let status = auto.call("connect", &json!({ "wait_ms": 10000 })).unwrap();
        assert_eq!(status["state"], "ready");
        auto.call("press", &json!({ "buttons": "a", "duration_ms": 10 }))
            .unwrap();
        assert!(gui.buttons().contains(&"a".to_string()));
        assert!(own.buttons().is_empty());
        let e = auto.call("press", &json!({ "buttons": "q" })).unwrap_err();
        assert_eq!(e.code, "bad_request");

        // 画面付き版がいなければ、自分で動かす (ここではドングルが無いので、その旨が返る)
        drop(server);
        let e = auto.call("connect", &json!({})).unwrap_err();
        assert!(e.message.contains("見つかりません"), "{}", e.message);
        // 画面付き版がドングルを使っている場合に備えて、受付をオンにする案内を添える
        assert!(e.message.contains("受け付ける」をオンに"), "{}", e.message);
        // つなぐ操作以外の失敗には添えない
        let e = auto.call("press", &json!({ "buttons": "a" })).unwrap_err();
        assert!(!e.message.contains("画面付き版"), "{}", e.message);
    }
}
