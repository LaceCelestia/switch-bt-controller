//! 入力のまとめ役。キーボードとゲームパッドを数ミリ秒ごとに読んで割り当て表に通し、
//! 画面のボタンや API (AI や外部ツール) からの入力を重ねて、本体へ送る。
//! 画面や API とは `Shared` を介してやり取りする。

use std::collections::HashSet;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::gamepad::{Gamepads, JoyModel, PadPoll};
use crate::mapping::{
    self, Class, Inputs, JoySnapshot, Mapping, PadState, PressDetector, Source, VK_ESCAPE,
};
use crate::msg::Msg;
use crate::notify::Notifier;
use crate::play;
use crate::procon::Buttons;

/// 読み取りの間隔 (Switch とつながっている間と、割り当てる入力を待っている間)
const INTERVAL: Duration = Duration::from_millis(4);
/// つながっていない間の読み取りの間隔。画面に入力の様子を出すだけなので、ゆっくりでよい
const IDLE_INTERVAL: Duration = Duration::from_millis(16);
/// キーボードもゲームパッドも読まないとき (画面無しの API 専用) に、起こされなくても見回る間隔
const REMOTE_INTERVAL: Duration = Duration::from_secs(1);

/// 「押して割り当て」で待つ入力の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    Keyboard,
    Pad,
    /// キーボードでもゲームパッドでも、先に押された方
    Any,
}

impl Capture {
    fn reads_keys(self) -> bool {
        self != Capture::Pad
    }

    fn accepts(self, source: Source) -> bool {
        match self {
            Capture::Keyboard => source.is_keyboard(),
            Capture::Pad => !source.is_keyboard(),
            Capture::Any => true,
        }
    }
}

/// 「押して割り当て」の結果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Captured {
    Source(Source),
    /// Esc で取り消された
    Cancelled,
}

/// API (AI や外部ツール) から押されている入力。手元のキーボードやゲームパッドの入力に重ねて送る。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Remote {
    pub buttons: Buttons,
    /// スティックの倒し量 (-1.0..=1.0、右・上が正)
    pub left: (f32, f32),
    pub right: (f32, f32),
}

/// 2 つのスティック入力のうち、大きく倒している方。
fn stronger(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    if b.0.hypot(b.1) > a.0.hypot(a.1) {
        b
    } else {
        a
    }
}

/// 画面と入力スレッドが共有する状態。
pub struct Shared {
    pub mapping: Mapping,
    /// 他のウィンドウが前面でもキーボードを読む
    pub background_keys: bool,
    /// 割り当てる入力を待っている
    pub capture: Option<Capture>,
    /// 待っていた入力の結果。画面が受け取ったら None に戻す
    pub captured: Option<Captured>,
    /// 今押されている入力 (表の強調表示用)
    pub active: Vec<Source>,
    /// Switch へ送っている状態
    pub state: PadState,
    /// 使っているゲームパッドの説明
    pub pad_label: Option<String>,
    /// 割り当て表のゲームパッドの列に出す割り当ての種類。
    /// つながっているパッドに合わせ、Xbox 系とそれ以外が両方つながっていれば最後に操作した方
    pub pad_class: Class,
    /// 最後につながっていた Xbox 系以外のパッドの (VID, PID)。ボタンの呼び名を選ぶのに使う
    pub joy_ids: Option<(u16, u16)>,
    /// ゲームパッドの読み取りに掛かった時間の最大 (動作確認用)
    pub poll_max: Duration,
    /// 本体へ入力を送る口。接続していない間は None
    pub engine: Option<Sender<Msg>>,
    /// この値が変わったら、状態をすべて送り直す
    pub engine_gen: u64,
    /// 画面のボタンから一定時間押すボタン (ボタン, 離す時刻)
    pub taps: Vec<(Buttons, Instant)>,
    /// 画面が受け取ったキー (Windows 以外ではこれをキーボード入力として使う)
    pub gui_keys: HashSet<u16>,
    /// API (AI や外部ツール) から押されている入力
    pub remote: Remote,
    /// キーボードとゲームパッドを読む。画面無しで API だけを使うときは false
    pub local_input: bool,
    /// 割り当て表を書き換えるたびに増やす (読むキーの一覧を作り直す合図)
    pub mapping_gen: u64,
    /// 画面に見える状態が変わったら知らせる先
    pub notifier: Notifier,
    /// 入力スレッド。待ち時間の途中で起こすのに使う
    pub waker: Option<thread::Thread>,
    /// 入力スレッドが回った回数 (動いていることの確認用)
    pub ticks: u64,
    pub quit: bool,
}

