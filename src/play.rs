//! キーボードとゲームパッドの入力をそのまま Switch へ送る「操作モード」と、
//! 入力の名前を確かめるモード、押して選ぶ対話式の割り当て。
//!
//! 画面表示と状態の計算はどの OS でも動く。実際のキー取得だけが Windows のコンソール API に依存する。

use std::collections::HashSet;
use std::io::Write;
use std::sync::mpsc::Sender;

use crate::gamepad::Gamepads;
use crate::mapping::{Inputs, Mapping, PadState, PressDetector, Target};
use crate::msg::{ConsoleMsg, Msg};
use crate::procon::{Kind, LEFT_CAL, RIGHT_CAL};

/// 入力を読む間隔 (ミリ秒)。レポート周期 (15ms) より十分短くする。
const POLL_MS: u32 = 4;

pub struct Poll {
    /// Esc が押された
    pub escape: bool,
    /// これ以上入力を読めない
    pub closed: bool,
}

/// キーボードとゲームパッドの状態を読む口。
pub trait InputSource {
    /// 最大 wait_ms ミリ秒待ってから、今の入力の状態を inputs に反映する。
    fn poll(&mut self, inputs: &mut Inputs, want_joy: bool, wait_ms: u32) -> Poll;
    /// 使っているゲームパッドの説明。
    fn pad_label(&self) -> Option<String>;
}

/// 実機の入力: コンソールのキーイベントと、PC につないだゲームパッド。
struct LiveInput {
    keys: KeyReader,
    pads: Gamepads,
}

impl LiveInput {
    /// 標準入力がコンソールでなければ None。
    fn open() -> Option<LiveInput> {
        Some(LiveInput {
            keys: KeyReader::open()?,
            pads: Gamepads::new(),
        })
    }
}

impl InputSource for LiveInput {
    fn poll(&mut self, inputs: &mut Inputs, want_joy: bool, wait_ms: u32) -> Poll {
        let p = self.keys.poll(&mut inputs.keys, wait_ms);
        let pads = self.pads.poll(want_joy);
        inputs.pad = pads.pad;
        inputs.joy = pads.joy;
        p
    }

    fn pad_label(&self) -> Option<String> {
        self.pads.label()
    }
}

#[cfg(windows)]
const NO_CONSOLE: &str =
    "このモードはコンソール (コマンドプロンプトや PowerShell) から直接起動したときだけ使えます";
#[cfg(not(windows))]
const NO_CONSOLE: &str = "このモードは Windows でのみ使えます";

/// ゲームパッドの抜き差しを画面に知らせる。
#[derive(Default)]
struct PadNotice {
    shown: Option<Option<String>>,
}

impl PadNotice {
    fn update(&mut self, src: &dyn InputSource, out: &mut dyn Write) {
        let label = src.pad_label();
        if self.shown.as_ref() == Some(&label) {
            return;
        }
        let _ = match (&label, &self.shown) {
            (Some(l), _) => writeln!(out, "ゲームパッド: {l} を使います"),
            (None, None) => writeln!(out, "ゲームパッド: 見つかりません (つなぐと自動で使います)"),
            (None, Some(_)) => writeln!(out, "ゲームパッドが外れました"),
        };
        self.shown = Some(label);
    }
}

/// 状態の変化分だけメインループへ送る。送れなかったら false。
pub fn send_state(tx: &Sender<Msg>, kind: Kind, prev: Option<PadState>, now: PadState) -> bool {
    let send = |m: ConsoleMsg| tx.send(Msg::Console(m)).is_ok();
    if prev.map(|p| p.buttons) != Some(now.buttons) && !send(ConsoleMsg::SetButtons(now.buttons)) {
        return false;
    }
    if kind.has_left_stick() && prev.map(|p| p.left) != Some(now.left) {
        let (x, y) = LEFT_CAL.raw(now.left.0, now.left.1);
        if !send(ConsoleMsg::Stick { right: false, x, y }) {
            return false;
        }
    }
    if kind.has_right_stick() && prev.map(|p| p.right) != Some(now.right) {
        let (x, y) = RIGHT_CAL.raw(now.right.0, now.right.1);
        if !send(ConsoleMsg::Stick { right: true, x, y }) {
            return false;
        }
    }
    true
}

