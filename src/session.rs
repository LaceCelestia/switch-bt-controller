//! Switch との接続を別スレッドで動かす。画面や API は `Session` を通して状態を見たり止めたりする。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::engine::{Engine, Options, Phase, Start, Status};
use crate::msg::{ConsoleMsg, Msg};
use crate::notify::Notifier;

/// 動いている接続。
pub struct Session {
    /// 入力を送る口
    pub tx: Sender<Msg>,
    status: Arc<Mutex<Status>>,
    /// 終わったら結果が入る
    result: Arc<Mutex<Option<Result<(), String>>>>,
    stop: Arc<AtomicBool>,
}

impl Session {
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    /// 終わっていれば結果を返す (ドングルはもう閉じている)。
    pub fn finished(&self) -> Option<Result<(), String>> {
        self.result.lock().unwrap().clone()
    }

    /// 止めるよう頼む。止まったかどうかは `finished` で分かる。
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.tx.send(Msg::Console(ConsoleMsg::Quit));
    }

    fn spawn(
        name: &str,
        notifier: Notifier,
        body: impl FnOnce(
            Sender<Msg>,
            &Receiver<Msg>,
            Arc<Mutex<Status>>,
            &AtomicBool,
        ) -> anyhow::Result<()>
        + Send
        + 'static,
    ) -> Session {
        let (tx, rx) = mpsc::channel();
        let session = Session {
            tx: tx.clone(),
            status: Arc::default(),
            result: Arc::default(),
            stop: Arc::default(),
        };
        let (status, result, stop) = (
            session.status.clone(),
            session.result.clone(),
            session.stop.clone(),
        );
        thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                // body が返った時点でドングルは閉じている (Engine は body の中で破棄される)
                let outcome = body(tx, &rx, status, &stop);
                if let Err(e) = &outcome
                    && !stop.load(Ordering::Relaxed)
                {
                    log::error!("{e:#}");
                }
                log::logger().flush();
                *result.lock().unwrap() = Some(outcome.map_err(|e| format!("{e:#}")));
                notifier.notify();
            })
            .expect("thread spawn");
        session
    }
}

/// 接続を始める関数 (テストでは偽物に差し替える)。
/// 状態が変わるたびに、渡された `Notifier` で知らせる。
pub type Starter = Box<dyn FnMut(Options, Notifier) -> Session + Send>;

/// 本物: ドングルを開いて Switch とつなぐ。
pub fn real(opts: Options, notifier: Notifier) -> Session {
    let changed = notifier.clone();
    Session::spawn("engine", notifier, move |tx, rx, status, stop| {
        let mut engine = Engine::start(opts, tx, rx)?;
        if stop.load(Ordering::Relaxed) {
            engine.shutdown();
            return Ok(());
        }
        engine.set_status_sink(status, Box::new(move || changed.notify()));
        let result = engine.run(rx);
        engine.shutdown();
        result
    })
}

/// 偽物: ドングルも Switch も無しで、接続の進み方だけをまねる (画面の確認とテスト用)。
/// 受け取った入力は `received` に溜める。
pub fn fake(
    opts: Options,
    notifier: Notifier,
    step: Duration,
    received: Arc<Mutex<Vec<ConsoleMsg>>>,
) -> Session {
    let changed = notifier.clone();
    Session::spawn("fake-engine", notifier, move |_tx, rx, status, stop| {
        let set = |phase: Phase, registering: bool| {
            {
                let mut s = status.lock().unwrap();
                s.phase = phase;
                s.registering = registering;
            }
            changed.notify();
        };
        let registering = opts.start == Start::Pair || !opts.pairing_file.exists();
        let script: [(Phase, &str); 3] = [
            (
                if registering {
                    Phase::Pairing
                } else {
                    Phase::Connecting
                },
                if registering {
                    "Switch の HOME メニューで「コントローラー」→「持ちかた/順番を変える」を開いてください。\n接続を待っています…"
                } else {
                    "Switch へ接続しています…"
                },
            ),
            (
                Phase::Handshake,
                "HID チャンネルが開きました。Switch の応答を待っています…",
            ),
            (
                Phase::Ready { player: Some(1) },
                "コントローラーとして認識されました (プレイヤー 1)",
            ),
        ];
        log::info!("(動作確認用の偽の接続です。ドングルは使いません)");
        let mut next = Instant::now() + step;
        let mut at = 0;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(Msg::Console(ConsoleMsg::Quit)) => return Ok(()),
                Ok(Msg::Console(m)) => received.lock().unwrap().push(m),
                Ok(Msg::Hci(_)) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if at < script.len() && Instant::now() >= next {
                let (phase, text) = script[at].clone();
                set(phase, registering);
                log::info!("{text}");
                at += 1;
                next = Instant::now() + step;
            }
        }
    })
}
