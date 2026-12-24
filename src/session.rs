//! Switch との接続を別スレッドで動かす。画面や API は `Session` を通して状態を見たり止めたりする。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::engine::{self, Engine, Options, Phase, Start, Status, StatusSink};
use crate::msg::{ConsoleMsg, Msg};
use crate::notify::Notifier;
use crate::storage::WakeController;
use crate::wake::{NotRestored, Outcome};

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
                let outcome = match body(tx, &rx, status, &stop) {
                    // 止めるよう頼まれたので途中でやめた。ただし、ドングルを元に戻せていないことは知らせる
                    Err(e) if stop.load(Ordering::Relaxed) && !e.is::<NotRestored>() => {
                        log::debug!("途中でやめました: {e:#}");
                        Ok(())
                    }
                    other => other,
                };
                if let Err(e) = &outcome {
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

/// 本物: ドングルを開いて Switch とつなぐ (または、起こすときにまねるコントローラーを探す)。
pub fn real(opts: Options, notifier: Notifier) -> Session {
    let changed = notifier.clone();
    Session::spawn("engine", notifier, move |tx, rx, status, stop| {
        let sink = StatusSink { status, changed };
        if opts.start == Start::FindController {
            engine::find_controller(&opts, tx, rx, Some(&sink))?;
            return Ok(());
        }
        let mut engine = Engine::start(opts, tx, rx, Some(sink))?;
        if stop.load(Ordering::Relaxed) {
            engine.shutdown();
            return Ok(());
        }
        engine.run(rx)
    })
}

/// 偽物が見つけるコントローラー (架空のアドレス)。
pub fn fake_controller() -> WakeController {
    WakeController::from_address("11:22:33:44:55:66").expect("address")
}

/// 偽物: ドングルも Switch も無しで、接続の進み方だけをまねる (画面の確認とテスト用)。
/// 受け取った入力は `received` に溜める。
pub fn fake(
    opts: Options,
    notifier: Notifier,
    step: Duration,
    received: Arc<Mutex<Vec<ConsoleMsg>>>,
) -> Session {
    /// 進み具合の 1 段階と、そのときに出す案内
    type Step = (Phase, Option<Outcome>, &'static str);

    fn steps(start: Start, registering: bool) -> Vec<Step> {
        if start == Start::FindController {
            return vec![(
                Phase::Searching,
                None,
                "Switch 2 をスリープにしてから、プロコン2 をドングルの近くに置いて、HOME ボタンを押してください…",
            )];
        }
        let mut steps = Vec::new();
        let mut wake = None;
        if matches!(start, Start::Wake { .. }) {
            steps.push((Phase::Waking, None, "スリープ中の Switch 2 を起こします…"));
            wake = Some(Outcome::Answered);
        }
        steps.push(if registering {
            (
                Phase::Pairing,
                wake,
                "Switch の HOME メニューで「コントローラー」→「持ちかた/順番を変える」を開いてください。\n接続を待っています…",
            )
        } else {
            (Phase::Connecting, wake, "Switch へ接続しています…")
        });
        steps.push((
            Phase::Handshake,
            wake,
            "HID チャンネルが開きました。Switch の応答を待っています…",
        ));
        steps.push((
            Phase::Ready { player: Some(1) },
            wake,
            "コントローラーとして認識されました (プレイヤー 1)",
        ));
        steps
    }

    let changed = notifier.clone();
    Session::spawn("fake-engine", notifier, move |_tx, rx, status, stop| {
        let mut start = opts.start;
        let registering = start == Start::Pair || !opts.pairing_file.exists();
        let mut script = steps(start, registering).into_iter();
        log::info!("(動作確認用の偽の接続です。ドングルは使いません)");
        let mut next = Instant::now() + step;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(Msg::Console(ConsoleMsg::Quit)) => return Ok(()),
                Ok(Msg::Console(ConsoleMsg::Wake { unlock })) => {
                    start = Start::Wake { unlock };
                    script = steps(start, false).into_iter();
                    next = Instant::now();
                }
                Ok(Msg::Console(m)) => received.lock().unwrap().push(m),
                Ok(Msg::Hci(_)) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if Instant::now() < next {
                continue;
            }
            if let Some((phase, wake, text)) = script.next() {
                {
                    let mut s = status.lock().unwrap();
                    s.phase = phase;
                    s.registering = registering;
                    s.wake = wake;
                }
                changed.notify();
                log::info!("{text}");
                next = Instant::now() + step;
            } else if start == Start::FindController {
                let found = fake_controller();
                found.save(&opts.wake_file)?;
                log::info!("{} を登録しました", found.label());
                return Ok(());
            }
        }
    })
}