fn play_loop(
    map: &Mapping,
    kind: Kind,
    tx: &Sender<Msg>,
    src: &mut dyn InputSource,
    out: &mut dyn Write,
) -> bool {
    let _ = writeln!(
        out,
        "操作モード ({}): キーボードとゲームパッドの入力をそのまま Switch へ送ります。Esc でコマンド入力に戻ります (Ctrl+C で終了)",
        kind.device_name()
    );
    let _ = writeln!(out, "{}", map.describe());
    let mut notice = PadNotice::default();
    let mut inputs = Inputs::default();
    let mut prev: Option<PadState> = None;
    loop {
        let p = src.poll(&mut inputs, map.uses_joy(), POLL_MS);
        if p.escape || p.closed {
            break;
        }
        notice.update(src, out);
        let now = map.state(&inputs);
        if prev != Some(now) {
            if !send_state(tx, kind, prev, now) {
                return false;
            }
            prev = Some(now);
        }
    }
    // 全部離してからコマンド入力へ戻る
    if !send_state(tx, kind, prev, PadState::default()) {
        return false;
    }
    let _ = writeln!(out, "コマンド入力に戻りました");
    true
}

fn monitor_loop(map: &Mapping, src: &mut dyn InputSource, out: &mut dyn Write) {
    let _ = writeln!(
        out,
        "キーやゲームパッドのボタン・スティックを動かすと、割り当てファイルに書く名前を表示します (Esc で終了)"
    );
    let mut notice = PadNotice::default();
    let mut inputs = Inputs::default();
    let mut detector = PressDetector::default();
    loop {
        let p = src.poll(&mut inputs, true, POLL_MS);
        if p.escape || p.closed {
            break;
        }
        notice.update(src, out);
        for s in detector.update(&inputs, map.deadzone) {
            let targets: Vec<String> = map.targets_of(s).iter().map(Target::name).collect();
            let _ = if targets.is_empty() {
                writeln!(out, "  {s:<20} (割り当てなし)")
            } else {
                writeln!(out, "  {s:<20} = {}", targets.join(" "))
            };
        }
    }
}

/// 操作ごとに入力を 1 つ押してもらい、割り当てを置き換える。1 つでも変えたら true。
fn assign_loop(
    map: &mut Mapping,
    targets: &[Target],
    src: &mut dyn InputSource,
    out: &mut dyn Write,
) -> bool {
    let _ = writeln!(
        out,
        "操作ごとに、割り当てたいキーかゲームパッドのボタン・スティックを 1 つ入力してください (Esc: 変えずに次へ)"
    );
    let mut notice = PadNotice::default();
    let mut inputs = Inputs::default();
    let mut detector = PressDetector::default();
    let mut changed = false;
    // パッドの検出結果を先に表示し、最初から倒れている軸を基準として覚える
    let first = src.poll(&mut inputs, true, POLL_MS);
    if first.closed {
        return false;
    }
    notice.update(src, out);
    detector.update(&inputs, map.deadzone);
    for &target in targets {
        let current: Vec<String> = map
            .sources_of(target)
            .iter()
            .map(|s| s.to_string())
            .collect();
        let current = if current.is_empty() {
            "なし".to_string()
        } else {
            current.join(" ")
        };
        let _ = write!(out, "  {:<13} (今: {current}) → ", target.name());
        let _ = out.flush();
        loop {
            let p = src.poll(&mut inputs, true, POLL_MS);
            if p.closed {
                let _ = writeln!(out);
                return changed;
            }
            if p.escape {
                let _ = writeln!(out, "変更なし");
                break;
            }
            if let Some(&s) = detector.update(&inputs, map.deadzone).first() {
                map.assign(s, target);
                changed = true;
                let _ = writeln!(out, "{s}");
                break;
            }
        }
    }
    changed
}

/// 操作モードに入り、Esc が押されるまで入力をコントローラーへ反映する。
/// メインループへ送れなくなったら false を返す。
pub fn play(map: &Mapping, kind: Kind, tx: &Sender<Msg>) -> bool {
    let mut out = std::io::stdout();
    match LiveInput::open() {
        Some(mut src) => play_loop(map, kind, tx, &mut src, &mut out),
        None => {
            println!("{NO_CONSOLE}");
            true
        }
    }
}