impl Shared {
    pub fn new(mapping: Mapping) -> Shared {
        Shared {
            mapping,
            background_keys: false,
            capture: None,
            captured: None,
            active: Vec::new(),
            state: PadState::default(),
            pad_label: None,
            pad_class: Class::Pad,
            joy_ids: None,
            poll_max: Duration::ZERO,
            engine: None,
            engine_gen: 0,
            taps: Vec::new(),
            gui_keys: HashSet::new(),
            remote: Remote::default(),
            local_input: true,
            mapping_gen: 0,
            notifier: Notifier::default(),
            waker: None,
            ticks: 0,
            quit: false,
        }
    }

    /// 入力スレッドを待ち時間の途中で起こす (押したボタンや接続の変化をすぐ反映させる)。
    pub fn wake(&self) {
        if let Some(thread) = &self.waker {
            thread.unpark();
        }
    }

    /// 次に入力を読むまでの待ち時間。
    fn next_wait(&self, now: Instant) -> Duration {
        let base = if !self.local_input {
            REMOTE_INTERVAL
        } else if self.engine.is_some() || self.capture.is_some() {
            INTERVAL
        } else {
            IDLE_INTERVAL
        };
        // 画面のボタンから押したボタンは、時間どおりに離す
        match self.taps.iter().map(|(_, until)| *until).min() {
            Some(until) => base.min(until.saturating_duration_since(now)),
            None => base,
        }
    }
}

/// 1 回の読み取りで何を読むか。
#[derive(Clone, Debug, PartialEq)]
pub struct Scan {
    /// 読むキー (仮想キーコード)
    pub keys: Vec<u16>,
    pub background: bool,
    /// この読み取りを決めたときの「押して割り当て」の状態
    pub capture: Option<Capture>,
}

/// 割り当てに使えるキーか。
/// 左右を区別する修飾キー (Shift などは左右共通の方を使う)、Windows キー、
/// 押しっぱなしに見えることがある日本語キーボードの切り替えキーは除く。
fn assignable_key(vk: u16) -> bool {
    !matches!(vk, 0x5B | 0x5C | 0xA0..=0xA5 | 0xE5 | 0xF0..=0xF6) && vk != VK_ESCAPE
}

impl Scan {
    pub fn plan(sh: &Shared) -> Scan {
        let mut keys = match sh.capture {
            Some(capture) if capture.reads_keys() => {
                (0x08..=0xFEu16).filter(|vk| assignable_key(*vk)).collect()
            }
            _ => sh.mapping.keys(),
        };
        if sh.capture.is_some() {
            keys.push(VK_ESCAPE);
        }
        Scan {
            keys,
            background: sh.background_keys,
            capture: sh.capture,
        }
    }
}

/// 読み取った入力から、送る状態と「押して割り当て」の結果を決める。
#[derive(Default)]
pub struct Worker {
    detector: Option<PressDetector>,
    /// 最後に本体へ送った状態
    sent: Option<PadState>,
    generation: u64,
    /// 割り当てたばかりの入力。離されるまで Switch へは何も送らない
    muted: Option<Source>,
    /// 前回押されていたゲームパッドの入力
    pad_active: Vec<Source>,
}

