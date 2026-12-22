//! ローカル API。この PC の中 (127.0.0.1) だけから使える、小さな HTTP サーバーとクライアント。
//!
//!   GET  /status            今の状態
//!   GET  /  または /help    使い方の説明 (テキスト)
//!   POST /<操作>            本文に JSON の引数 (無ければ空でよい)。操作は `api` を参照
//!
//! 応答は JSON。成功なら `{"ok": true, ...}`、失敗なら `{"ok": false, "error": {"code", "message"}}`。
//!
//! ブラウザーで開いた Web ページから勝手に操作されないよう、Origin ヘッダーの付いた要求と、
//! Host がこの PC を指していない要求は断る。

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::api::{self, APP, ApiError};
use crate::service::Service;

/// 要求のヘッダー部分の長さの上限
const MAX_HEAD: usize = 16 * 1024;
/// 要求の本文の長さの上限
const MAX_BODY: usize = 256 * 1024;
/// 同時に受け付ける接続の数
const MAX_CONNECTIONS: usize = 32;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// 動いているローカル API。捨てると止まる。
pub struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    /// 127.0.0.1 の指定のポートで待ち受けを始める。port が 0 なら空いているポートを使う。
    pub fn start(service: Arc<Service>, port: u16) -> io::Result<Server> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::Builder::new()
            .name("api".into())
            .spawn(move || accept_loop(&listener, &service, &flag))?;
        log::info!("ローカル API を http://127.0.0.1:{port}/ で始めました");
        Ok(Server {
            port,
            stop,
            thread: Some(thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // 待ち受けを起こして、止める合図に気付かせる
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(500));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        log::info!("ローカル API を止めました");
    }
}

fn accept_loop(listener: &TcpListener, service: &Arc<Service>, stop: &AtomicBool) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(mut stream) = stream else { continue };
        if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            let _ = respond(
                &mut stream,
                503,
                &error_body("failed", "同時に受け付けられる数を超えています"),
            );
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let (service, active) = (service.clone(), active.clone());
        let spawned = thread::Builder::new()
            .name("api-request".into())
            .spawn(move || {
                handle(stream, &service);
                active.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            // 上の closure は実行されないので、ここで数を戻す
            log::warn!("API の要求を処理するスレッドを作れません");
        }
    }
}

struct Request {
    method: String,
    /// ? より前
    path: String,
    /// (小文字にした名前, 値)
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// 要求を読む。エラーは (HTTP のステータス, 説明)。
fn read_request(stream: &mut impl Read) -> Result<Request, (u16, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let end = buf.windows(4).position(|w| w == b"\r\n\r\n");
        if end.unwrap_or(buf.len()) > MAX_HEAD {
            return Err((431, "ヘッダーが長すぎます".to_string()));
        }
        if let Some(i) = end {
            break i;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err((400, "要求が途中で終わりました".to_string())),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) => return Err((408, format!("要求を読めません: {e}"))),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(target), Some(version)) = (first.next(), first.next(), first.next())
    else {
        return Err((400, "HTTP の要求として解釈できません".to_string()));
    };
    if !version.starts_with("HTTP/1.") {
        return Err((400, "HTTP/1.1 で送ってください".to_string()));
    }
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let mut request = Request {
        method: method.to_string(),
        path: target.split('?').next().unwrap_or("").to_string(),
        headers,
        body: buf[head_end + 4..].to_vec(),
    };
    if request.header("transfer-encoding").is_some() {
        return Err((
            411,
            "本文の長さを Content-Length で指定してください".to_string(),
        ));
    }
    let length = match request.header("content-length") {
        None => 0,
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| (400, "Content-Length が数値ではありません".to_string()))?,
    };
    if length > MAX_BODY {
        return Err((413, "本文が長すぎます".to_string()));
    }
    while request.body.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) => return Err((400, "本文が途中で終わりました".to_string())),
            Ok(n) => request.body.extend_from_slice(&chunk[..n]),
            Err(e) => return Err((408, format!("本文を読めません: {e}"))),
        }
    }
    request.body.truncate(length);
    Ok(request)
}