/// 押した入力の名前を表示し続ける (Esc まで)。
pub fn monitor(map: &Mapping) {
    let mut out = std::io::stdout();
    match LiveInput::open() {
        Some(mut src) => monitor_loop(map, &mut src, &mut out),
        None => {
            // キーは読めなくても、ゲームパッドが見つかるかどうかは伝える
            let mut pads = Gamepads::new();
            pads.poll(true);
            match pads.label() {
                Some(l) => println!("ゲームパッド: {l}"),
                None => println!("ゲームパッド: 見つかりません"),
            }
            println!("{NO_CONSOLE}");
        }
    }
}

/// 対話式の割り当て。1 つでも変えたら true。
pub fn assign(map: &mut Mapping, targets: &[Target]) -> bool {
    let mut out = std::io::stdout();
    match LiveInput::open() {
        Some(mut src) => assign_loop(map, targets, &mut src, &mut out),
        None => {
            println!("{NO_CONSOLE}");
            false
        }
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    pub const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    pub const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
    pub const ENABLE_EXTENDED_FLAGS: u32 = 0x0080;
    pub const KEY_EVENT: u16 = 0x0001;
    pub const FOCUS_EVENT: u16 = 0x0010;
    pub const WAIT_OBJECT_0: u32 = 0;
    pub const WAIT_FAILED: u32 = 0xFFFF_FFFF;

    /// KEY_EVENT_RECORD。FOCUS_EVENT_RECORD の bSetFocus も先頭の BOOL と同じ位置にある。
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct KeyEventRecord {
        pub key_down: i32,
        pub repeat_count: u16,
        pub virtual_key_code: u16,
        pub virtual_scan_code: u16,
        pub unicode_char: u16,
        pub control_key_state: u32,
    }

    /// INPUT_RECORD (20 バイト)。共用体は一番大きい KEY_EVENT_RECORD で代表させる。
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct InputRecord {
        pub event_type: u16,
        pub event: KeyEventRecord,
    }

    const _: () = assert!(std::mem::size_of::<InputRecord>() == 20);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetStdHandle(std_handle: u32) -> *mut c_void;
        pub fn GetConsoleMode(handle: *mut c_void, mode: *mut u32) -> i32;
        pub fn SetConsoleMode(handle: *mut c_void, mode: u32) -> i32;
        pub fn ReadConsoleInputW(
            handle: *mut c_void,
            buffer: *mut InputRecord,
            length: u32,
            read: *mut u32,
        ) -> i32;
        pub fn FlushConsoleInputBuffer(handle: *mut c_void) -> i32;
        pub fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        pub fn GetAsyncKeyState(virtual_key: i32) -> i16;
    }

    /// そのキーが今、実際に押されているか。
    pub fn key_down(vk: u16) -> bool {
        (unsafe { GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
    }
}

/// 切り替える前のコンソールの入力モード (ハンドル, モード)。
/// 操作モードの途中で終了しても元に戻せるように覚えておく。
#[cfg(windows)]
static SAVED_MODE: std::sync::Mutex<Option<(usize, u32)>> = std::sync::Mutex::new(None);

/// 操作モードの途中で終了するとき、コンソールの入力モードを元に戻す。
pub fn restore_console() {
    #[cfg(windows)]
    if let Some((handle, mode)) = SAVED_MODE.lock().unwrap().take() {
        unsafe {
            win::SetConsoleMode(handle as *mut std::ffi::c_void, mode);
        }
    }
}

/// コンソールからキーの押し下げ・離しを 1 つずつ受け取る。
#[cfg(windows)]
struct KeyReader {
    handle: *mut std::ffi::c_void,
    old_mode: u32,
    /// 一度離されるまで無視するキー
    ignore: HashSet<u16>,
    /// 実際のキー状態 (GetAsyncKeyState) でも確かめるか
    check_physical: bool,
    /// 押されているキーのうち、実際のキー状態でも「押されている」と確認できたもの
    seen_down: HashSet<u16>,
    ime_hint_shown: bool,
}

#[cfg(windows)]
impl KeyReader {
    fn open() -> Option<KeyReader> {
        let handle = unsafe { win::GetStdHandle(win::STD_INPUT_HANDLE) };
        KeyReader::with_handle(handle, true)
    }

    fn with_handle(handle: *mut std::ffi::c_void, check_physical: bool) -> Option<KeyReader> {
        use crate::mapping::VK_ESCAPE;

        let mut old_mode = 0u32;
        if unsafe { win::GetConsoleMode(handle, &mut old_mode) } == 0 {
            return None;
        }
        *SAVED_MODE.lock().unwrap() = Some((handle as usize, old_mode));
        // 行入力・エコー・簡易編集・VT 入力を切り、キーの押し下げと離しを 1 つずつ受け取る。
        // Ctrl+C はそのまま効くようにしておく。
        unsafe {
            win::SetConsoleMode(
                handle,
                win::ENABLE_PROCESSED_INPUT | win::ENABLE_EXTENDED_FLAGS,
            );
            win::FlushConsoleInputBuffer(handle);
        }
        // モードに入った時点で押されているキー (コマンドを確定した Enter など) は、
        // 一度離されるまで入力として扱わない
        let mut ignore = HashSet::new();
        if check_physical {
            ignore.extend((1..=0xFEu16).filter(|vk| win::key_down(*vk)));
            ignore.remove(&VK_ESCAPE);
        }
        Some(KeyReader {
            handle,
            old_mode,
            ignore,
            check_physical,
            seen_down: HashSet::new(),
            ime_hint_shown: false,
        })
    }

    fn poll(&mut self, keys: &mut HashSet<u16>, wait_ms: u32) -> Poll {
        use crate::mapping::{VK_ESCAPE, VK_PROCESSKEY};
        use win::*;

        let mut poll = Poll {
            escape: false,
            closed: false,
        };
        match unsafe { WaitForSingleObject(self.handle, wait_ms) } {
            WAIT_OBJECT_0 => {
                let mut records = [InputRecord::default(); 32];
                let mut n = 0u32;
                if unsafe { ReadConsoleInputW(self.handle, records.as_mut_ptr(), 32, &mut n) } == 0
                {
                    poll.closed = true;
                    return poll;
                }
                for r in &records[..n as usize] {
                    match r.event_type {
                        KEY_EVENT => {
                            let vk = r.event.virtual_key_code;
                            if r.event.key_down == 0 {
                                keys.remove(&vk);
                                self.ignore.remove(&vk);
                            } else if self.ignore.contains(&vk) {
                                // 押しっぱなしによる自動連打
                            } else if vk == VK_ESCAPE {
                                poll.escape = true;
                                // 押しっぱなしで次の Esc としても扱われないようにする
                                self.ignore.insert(vk);
                            } else if vk == VK_PROCESSKEY {
                                if !self.ime_hint_shown {
                                    self.ime_hint_shown = true;
                                    println!(
                                        "日本語入力 (IME) がオンのようです。キーが効かないときは半角英数に切り替えてください"
                                    );
                                }
                            } else if vk != 0 {
                                keys.insert(vk);
                            }
                        }
                        // ウィンドウが非アクティブになったら全部離す
                        FOCUS_EVENT if r.event.key_down == 0 => keys.clear(),
                        _ => {}
                    }
                }
            }
            WAIT_FAILED => {
                poll.closed = true;
                return poll;
            }
            _ => {}
        }
        if self.check_physical {
            // 離したイベントを取りこぼしても押しっぱなしにならないよう、実際のキー状態でも確かめる。
            // 実際の状態を読めない環境やキーでは逆にすぐ離れてしまうので、
            // 一度「押されている」と確認できたキーだけを対象にする。
            let seen = &mut self.seen_down;
            keys.retain(|vk| {
                if key_down(*vk) {
                    seen.insert(*vk);
                    true
                } else {
                    !seen.contains(vk)
                }
            });
            seen.retain(|vk| keys.contains(vk));
            self.ignore.retain(|vk| key_down(*vk));
        }
        poll
    }
}

#[cfg(windows)]
impl Drop for KeyReader {
    fn drop(&mut self) {
        unsafe {
            win::SetConsoleMode(self.handle, self.old_mode);
            win::FlushConsoleInputBuffer(self.handle);
        }
        SAVED_MODE.lock().unwrap().take();
    }
}

/// キーの離しを取得する手段を Windows のコンソール API に頼っているため、他の OS では開けない。
#[cfg(not(windows))]
struct KeyReader;

#[cfg(not(windows))]
impl KeyReader {
    fn open() -> Option<KeyReader> {
        None
    }

    fn poll(&mut self, _keys: &mut HashSet<u16>, _wait_ms: u32) -> Poll {
        Poll {
            escape: false,
            closed: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::mpsc;

    use super::*;
    use crate::mapping::{PadSnapshot, Source};

    /// 台本どおりの入力を返す。台本が尽きたら「読めない」を返す。
    struct Script {
        steps: VecDeque<Step>,
        pad: Option<PadSnapshot>,
    }

    enum Step {
        Down(&'static str),
        Up(&'static str),
        Pad(Option<PadSnapshot>),
        Escape,
        Idle,
    }

    fn vk(name: &str) -> u16 {
        match Source::parse(name).unwrap() {
            Source::Key(vk) => vk,
            other => panic!("キーではない: {other}"),
        }
    }

    impl Script {
        fn new(steps: Vec<Step>) -> Script {
            Script {
                steps: steps.into(),
                pad: None,
            }
        }
    }

    impl InputSource for Script {
        fn poll(&mut self, inputs: &mut Inputs, _want_joy: bool, _wait_ms: u32) -> Poll {
            let mut poll = Poll {
                escape: false,
                closed: false,
            };
            match self.steps.pop_front() {
                Some(Step::Down(k)) => {
                    inputs.keys.insert(vk(k));
                }
                Some(Step::Up(k)) => {
                    inputs.keys.remove(&vk(k));
                }
                Some(Step::Pad(p)) => self.pad = p,
                Some(Step::Escape) => poll.escape = true,
                Some(Step::Idle) => {}
                None => poll.closed = true,
            }
            inputs.pad = self.pad;
            poll
        }

        fn pad_label(&self) -> Option<String> {
            self.pad.map(|_| "テスト用パッド".to_string())
        }
    }

    fn pad_with(buttons: &[&str], left: (f32, f32)) -> Option<PadSnapshot> {
        let mut bits = 0;
        for b in buttons {
            match Source::parse(&format!("pad:{b}")).unwrap() {
                Source::PadButton(m) => bits |= m,
                other => panic!("ボタンではない: {other}"),
            }
        }
        Some(PadSnapshot {
            buttons: bits,
            sticks: [left, (0.0, 0.0)],
            ..PadSnapshot::default()
        })
    }

    /// 送られたメッセージを、ボタン名とスティック位置の文字列にする。
    fn drain(rx: &mpsc::Receiver<Msg>) -> Vec<String> {
        rx.try_iter()
            .map(|m| match m {
                Msg::Console(ConsoleMsg::SetButtons(b)) => {
                    format!("buttons [{}]", b.pressed_names().join(" "))
                }
                Msg::Console(ConsoleMsg::Stick { right, x, y }) => {
                    let cal = if right { RIGHT_CAL } else { LEFT_CAL };
                    let dx = x as i32 - cal.center.0 as i32;
                    let dy = y as i32 - cal.center.1 as i32;
                    format!(
                        "{} ({}, {})",
                        if right { "rstick" } else { "lstick" },
                        dx.signum(),
                        dy.signum()
                    )
                }
                _ => "other".to_string(),
            })
            .collect()
    }

    #[test]
    fn play_sends_changes_and_releases_on_exit() {
        let map = Mapping::default_for(Kind::Pro, false);
        let (tx, rx) = mpsc::channel();
        let mut src = Script::new(vec![
            Step::Idle,
            Step::Down("w"),
            Step::Down("l"),
            Step::Idle,
            Step::Pad(pad_with(&["rb"], (0.0, 0.0))),
            Step::Up("w"),
            Step::Pad(pad_with(&[], (-1.0, 0.0))),
            Step::Pad(None),
            Step::Escape,
            Step::Down("k"),
        ]);
        let mut out = Vec::new();
        assert!(play_loop(&map, Kind::Pro, &tx, &mut src, &mut out));
        assert_eq!(
            drain(&rx),
            [
                // 最初に中立の状態を送る
                "buttons []",
                "lstick (0, 0)",
                "rstick (0, 0)",
                // W, L
                "lstick (0, 1)",
                "buttons [a]",
                // パッドの RB が加わる
                "buttons [a r]",
                // W を離す
                "lstick (0, 0)",
                // パッドのスティックを左へ、RB を離す
                "buttons [a]",
                "lstick (-1, 0)",
                // パッドが外れる
                "lstick (0, 0)",
                // Esc: 押していた L も離して戻る
                "buttons []",
            ]
        );
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("操作モード (Pro Controller)"));
        assert!(text.contains("w = lstick-up"));
        assert!(text.contains("ゲームパッド: 見つかりません"));
        assert!(text.contains("ゲームパッド: テスト用パッド を使います"));
        assert!(text.contains("ゲームパッドが外れました"));
        assert!(text.ends_with("コマンド入力に戻りました\n"));
        // Esc の後の入力は読まれていない
        assert_eq!(src.steps.len(), 1);
    }

    #[test]
    fn play_skips_missing_stick_and_stops_when_main_loop_is_gone() {
        // Joy-Con (L) には右スティックが無いので、その位置は送らない
        let map = Mapping::default_for(Kind::JoyConL, true);
        let (tx, rx) = mpsc::channel();
        let mut src = Script::new(vec![Step::Down("w"), Step::Down("q")]);
        assert!(play_loop(
            &map,
            Kind::JoyConL,
            &tx,
            &mut src,
            &mut Vec::new()
        ));
        assert_eq!(
            drain(&rx),
            [
                // 最初の状態から W が押されている。横持ちなので W は本体の「右」
                "buttons []",
                "lstick (1, 0)",
                "buttons [sl]",
                // 入力が閉じたら全部離す
                "buttons []",
                "lstick (0, 0)",
            ]
        );
        // メインループが終了していたら false
        drop(rx);
        let mut src = Script::new(vec![Step::Down("w")]);
        assert!(!play_loop(
            &map,
            Kind::JoyConL,
            &tx,
            &mut src,
            &mut Vec::new()
        ));
    }

    #[test]
    fn monitor_names_inputs() {
        let map = Mapping::default_for(Kind::Pro, false);
        let mut src = Script::new(vec![
            Step::Idle,
            Step::Down("w"),
            Step::Down("z"),
            Step::Pad(pad_with(&[], (0.0, 0.0))),
            Step::Pad(pad_with(&["a"], (0.0, 0.0))),
            Step::Pad(pad_with(&["a"], (0.9, 0.0))),
            Step::Escape,
        ]);
        let mut out = Vec::new();
        monitor_loop(&map, &mut src, &mut out);
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().skip(1).map(str::trim).collect();
        assert_eq!(
            lines,
            [
                "ゲームパッド: 見つかりません (つなぐと自動で使います)",
                "w                    = lstick-up",
                "z                    (割り当てなし)",
                "ゲームパッド: テスト用パッド を使います",
                "pad:a                = b",
                "pad:lstick-right     = lstick-right",
            ]
        );
    }

    #[test]
    fn assign_rebinds_by_pressing() {
        let kind = Kind::Pro;
        let mut map = Mapping::default_for(kind, false);
        let targets = [
            Target::parse("a", kind).unwrap(),
            Target::parse("b", kind).unwrap(),
            Target::parse("lstick-up", kind).unwrap(),
            Target::parse("x", kind).unwrap(),
        ];
        let mut src = Script::new(vec![
            // 開始時点でパッドがつながっていて、左スティックが上に倒れている
            Step::Pad(pad_with(&[], (0.0, 1.0))),
            // a ← Z キー
            Step::Down("z"),
            Step::Up("z"),
            // b は変えない
            Step::Escape,
            // lstick-up ← いったん戻して下に倒す (上下反転)
            Step::Pad(pad_with(&[], (0.0, 0.0))),
            Step::Pad(pad_with(&[], (0.0, -1.0))),
            // x ← パッドの A
            Step::Pad(pad_with(&["a"], (0.0, -1.0))),
        ]);
        let mut out = Vec::new();
        assert!(assign_loop(&mut map, &targets, &mut src, &mut out));
        let src_of = |t: &str| -> Vec<String> {
            map.sources_of(Target::parse(t, kind).unwrap())
                .iter()
                .map(|s| s.to_string())
                .collect()
        };
        // キーボード、Xbox 系パッド、それ以外のパッドの割り当ては別々に持つので、
        // 押した入力と同じ種類の割り当てだけが置き換わる
        assert_eq!(src_of("a"), ["pad:b", "joy:button3", "z"]);
        assert_eq!(src_of("b"), ["k", "joy:button2"]);
        assert_eq!(src_of("lstick-up"), ["w", "joy:y-", "pad:lstick-down"]);
        assert_eq!(src_of("x"), ["i", "joy:button4", "pad:a"]);
        // 取られた側の割り当ては外れる
        assert_eq!(src_of("lstick-down"), ["s", "joy:y+"]);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("(今: l pad:b joy:button3) → z\n"), "{text}");
        assert!(
            text.contains("(今: k pad:a joy:button2) → 変更なし\n"),
            "{text}"
        );
        assert!(text.contains("→ pad:lstick-down\n"), "{text}");
        assert!(
            text.contains("(今: i pad:y joy:button4) → pad:a\n"),
            "{text}"
        );

        // 何も押さずに終わったら変更なし
        let mut src = Script::new(vec![Step::Idle, Step::Escape]);
        let before = map.clone();
        assert!(!assign_loop(&mut map, &targets, &mut src, &mut Vec::new()));
        assert_eq!(map, before);
    }

    /// 実際の Windows コンソールにキーイベントを書き込み、KeyReader が読めることを確かめる。
    #[cfg(windows)]
    #[test]
    fn console_key_events() {
        use std::ffi::c_void;

        use super::win::*;
        use crate::mapping::VK_ESCAPE;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AllocConsole() -> i32;
            fn CreateFileW(
                name: *const u16,
                access: u32,
                share: u32,
                security: *mut c_void,
                disposition: u32,
                flags: u32,
                template: *mut c_void,
            ) -> *mut c_void;
            fn WriteConsoleInputW(
                handle: *mut c_void,
                buffer: *const InputRecord,
                length: u32,
                written: *mut u32,
            ) -> i32;
        }

        const GENERIC_READ_WRITE: u32 = 0xC000_0000;
        const FILE_SHARE_READ_WRITE: u32 = 0x0003;
        const OPEN_EXISTING: u32 = 3;

        unsafe {
            // コンソールが無ければ作る (既にあれば失敗するだけ)
            AllocConsole();
        }
        let name: Vec<u16> = "CONIN$".encode_utf16().chain(Some(0)).collect();
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ_WRITE,
                FILE_SHARE_READ_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        // 書き込んだキーは実際には押されていないので、イベントだけで押し下げ・離しが決まる
        let Some(mut reader) = KeyReader::with_handle(handle, true) else {
            eprintln!("コンソールを開けないので console_key_events を省略します");
            return;
        };
        let key = |vk: u16, down: bool| InputRecord {
            event_type: KEY_EVENT,
            event: KeyEventRecord {
                key_down: down as i32,
                repeat_count: 1,
                virtual_key_code: vk,
                ..KeyEventRecord::default()
            },
        };
        let write = |records: &[InputRecord]| {
            let mut n = 0u32;
            let ok = unsafe {
                WriteConsoleInputW(handle, records.as_ptr(), records.len() as u32, &mut n)
            };
            assert!(ok != 0 && n as usize == records.len(), "WriteConsoleInputW");
        };
        let mut keys = HashSet::new();

        // 何も無ければ待ち時間だけ待って戻る
        let p = reader.poll(&mut keys, 10);
        assert!(!p.escape && !p.closed && keys.is_empty());

        // 押し下げ (自動連打を含む) と離し
        write(&[key(0x57, true), key(0x57, true), key(0x41, true)]);
        let p = reader.poll(&mut keys, 1000);
        assert!(!p.escape && !p.closed);
        assert_eq!(keys, HashSet::from([0x57, 0x41]));
        write(&[key(0x57, false)]);
        reader.poll(&mut keys, 1000);
        assert_eq!(keys, HashSet::from([0x41]));

        // Esc は 1 回だけ報告し、離すまで繰り返さない
        write(&[key(VK_ESCAPE, true)]);
        assert!(reader.poll(&mut keys, 1000).escape);
        write(&[key(VK_ESCAPE, false), key(VK_ESCAPE, true)]);
        assert!(reader.poll(&mut keys, 1000).escape);
        assert_eq!(keys, HashSet::from([0x41]));
        // 何もイベントが無い間も、押されたままのキーは保たれる
        reader.poll(&mut keys, 10);
        assert_eq!(keys, HashSet::from([0x41]));
    }
}