/// 割り当て表のゲームパッドの列に、どちらの種類のパッドの割り当てを出すか。
/// 片方だけつながっていればそのパッド。両方つながっていれば、新しく押された方に切り替える。
/// どちらもつながっていなければ、前のまま。
fn pad_class(current: Class, inputs: &Inputs, pressed: &[Source]) -> Class {
    match (inputs.pad.is_some(), inputs.joy.is_some()) {
        (true, false) => Class::Pad,
        (false, true) => Class::Joy,
        (true, true) => pressed.last().map_or(current, |s| s.class()),
        (false, false) => current,
    }
}

impl Worker {
    /// 読み取った入力を反映する。画面に見える状態が変わったら true を返す。
    pub fn step(&mut self, sh: &mut Shared, scan: &Scan, inputs: &Inputs, now: Instant) -> bool {
        let deadzone = sh.mapping.deadzone;
        let before = (sh.state, sh.pad_class, sh.captured);
        let active = mapping::active_sources(inputs, deadzone);
        let mut changed = active != sh.active;
        sh.active = active;
        sh.ticks += 1;

        let pad_active: Vec<Source> = sh
            .active
            .iter()
            .copied()
            .filter(|s| !s.is_keyboard())
            .collect();
        let pressed: Vec<Source> = pad_active
            .iter()
            .copied()
            .filter(|s| !self.pad_active.contains(s))
            .collect();
        sh.pad_class = pad_class(sh.pad_class, inputs, &pressed);
        self.pad_active = pad_active;

        let capturing = sh.capture.is_some();
        match sh.capture {
            // 割り当て待ちになる前に読んだ入力は、読んだキーの範囲が違うので基準にしない
            Some(_) if scan.capture != sh.capture => self.detector = None,
            Some(_) if inputs.keys.contains(&VK_ESCAPE) => {
                sh.capture = None;
                sh.captured = Some(Captured::Cancelled);
                self.detector = None;
            }
            Some(capture) => {
                let pressed = self
                    .detector
                    .get_or_insert_with(PressDetector::default)
                    .update(inputs, deadzone);
                if let Some(source) = pressed.into_iter().find(|s| capture.accepts(*s)) {
                    sh.capture = None;
                    sh.captured = Some(Captured::Source(source));
                    self.detector = None;
                    self.muted = Some(source);
                }
            }
            None => self.detector = None,
        }
        if self.muted.is_some_and(|m| !sh.active.contains(&m)) {
            self.muted = None;
        }

        // 割り当て中に押したキーやボタンは Switch へ送らない
        let mut state = if capturing || self.muted.is_some() {
            PadState::default()
        } else {
            sh.mapping.state(inputs)
        };
        sh.taps.retain(|(_, until)| *until > now);
        for (buttons, _) in &sh.taps {
            state.buttons.insert(*buttons);
        }
        // API からの入力を重ねる。ボタンはどちらかが押していれば押す。スティックは大きく倒している方
        state.buttons.insert(sh.remote.buttons);
        state.left = stronger(state.left, sh.remote.left);
        state.right = stronger(state.right, sh.remote.right);
        sh.state = state;

        if sh.engine_gen != self.generation {
            self.generation = sh.engine_gen;
            self.sent = None;
        }
        match &sh.engine {
            Some(tx) if self.sent != Some(state) => {
                if play::send_state(tx, sh.mapping.kind(), self.sent, state) {
                    self.sent = Some(state);
                } else {
                    // 本体が止まった
                    sh.engine = None;
                    self.sent = None;
                    changed = true;
                }
            }
            Some(_) => {}
            None => self.sent = None,
        }
        changed || before != (sh.state, sh.pad_class, sh.captured)
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(virtual_key: i32) -> i16;
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(window: *mut c_void, process_id: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    pub fn key_down(vk: u16) -> bool {
        (unsafe { GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
    }

    /// 前面のウィンドウがこのプログラムのものか。
    pub fn foreground_is_ours() -> bool {
        unsafe {
            let window = GetForegroundWindow();
            if window.is_null() {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(window, &mut pid);
            pid == GetCurrentProcessId()
        }
    }
}

/// 押されているキーを読む。
#[cfg(windows)]
fn read_keys(scan: &Scan, _shared: &Mutex<Shared>) -> HashSet<u16> {
    if !scan.background && !sys::foreground_is_ours() {
        return HashSet::new();
    }
    scan.keys
        .iter()
        .copied()
        .filter(|vk| sys::key_down(*vk))
        .collect()
}

/// Windows 以外ではキーの状態を直接読めないので、画面が受け取ったキーを使う。
#[cfg(not(windows))]
fn read_keys(scan: &Scan, shared: &Mutex<Shared>) -> HashSet<u16> {
    let keys = shared.lock().unwrap().gui_keys.clone();
    keys.into_iter()
        .filter(|vk| scan.keys.contains(vk))
        .collect()
}

/// 入力スレッドを始める。`Shared::quit` を立てて `Shared::wake` を呼ぶと終わる。
/// fake_pad を指定すると、その (VID, PID) の Xbox 系以外のパッドが何も押されずに
/// つながっているものとして扱う (表示の確認用)。
pub fn spawn(shared: Arc<Mutex<Shared>>, fake_pad: Option<(u16, u16)>) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("input".into())
        .spawn(move || run(&shared, fake_pad))
        .expect("thread spawn")
}

/// 読むキーの一覧を作り直す必要があるかを見分ける値 (割り当ての版、入力待ち、前面でなくても読むか)。
type PlanKey = (u64, Option<Capture>, bool);

fn run(shared: &Mutex<Shared>, fake_pad: Option<(u16, u16)>) {
    let mut pads = Gamepads::new();
    let mut worker = Worker::default();
    // 読むキーの一覧は、割り当てや設定が変わったときだけ作り直す
    let mut plan: Option<(PlanKey, Scan)> = None;
    // ゲームパッドの説明は、つながっているパッドが変わったときだけ作り直す
    let mut pad_identity = None;
    let notifier = {
        let mut sh = shared.lock().unwrap();
        sh.waker = Some(thread::current());
        sh.notifier.clone()
    };
    loop {
        let local = {
            let sh = shared.lock().unwrap();
            if sh.quit {
                return;
            }
            let key = (sh.mapping_gen, sh.capture, sh.background_keys);
            if plan.as_ref().map(|(k, _)| *k) != Some(key) {
                plan = Some((key, Scan::plan(&sh)));
            }
            sh.local_input
        };
        let scan = &plan.as_ref().expect("plan").1;

        // Xbox 系以外のパッド (DualSense など) も、割り当ての有無にかかわらず探す
        let started = Instant::now();
        let mut label = None;
        let poll = match fake_pad {
            _ if !local => PadPoll::default(),
            Some(ids) => {
                if pad_identity.is_none() {
                    pad_identity = Some((None, None));
                    label = Some(JoyModel::from_ids(ids).name().map(str::to_string));
                }
                PadPoll {
                    pad: None,
                    joy: Some(JoySnapshot::default()),
                    joy_ids: Some(ids),
                }
            }
            None => {
                let poll = pads.poll(true);
                let identity = pads.identity();
                if pad_identity != Some(identity) {
                    pad_identity = Some(identity);
                    label = Some(pads.label());
                }
                poll
            }
        };
        let took = started.elapsed();
        let inputs = Inputs {
            keys: if local {
                read_keys(scan, shared)
            } else {
                HashSet::new()
            },
            pad: poll.pad,
            joy: poll.joy,
        };
        let (changed, wait, local) = {
            let mut sh = shared.lock().unwrap();
            let mut changed = false;
            if let Some(label) = label
                && sh.pad_label != label
            {
                sh.pad_label = label;
                changed = true;
            }
            if poll.joy_ids.is_some() && sh.joy_ids != poll.joy_ids {
                sh.joy_ids = poll.joy_ids;
                changed = true;
            }
            sh.poll_max = sh.poll_max.max(took);
            let now = Instant::now();
            changed |= worker.step(&mut sh, scan, &inputs, now);
            (changed, sh.next_wait(now), sh.local_input)
        };
        if changed {
            notifier.notify();
        }
        if local {
            // 眠る長さがタイマーの粗さに左右されないよう、こちらは普通に眠る
            // (途中で起こされなくても、数ミリ秒後には次の読み取りが来る)
            thread::sleep(wait);
        } else {
            thread::park_timeout(wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::mapping::{PadSnapshot, Target};
    use crate::msg::ConsoleMsg;
    use crate::procon::{Kind, LEFT_CAL, RIGHT_CAL};

    fn keys(list: &[u16]) -> Inputs {
        Inputs {
            keys: list.iter().copied().collect(),
            ..Inputs::default()
        }
    }

    fn button(name: &str) -> Buttons {
        Buttons::lookup(name, Kind::Pro).unwrap()
    }

    /// 本体に届いたメッセージを読みやすい文字列にする。
    fn drain(rx: &mpsc::Receiver<Msg>) -> Vec<String> {
        rx.try_iter()
            .map(|m| match m {
                Msg::Console(ConsoleMsg::SetButtons(b)) => {
                    format!("buttons {}", b.pressed_names().join("+"))
                }
                Msg::Console(ConsoleMsg::Stick { right, x, y }) => {
                    format!("stick {} {x} {y}", if right { 'r' } else { 'l' })
                }
                _ => "other".to_string(),
            })
            .collect()
    }

    fn step(worker: &mut Worker, sh: &mut Shared, inputs: &Inputs) {
        let scan = Scan::plan(sh);
        worker.step(sh, &scan, inputs, Instant::now());
    }

    #[test]
    fn sends_only_changes_and_resends_on_new_connection() {
        let mut sh = Shared::new(Mapping::default_for(Kind::Pro, false));
        let mut worker = Worker::default();
        // 接続していない間も画面には状態を出す
        step(&mut worker, &mut sh, &keys(&[0x4C]));
        assert_eq!(sh.state.buttons, button("a"));
        assert_eq!(sh.active, vec![Source::Key(0x4C)]);

        let (tx, rx) = mpsc::channel();
        sh.engine = Some(tx);
        step(&mut worker, &mut sh, &keys(&[0x4C]));
        // 最初はボタンと両方のスティックを送る
        let (lx, ly) = LEFT_CAL.raw(0.0, 0.0);
        let (rx_, ry) = RIGHT_CAL.raw(0.0, 0.0);
        assert_eq!(
            drain(&rx),
            [
                "buttons a".to_string(),
                format!("stick l {lx} {ly}"),
                format!("stick r {rx_} {ry}")
            ]
        );
        step(&mut worker, &mut sh, &keys(&[0x4C]));
        assert!(drain(&rx).is_empty());
        step(&mut worker, &mut sh, &keys(&[]));
        assert_eq!(drain(&rx), ["buttons "]);

        // つなぎ直したら、変化が無くても全部送り直す
        sh.engine_gen += 1;
        step(&mut worker, &mut sh, &keys(&[]));
        assert_eq!(drain(&rx).len(), 3);

        // 本体が止まったら送るのをやめる
        drop(rx);
        step(&mut worker, &mut sh, &keys(&[0x4C]));
        assert!(sh.engine.is_none());
        assert_eq!(sh.state.buttons, button("a"));
    }

    #[test]
    fn capture_takes_the_next_press_of_the_right_device() {
        let mut sh = Shared::new(Mapping::default_for(Kind::Pro, false));
        let mut worker = Worker::default();
        let (tx, rx) = mpsc::channel();
        sh.engine = Some(tx);

        // 割り当てに使っていない Z を押したまま、割り当て待ちにする。
        // 割り当て待ちの前に読んだ入力には Z が入っていない
        const Z: u16 = 0x5A;
        let before = Scan::plan(&sh);
        assert!(!before.keys.contains(&Z));
        sh.capture = Some(Capture::Keyboard);
        worker.step(&mut sh, &before, &keys(&[]), Instant::now());
        assert_eq!(sh.capture, Some(Capture::Keyboard));
        let scan = Scan::plan(&sh);
        assert!(scan.keys.contains(&Z) && scan.keys.contains(&VK_ESCAPE));
        assert!(
            scan.keys.contains(&0x10) && !scan.keys.contains(&0xA0),
            "Shift は左右共通の方だけ読む"
        );
        // 最初から押されていた Z は「新しく押された」と見なさない
        step(&mut worker, &mut sh, &keys(&[Z]));
        assert_eq!((sh.capture, sh.captured), (Some(Capture::Keyboard), None));
        // ゲームパッドのボタンはキーボードの割り当てには使わない
        let with_pad = |list: &[u16], buttons: u16| Inputs {
            pad: Some(PadSnapshot {
                buttons,
                ..PadSnapshot::default()
            }),
            ..keys(list)
        };
        step(&mut worker, &mut sh, &with_pad(&[Z], 0));
        step(&mut worker, &mut sh, &with_pad(&[Z], 0x1000));
        assert_eq!((sh.capture, sh.captured), (Some(Capture::Keyboard), None));
        // 割り当て待ちの間は、割り当て済みのキー (L = A) を押しても Switch へは送らない
        let _ = drain(&rx);
        step(&mut worker, &mut sh, &with_pad(&[Z, 0x4C], 0x1000));
        assert_eq!(sh.captured, Some(Captured::Source(Source::Key(0x4C))));
        assert_eq!(sh.capture, None);
        assert_eq!(sh.state, PadState::default());
        assert!(drain(&rx).is_empty());

        // 画面側が割り当てを変えたあとも、そのキーを離すまでは送らない
        sh.captured = None;
        sh.mapping
            .assign(Source::Key(0x4C), Target::Button(button("b")));
        step(&mut worker, &mut sh, &keys(&[0x4C]));
        assert_eq!(sh.state, PadState::default());
        step(&mut worker, &mut sh, &keys(&[]));
        step(&mut worker, &mut sh, &keys(&[0x4C]));
        assert_eq!(sh.state.buttons, button("b"));
        assert_eq!(drain(&rx), ["buttons b"]);
    }

    #[test]
    fn capture_for_gamepad_and_cancel() {
        let mut sh = Shared::new(Mapping::default_for(Kind::Pro, false));
        let mut worker = Worker::default();
        sh.capture = Some(Capture::Pad);
        let idle = Inputs {
            pad: Some(PadSnapshot::default()),
            ..Inputs::default()
        };
        step(&mut worker, &mut sh, &idle);
        // キーボードのキーはゲームパッドの割り当てには使わない
        step(
            &mut worker,
            &mut sh,
            &Inputs {
                keys: [0x41].into_iter().collect(),
                ..idle.clone()
            },
        );
        assert_eq!(sh.captured, None);
        let pressed = Inputs {
            pad: Some(PadSnapshot {
                triggers: [0.0, 1.0],
                ..PadSnapshot::default()
            }),
            ..Inputs::default()
        };
        step(&mut worker, &mut sh, &pressed);
        assert_eq!(
            sh.captured,
            Some(Captured::Source(Source::PadTrigger { right: true }))
        );

        // Esc で取り消し
        sh.captured = None;
        sh.capture = Some(Capture::Pad);
        step(&mut worker, &mut sh, &idle);
        step(
            &mut worker,
            &mut sh,
            &Inputs {
                keys: [VK_ESCAPE].into_iter().collect(),
                ..idle.clone()
            },
        );
        assert_eq!((sh.capture, sh.captured), (None, Some(Captured::Cancelled)));
    }

    #[test]
    fn table_follows_the_connected_pad() {
        let mut sh = Shared::new(Mapping::default_for(Kind::Pro, false));
        let mut worker = Worker::default();
        // 何もつながっていない間は Xbox 系の割り当てを出す
        step(&mut worker, &mut sh, &keys(&[0x4C]));
        assert_eq!(sh.pad_class, Class::Pad);

        // DualSense だけをつないだら、その割り当てに切り替わる。既定の割り当てで ○ が A になる
        let joy = |buttons: u32| Inputs {
            joy: Some(JoySnapshot {
                buttons,
                ..JoySnapshot::default()
            }),
            ..Inputs::default()
        };
        step(&mut worker, &mut sh, &joy(0));
        assert_eq!(sh.pad_class, Class::Joy);
        step(&mut worker, &mut sh, &joy(1 << 2));
        assert_eq!(sh.state.buttons, button("a"));
        assert_eq!(sh.active, vec![Source::JoyButton(3)]);

        // 抜いても表はそのまま
        step(&mut worker, &mut sh, &keys(&[]));
        assert_eq!(sh.pad_class, Class::Joy);

        // Xbox 系パッドも一緒につながっているときは、最後に操作した方
        let both = |pad_buttons: u16, joy_buttons: u32| Inputs {
            pad: Some(PadSnapshot {
                buttons: pad_buttons,
                ..PadSnapshot::default()
            }),
            ..joy(joy_buttons)
        };
        step(&mut worker, &mut sh, &both(0, 0));
        assert_eq!(sh.pad_class, Class::Joy);
        step(&mut worker, &mut sh, &both(0x2000, 0));
        assert_eq!(sh.pad_class, Class::Pad);
        // 押しっぱなしでは切り替わらない
        step(&mut worker, &mut sh, &both(0x2000, 0));
        step(&mut worker, &mut sh, &both(0, 0));
        assert_eq!(sh.pad_class, Class::Pad);
        step(&mut worker, &mut sh, &both(0, 1));
        assert_eq!(sh.pad_class, Class::Joy);
        // 位置が同じボタン (Xbox 系の B と DualSense の ○) は、どちらも A
        step(&mut worker, &mut sh, &both(0x2000, 1 << 2));
        assert_eq!(sh.state.buttons, button("a"));

        // Xbox 系パッドだけになったら、その割り当てに戻る
        step(
            &mut worker,
            &mut sh,
            &Inputs {
                pad: Some(PadSnapshot::default()),
                ..Inputs::default()
            },
        );
        assert_eq!(sh.pad_class, Class::Pad);
    }

    #[test]
    fn taps_from_the_screen_are_held_until_they_expire() {
        let mut sh = Shared::new(Mapping::default_for(Kind::Pro, false));
        let mut worker = Worker::default();
        let now = Instant::now();
        sh.taps
            .push((button("l"), now + Duration::from_millis(100)));
        sh.taps
            .push((button("r"), now + Duration::from_millis(100)));
        let scan = Scan::plan(&sh);
        worker.step(&mut sh, &scan, &keys(&[0x4C]), now);
        let mut want = button("a");
        want.insert(button("l"));
        want.insert(button("r"));
        assert_eq!(sh.state.buttons, want);
        worker.step(&mut sh, &scan, &keys(&[]), now + Duration::from_millis(150));
        assert_eq!(sh.state.buttons, Buttons::default());
        assert!(sh.taps.is_empty());
    }

    #[test]
    fn remote_input_is_layered_over_local_input() {
        let mut sh = Shared::new(Mapping::default_for(Kind::Pro, false));
        let mut worker = Worker::default();
        let (tx, rx) = mpsc::channel();
        sh.engine = Some(tx);
        // 手元で A (L キー) を押しながら、API から B を押す
        sh.remote.buttons = button("b");
        step(&mut worker, &mut sh, &keys(&[0x4C]));
        let mut want = button("a");
        want.insert(button("b"));
        assert_eq!(sh.state.buttons, want);
        // 順番はボタンの表の並び (B が先)
        assert_eq!(drain(&rx)[0], "buttons b+a");

        // スティックは大きく倒している方。手元の W (左スティック上) より API の右いっぱいが弱ければ手元が勝つ
        sh.remote.left = (0.5, 0.0);
        step(&mut worker, &mut sh, &keys(&[0x57]));
        assert_eq!(sh.state.left, (0.0, 1.0));
        sh.remote.left = (1.0, 0.0);
        sh.remote.right = (0.0, -0.25);
        step(&mut worker, &mut sh, &keys(&[]));
        assert_eq!(sh.state.left, (1.0, 0.0));
        assert_eq!(sh.state.right, (0.0, -0.25));
        assert_eq!(sh.state.buttons, button("b"));

        // 割り当てる入力を待っている間も、API からの入力は送り続ける
        sh.capture = Some(Capture::Keyboard);
        step(&mut worker, &mut sh, &keys(&[]));
        step(&mut worker, &mut sh, &keys(&[0x4C]));
        assert_eq!(sh.state.buttons, button("b"));

        // 離すと元に戻る
        sh.remote = Remote::default();
        step(&mut worker, &mut sh, &keys(&[]));
        assert_eq!(sh.state, PadState::default());
    }

    #[test]
    fn capture_any_takes_whichever_device_is_pressed_first() {
        let mut sh = Shared::new(Mapping::default_for(Kind::Pro, false));
        let mut worker = Worker::default();
        let idle = Inputs {
            pad: Some(PadSnapshot::default()),
            ..Inputs::default()
        };
        sh.capture = Some(Capture::Any);
        assert!(Scan::plan(&sh).keys.contains(&0x5A), "キーも全部読む");
        step(&mut worker, &mut sh, &idle);
        step(
            &mut worker,
            &mut sh,
            &Inputs {
                pad: Some(PadSnapshot {
                    buttons: 0x1000,
                    ..PadSnapshot::default()
                }),
                ..Inputs::default()
            },
        );
        assert_eq!(
            sh.captured,
            Some(Captured::Source(Source::PadButton(0x1000)))
        );

        sh.captured = None;
        sh.capture = Some(Capture::Any);
        step(&mut worker, &mut sh, &idle);
        step(
            &mut worker,
            &mut sh,
            &Inputs {
                keys: [0x5A].into_iter().collect(),
                ..idle.clone()
            },
        );
        assert_eq!(sh.captured, Some(Captured::Source(Source::Key(0x5A))));
    }

    #[test]
    fn reports_only_visible_changes_and_waits_less_while_connected() {
        let mut sh = Shared::new(Mapping::default_for(Kind::Pro, false));
        let mut worker = Worker::default();
        let scan = Scan::plan(&sh);
        let now = Instant::now();
        // 何も変わらなければ、画面を描き直す必要は無い
        assert!(!worker.step(&mut sh, &scan, &keys(&[]), now));
        assert!(worker.step(&mut sh, &scan, &keys(&[0x4C]), now));
        assert!(!worker.step(&mut sh, &scan, &keys(&[0x4C]), now));
        assert!(worker.step(&mut sh, &scan, &keys(&[]), now));
        sh.remote.buttons = button("x");
        assert!(worker.step(&mut sh, &scan, &keys(&[]), now));
        assert!(!worker.step(&mut sh, &scan, &keys(&[]), now));

        // つながっていない間はゆっくり、つながっている間と割り当て待ちの間は細かく読む
        assert_eq!(sh.next_wait(now), IDLE_INTERVAL);
        let (tx, _rx) = mpsc::channel();
        sh.engine = Some(tx);
        assert_eq!(sh.next_wait(now), INTERVAL);
        sh.engine = None;
        sh.capture = Some(Capture::Pad);
        assert_eq!(sh.next_wait(now), INTERVAL);
        sh.capture = None;
        // 画面のボタンから押したボタンを離す時刻が近ければ、そこで起きる
        sh.taps.push((button("a"), now + Duration::from_millis(3)));
        assert_eq!(sh.next_wait(now), Duration::from_millis(3));
        sh.taps.clear();
        // キーボードもゲームパッドも読まないときは、起こされるまでほぼ眠る
        sh.local_input = false;
        assert_eq!(sh.next_wait(now), REMOTE_INTERVAL);
    }
}