/// Host ヘッダーがこの PC を指しているか (DNS リバインディングで外の名前から呼ばれるのを防ぐ)。
fn is_local_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        // [::1]:39715 の形
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.rsplit_once(':').map_or(host, |(name, port)| {
            if port.chars().all(|c| c.is_ascii_digit()) {
                name
            } else {
                host
            }
        }),
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

fn error_body(code: &str, message: &str) -> Value {
    json!({ "ok": false, "app": APP, "error": { "code": code, "message": message } })
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn write_response(
    stream: &mut impl Write,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status_text(status),
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn respond(stream: &mut impl Write, status: u16, body: &Value) -> io::Result<()> {
    let mut text = body.to_string();
    text.push('\n');
    write_response(
        stream,
        status,
        "application/json; charset=utf-8",
        text.as_bytes(),
    )
}

/// 操作の結果を応答の形にする。
fn envelope(result: Result<Value, ApiError>) -> (u16, Value) {
    match result {
        Ok(value) => {
            let mut map = Map::new();
            map.insert("ok".to_string(), Value::Bool(true));
            map.insert("app".to_string(), Value::String(APP.to_string()));
            match value {
                Value::Object(fields) => map.extend(fields),
                other => {
                    map.insert("result".to_string(), other);
                }
            }
            (200, Value::Object(map))
        }
        Err(e) => {
            let status = match e.code {
                "bad_request" => 400,
                "unknown_method" => 404,
                _ => 409,
            };
            (status, error_body(e.code, &e.message))
        }
    }
}

/// 要求を見て、応答 (ステータス, 種類, 本文) を決める。
fn route(request: &Request, service: &Arc<Service>) -> (u16, &'static str, Vec<u8>) {
    const JSON: &str = "application/json; charset=utf-8";
    let json_response = |status: u16, body: Value| {
        let mut text = body.to_string();
        text.push('\n');
        (status, JSON, text.into_bytes())
    };
    let refuse = |status: u16, message: &str| json_response(status, error_body("refused", message));
    if request.header("origin").is_some() {
        return refuse(
            403,
            "Web ページからの要求は受け付けません (Origin ヘッダーが付いています)",
        );
    }
    if request.header("host").is_some_and(|h| !is_local_host(h)) {
        return refuse(
            403,
            "Host が 127.0.0.1 か localhost の要求だけを受け付けます",
        );
    }
    let name = request.path.trim_matches('/');
    match request.method.as_str() {
        "GET" | "HEAD" => match name {
            "" | "help" => {
                let mut text = api::help(service.kind());
                text.push_str(HTTP_HELP);
                (200, "text/plain; charset=utf-8", text.into_bytes())
            }
            "status" => {
                let (status, body) = envelope(Ok(api::status(service)));
                json_response(status, body)
            }
            _ => refuse(
                405,
                "状態は GET /status、説明は GET /help、それ以外の操作は POST で送ってください",
            ),
        },
        "POST" => {
            let text = String::from_utf8_lossy(&request.body);
            let params = if text.trim().is_empty() {
                Value::Null
            } else {
                match serde_json::from_str::<Value>(&text) {
                    Ok(v) => v,
                    Err(e) => {
                        return json_response(
                            400,
                            error_body(
                                "bad_request",
                                &format!("本文を JSON として解釈できません: {e}"),
                            ),
                        );
                    }
                }
            };
            let (status, body) = envelope(api::call(service, name, &params));
            json_response(status, body)
        }
        _ => refuse(405, "GET か POST で送ってください"),
    }
}

const HTTP_HELP: &str = "

HTTP での呼び出し方 (この PC の中からだけ使えます):
  GET  /status          今の状態
  POST /<操作>          本文に JSON の引数。引数が無ければ本文は空でよい
  例: curl -s http://127.0.0.1:39715/status
      curl -s -X POST http://127.0.0.1:39715/connect -d '{\"wait_ms\": 30000}'
      curl -s -X POST http://127.0.0.1:39715/press -d '{\"buttons\": \"a\"}'
      curl -s -X POST http://127.0.0.1:39715/run -d '{\"script\": \"l r; wait 500; a\"}'
  応答は JSON で、成功なら ok が true、失敗なら error.message に理由が入ります。
";

fn handle(mut stream: TcpStream, service: &Arc<Service>) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let outcome = match read_request(&mut stream) {
        Ok(request) => {
            let (status, content_type, body) = route(&request, service);
            let body = if request.method == "HEAD" {
                Vec::new()
            } else {
                body
            };
            write_response(&mut stream, status, content_type, &body)
        }
        Err((status, message)) => {
            respond(&mut stream, status, &error_body("bad_request", &message))
        }
    };
    if let Err(e) = outcome {
        log::debug!("API の応答を送れません: {e}");
    }
}

/// クライアント側の失敗。
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    /// 待ち受けているプログラムがいない
    Unreachable(String),
    /// 相手が操作を断った、または失敗した
    Api(ApiError),
    /// 応答が壊れている、または別のプログラムが応答した
    Protocol(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Unreachable(e) | CallError::Protocol(e) => f.write_str(e),
            CallError::Api(e) => f.write_str(&e.message),
        }
    }
}

/// 起動中の画面付き版 (または `serve`) のローカル API を呼ぶ。
/// timeout は応答を待つ長さ。None なら相手が返すまで待つ (長いスクリプト用)。
pub fn call(
    port: u16,
    method: &str,
    params: &Value,
    timeout: Option<Duration>,
) -> Result<Value, CallError> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
        .map_err(|e| CallError::Unreachable(format!("127.0.0.1:{port} につながりません: {e}")))?;
    let protocol =
        |e: io::Error| CallError::Protocol(format!("ローカル API とやり取りできません: {e}"));
    stream.set_read_timeout(timeout).map_err(protocol)?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(protocol)?;
    let _ = stream.set_nodelay(true);
    let body = match params {
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let request = format!(
        "POST /{method} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).map_err(protocol)?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).map_err(protocol)?;
    let text = String::from_utf8_lossy(&response);
    let other_program =
        || CallError::Protocol(format!("ポート {port} で別のプログラムが応答しました"));
    let (_, body) = text.split_once("\r\n\r\n").ok_or_else(other_program)?;
    let value: Value = serde_json::from_str(body).map_err(|_| other_program())?;
    if value["app"] != APP {
        return Err(other_program());
    }
    if value["ok"] == true {
        return Ok(value);
    }
    let code = match value["error"]["code"].as_str() {
        Some("bad_request") => "bad_request",
        Some("unknown_method") => "unknown_method",
        _ => "failed",
    };
    Err(CallError::Api(ApiError {
        code,
        message: value["error"]["message"]
            .as_str()
            .unwrap_or("理由の分からない失敗")
            .to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testing::{Rig, dongle};

    /// 生の要求を送って、(ステータス, 本文) を受け取る。
    fn raw(port: u16, request: &str) -> (u16, String) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let status = response
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = response
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or_default();
        (status, body)
    }

    fn get(port: u16, path: &str, extra: &str) -> (u16, String) {
        raw(
            port,
            &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}\r\n"),
        )
    }

    fn post(port: u16, path: &str, body: &str) -> (u16, Value) {
        let (status, text) = raw(
            port,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: localhost:{port}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    #[test]
    fn serves_the_api_over_http() {
        let rig = Rig::new("http", vec![dongle()]);
        let server = Server::start(rig.service.clone(), 0).unwrap();
        let port = server.port();

        let (status, body) = get(port, "/status", "");
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (&v["ok"], &v["app"], &v["state"]),
            (&json!(true), &json!(APP), &json!("idle"))
        );
        let (status, body) = get(port, "/", "");
        assert_eq!(status, 200);
        assert!(
            body.contains("curl") && body.contains("waitready"),
            "{body}"
        );

        // 引数は本文の JSON。curl の既定の Content-Type でも通る
        let (status, v) = post(port, "/connect", r#"{"wait_ms": 10000}"#);
        assert_eq!((status, &v["state"]), (200, &json!("ready")));
        rig.received.lock().unwrap().clear();
        let (status, v) = post(port, "/press?x=1", r#"{"buttons": "a", "duration_ms": 10}"#);
        assert_eq!((status, &v["ok"]), (200, &json!(true)), "{v}");
        assert_eq!(rig.buttons(), ["a", ""]);
        // 本文が空でも呼べる
        let (status, v) = post(port, "/release", "");
        assert_eq!((status, &v["ok"]), (200, &json!(true)));

        // 間違いは理由を付けて返す
        let (status, v) = post(port, "/press", r#"{"buttons": "q"}"#);
        assert_eq!((status, &v["error"]["code"]), (400, &json!("bad_request")));
        let (status, v) = post(port, "/press", "{oops");
        assert_eq!((status, &v["error"]["code"]), (400, &json!("bad_request")));
        let (status, v) = post(port, "/jump", "");
        assert_eq!(
            (status, &v["error"]["code"]),
            (404, &json!("unknown_method"))
        );
        let (status, _) = get(port, "/press", "");
        assert_eq!(status, 405);
        let (status, _) = raw(port, "DELETE /status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(status, 405);
        let (status, _) = raw(port, "hello\r\n\r\n");
        assert_eq!(status, 400);

        // クライアント
        let v = call(port, "status", &Value::Null, Some(IO_TIMEOUT)).unwrap();
        assert_eq!(v["state"], "ready");
        let v = call(
            port,
            "press",
            &json!({ "buttons": "b", "duration_ms": 10 }),
            None,
        )
        .unwrap();
        assert_eq!(v["message"], "B を 10 ミリ秒押しました");
        let e = call(port, "press", &json!({ "buttons": "q" }), None).unwrap_err();
        assert!(
            matches!(&e, CallError::Api(e) if e.code == "bad_request"),
            "{e:?}"
        );

        // 止めたあとはつながらない
        drop(server);
        let e = call(port, "status", &Value::Null, Some(IO_TIMEOUT)).unwrap_err();
        assert!(matches!(e, CallError::Unreachable(_)), "{e:?}");
    }

    #[test]
    fn refuses_requests_from_web_pages() {
        let rig = Rig::new("http-origin", vec![dongle()]);
        let server = Server::start(rig.service.clone(), 0).unwrap();
        let port = server.port();
        // ブラウザーは、ほかのサイトのページからの POST に Origin を付ける
        let (status, body) = raw(
            port,
            &format!(
                "POST /press HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://example.com\r\nContent-Type: text/plain\r\nContent-Length: 16\r\n\r\n{{\"buttons\": \"a\"}}"
            ),
        );
        assert_eq!(status, 403, "{body}");
        let (status, _) = get(port, "/status", "Origin: null\r\n");
        assert_eq!(status, 403);
        // 外の名前をこの PC に向けて呼ぶ手口 (DNS リバインディング) も断る
        let (status, _) = raw(
            port,
            "GET /status HTTP/1.1\r\nHost: evil.example.com:39715\r\n\r\n",
        );
        assert_eq!(status, 403);
        assert!(rig.buttons().is_empty());

        assert!(is_local_host("127.0.0.1") && is_local_host("127.0.0.1:39715"));
        assert!(is_local_host("localhost:1") && is_local_host("LOCALHOST"));
        assert!(is_local_host("[::1]:39715") && is_local_host("[::1]"));
        assert!(!is_local_host("example.com") && !is_local_host("127.0.0.1.example.com:80"));
        assert!(!is_local_host("192.168.1.5:39715") && !is_local_host(""));
    }

    #[test]
    fn request_limits() {
        let long = format!(
            "GET /status HTTP/1.1\r\nX: {}\r\n\r\n",
            "a".repeat(MAX_HEAD + 10)
        );
        assert_eq!(
            read_request(&mut long.as_bytes()).err().map(|e| e.0),
            Some(431)
        );
        let big = format!(
            "POST /run HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert_eq!(
            read_request(&mut big.as_bytes()).err().map(|e| e.0),
            Some(413)
        );
        let chunked = "POST /run HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert_eq!(
            read_request(&mut chunked.as_bytes()).err().map(|e| e.0),
            Some(411)
        );
        let short = "POST /run HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc";
        assert_eq!(
            read_request(&mut short.as_bytes()).err().map(|e| e.0),
            Some(400)
        );
        let ok = "POST /run?a=b HTTP/1.1\r\nContent-Length: 3\r\nX-Test: 1\r\n\r\nabcdef";
        let request = read_request(&mut ok.as_bytes()).ok().unwrap();
        assert_eq!(
            (request.path.as_str(), request.body.as_slice()),
            ("/run", &b"abc"[..])
        );
        assert_eq!(request.header("x-test"), Some("1"));
    }
}
