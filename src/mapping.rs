//! 入力 (キーボード・ゲームパッド) から Switch 側の操作への割り当て。
//!
//! ここには OS に依存しない純粋な処理だけを置く。
//! 実際の入力の取得は gamepad.rs (パッド) と play.rs (キーボード) が受け持つ。

use std::collections::HashSet;
use std::fmt;

use crate::procon::{Buttons, Kind};

pub const VK_ESCAPE: u16 = 0x1B;
/// IME が処理中のキーに付く仮想キーコード
#[cfg_attr(not(windows), allow(dead_code))]
pub const VK_PROCESSKEY: u16 = 0xE5;

/// スティックの遊び (倒し量の割合) の既定値
const DEFAULT_DEADZONE: f32 = 0.15;
/// トリガーをボタンとして扱うときのしきい値 (XInput の推奨値 30/255)
const TRIGGER_THRESHOLD: f32 = 0.12;
/// スティックや軸をボタンとして扱うときのしきい値
const AXIS_THRESHOLD: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    pub const ALL: [Dir; 4] = [Dir::Up, Dir::Down, Dir::Left, Dir::Right];

    fn name(self) -> &'static str {
        match self {
            Dir::Up => "up",
            Dir::Down => "down",
            Dir::Left => "left",
            Dir::Right => "right",
        }
    }

    fn parse(s: &str) -> Option<Dir> {
        Dir::ALL.into_iter().find(|d| d.name() == s)
    }

    /// 右・上が正
    fn vector(self) -> (f32, f32) {
        match self {
            Dir::Up => (0.0, 1.0),
            Dir::Down => (0.0, -1.0),
            Dir::Left => (-1.0, 0.0),
            Dir::Right => (1.0, 0.0),
        }
    }

    /// (x, y) のうちこの方向の成分 (0.0 以上)
    fn component(self, x: f32, y: f32) -> f32 {
        let (dx, dy) = self.vector();
        (x * dx + y * dy).max(0.0)
    }
}

/// 割り当て元の入力。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// キーボードのキー (Windows の仮想キーコード)
    Key(u16),
    /// XInput パッドのボタン (XINPUT_GAMEPAD_* のビット)
    PadButton(u16),
    PadTrigger {
        right: bool,
    },
    /// XInput パッドのスティックを倒す方向
    PadStick {
        right: bool,
        dir: Dir,
    },
    /// XInput 非対応パッドのボタン (1 始まり)
    JoyButton(u8),
    /// XInput 非対応パッドの軸 (0..6 = x y z r u v) の片側
    JoyAxis {
        axis: u8,
        positive: bool,
    },
    /// XInput 非対応パッドのハットスイッチ (十字キー)
    JoyPov(Dir),
}

/// 入力の出どころ。割り当ては出どころごとに 1 組ずつ持てる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Keyboard,
    /// XInput 対応のゲームパッド (Xbox 系)
    Pad,
    /// XInput 非対応のゲームパッド (DualSense など)
    Joy,
}

const KEY_NAMES: &[(&str, u16)] = &[
    ("up", 0x26),
    ("down", 0x28),
    ("left", 0x25),
    ("right", 0x27),
    ("space", 0x20),
    ("enter", 0x0D),
    ("backspace", 0x08),
    ("tab", 0x09),
    ("shift", 0x10),
    ("ctrl", 0x11),
    ("alt", 0x12),
    ("home", 0x24),
    ("end", 0x23),
    ("pageup", 0x21),
    ("pagedown", 0x22),
    ("insert", 0x2D),
    ("delete", 0x2E),
    ("capslock", 0x14),
    ("henkan", 0x1C),
    ("muhenkan", 0x1D),
    // 記号キーは配列 (JIS / US) で位置が変わらないものだけ名前を付ける。
    // それ以外は inputs コマンドが表示する vkXX の形で書く。
    (",", 0xBC),
    (".", 0xBE),
    ("-", 0xBD),
    ("/", 0xBF),
];

const PAD_BUTTONS: &[(&str, u16)] = &[
    ("a", 0x1000),
    ("b", 0x2000),
    ("x", 0x4000),
    ("y", 0x8000),
    ("lb", 0x0100),
    ("rb", 0x0200),
    ("back", 0x0020),
    ("start", 0x0010),
    ("ls", 0x0040),
    ("rs", 0x0080),
    ("guide", 0x0400),
    ("dpad-up", 0x0001),
    ("dpad-down", 0x0002),
    ("dpad-left", 0x0004),
    ("dpad-right", 0x0008),
];

const JOY_AXES: [&str; 6] = ["x", "y", "z", "r", "u", "v"];
pub const JOY_BUTTONS: u8 = 32;

/// キー名を Windows の仮想キーコードに変換する。
fn parse_key(name: &str) -> Option<u16> {
    let n = name.to_ascii_lowercase();
    let b = n.as_bytes();
    if b.len() == 1 {
        match b[0] {
            c @ b'a'..=b'z' => return Some((c - b'a') as u16 + 0x41),
            c @ b'0'..=b'9' => return Some((c - b'0') as u16 + 0x30),
            _ => {}
        }
    }
    if let Some(&(_, vk)) = KEY_NAMES.iter().find(|(k, _)| *k == n) {
        return Some(vk);
    }
    match n.as_str() {
        "esc" | "escape" => return Some(VK_ESCAPE),
        "return" => return Some(0x0D),
        "control" => return Some(0x11),
        _ => {}
    }
    if let Some(num) = n.strip_prefix("num").and_then(|s| s.parse::<u16>().ok()) {
        return (num <= 9).then_some(0x60 + num);
    }
    if let Some(num) = n.strip_prefix('f').and_then(|s| s.parse::<u16>().ok()) {
        return (1..=24).contains(&num).then(|| 0x6F + num);
    }
    // 名前の無いキーは仮想キーコードを 16 進 2 桁で書く (例: vkba)
    let hex = n.strip_prefix("vk")?;
    if hex.len() != 2 {
        return None;
    }
    u16::from_str_radix(hex, 16)
        .ok()
        .filter(|vk| (1..=0xFE).contains(vk))
}

fn key_name(vk: u16) -> String {
    match vk {
        0x41..=0x5A => ((b'a' + (vk - 0x41) as u8) as char).to_string(),
        0x30..=0x39 => ((b'0' + (vk - 0x30) as u8) as char).to_string(),
        0x60..=0x69 => format!("num{}", vk - 0x60),
        0x70..=0x87 => format!("f{}", vk - 0x6F),
        VK_ESCAPE => "esc".to_string(),
        _ => match KEY_NAMES.iter().find(|(_, v)| *v == vk) {
            Some((name, _)) => name.to_string(),
            None => format!("vk{vk:02x}"),
        },
    }
}

fn parse_pad(n: &str) -> Option<Source> {
    let n = match n {
        "l1" => "lb",
        "r1" => "rb",
        "l2" => "lt",
        "r2" => "rt",
        "l3" => "ls",
        "r3" => "rs",
        "select" | "view" => "back",
        "menu" => "start",
        "xbox" | "home" => "guide",
        "up" | "down" | "left" | "right" => {
            return Dir::parse(n).and_then(|d| parse_pad(&format!("dpad-{}", d.name())));
        }
        other => other,
    };
    match n {
        "lt" => return Some(Source::PadTrigger { right: false }),
        "rt" => return Some(Source::PadTrigger { right: true }),
        _ => {}
    }
    if let Some((stick, dir)) = n.split_once('-') {
        let right = match stick {
            "lstick" => Some(false),
            "rstick" => Some(true),
            _ => None,
        };
        if let (Some(right), Some(dir)) = (right, Dir::parse(dir)) {
            return Some(Source::PadStick { right, dir });
        }
    }
    PAD_BUTTONS
        .iter()
        .find(|(name, _)| *name == n)
        .map(|&(_, mask)| Source::PadButton(mask))
}

fn parse_joy(n: &str) -> Option<Source> {
    if let Some(d) = n.strip_prefix("pov-") {
        return Dir::parse(d).map(Source::JoyPov);
    }
    if let Ok(b) = n.strip_prefix("button").unwrap_or(n).parse::<u8>() {
        return (1..=JOY_BUTTONS)
            .contains(&b)
            .then_some(Source::JoyButton(b));
    }
    let (axis, positive) = if let Some(a) = n.strip_suffix('+') {
        (a, true)
    } else {
        (n.strip_suffix('-')?, false)
    };
    JOY_AXES
        .iter()
        .position(|a| *a == axis)
        .map(|i| Source::JoyAxis {
            axis: i as u8,
            positive,
        })
}

impl Source {
    /// 割り当てファイルでの名前から入力を求める。
    pub fn parse(name: &str) -> Result<Source, String> {
        let n = name.to_ascii_lowercase();
        if let Some(rest) = n.strip_prefix("pad:") {
            return parse_pad(rest).ok_or_else(|| format!("不明なゲームパッド入力: {name}"));
        }
        if let Some(rest) = n.strip_prefix("joy:") {
            return parse_joy(rest).ok_or_else(|| format!("不明なゲームパッド入力: {name}"));
        }
        match parse_key(&n) {
            Some(VK_ESCAPE) => {
                Err("Esc は操作モードの終了に使うので割り当てられません".to_string())
            }
            Some(vk) => Ok(Source::Key(vk)),
            None => Err(format!("不明なキー: {name}")),
        }
    }

    pub fn class(self) -> Class {
        match self {
            Source::Key(_) => Class::Keyboard,
            Source::PadButton(_) | Source::PadTrigger { .. } | Source::PadStick { .. } => {
                Class::Pad
            }
            Source::JoyButton(_) | Source::JoyAxis { .. } | Source::JoyPov(_) => Class::Joy,
        }
    }

    /// キーボードのキーか (そうでなければゲームパッド)。
    pub fn is_keyboard(self) -> bool {
        self.class() == Class::Keyboard
    }

    /// 今の入力の強さ (0.0..=1.0)。ボタンやキーは 0 か 1。
    fn value(self, inp: &Inputs, deadzone: f32) -> f32 {
        let on = |b: bool| if b { 1.0 } else { 0.0 };
        match self {
            Source::Key(vk) => on(inp.keys.contains(&vk)),
            Source::PadButton(mask) => on(inp.pad.is_some_and(|p| p.buttons & mask != 0)),
            Source::PadTrigger { right } => inp.pad.map_or(0.0, |p| p.triggers[right as usize]),
            Source::PadStick { right, dir } => inp.pad.map_or(0.0, |p| {
                let (x, y) = radial_deadzone(p.sticks[right as usize], deadzone);
                dir.component(x, y)
            }),
            Source::JoyButton(b) => on(inp
                .joy
                .is_some_and(|j| b >= 1 && j.buttons & (1u32 << (b - 1)) != 0)),
            Source::JoyAxis { axis, positive } => inp.joy.map_or(0.0, |j| {
                let v = axial_deadzone(j.axes[axis as usize], deadzone);
                if positive { v.max(0.0) } else { (-v).max(0.0) }
            }),
            Source::JoyPov(dir) => on(inp
                .joy
                .and_then(|j| j.pov)
                .is_some_and(|(x, y)| dir.component(x as f32, y as f32) > 0.0)),
        }
    }

    /// ボタンとして見たときに「押されている」とみなす強さ
    fn threshold(self) -> f32 {
        match self {
            Source::PadTrigger { .. } => TRIGGER_THRESHOLD,
            _ => AXIS_THRESHOLD,
        }
    }

    fn active(self, inp: &Inputs, deadzone: f32) -> bool {
        self.value(inp, deadzone) >= self.threshold()
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match *self {
            Source::Key(vk) => key_name(vk),
            Source::PadButton(mask) => match PAD_BUTTONS.iter().find(|(_, m)| *m == mask) {
                Some((name, _)) => format!("pad:{name}"),
                None => format!("pad:0x{mask:04x}"),
            },
            Source::PadTrigger { right } => format!("pad:{}t", if right { 'r' } else { 'l' }),
            Source::PadStick { right, dir } => {
                format!("pad:{}stick-{}", if right { 'r' } else { 'l' }, dir.name())
            }
            Source::JoyButton(b) => format!("joy:button{b}"),
            Source::JoyAxis { axis, positive } => format!(
                "joy:{}{}",
                JOY_AXES[axis as usize % JOY_AXES.len()],
                if positive { '+' } else { '-' }
            ),
            Source::JoyPov(dir) => format!("joy:pov-{}", dir.name()),
        };
        f.pad(&s)
    }
}

/// 割り当て先の操作。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Button(Buttons),
    /// スティックを倒す方向
    Stick {
        right: bool,
        dir: Dir,
    },
}

impl Target {
    /// 操作名を解釈する。`lstick-up` のようなスティック方向か、ボタン名。
    pub fn parse(name: &str, kind: Kind) -> Result<Target, String> {
        let n = name.to_ascii_lowercase();
        if let Some((stick, dir)) = n.split_once('-') {
            let right = match stick {
                "lstick" => Some(false),
                "rstick" => Some(true),
                // Joy-Con は 1 本しか無いので stick-up のようにも書ける
                "stick" if kind == Kind::JoyConL => Some(false),
                "stick" if kind == Kind::JoyConR => Some(true),
                _ => None,
            };
            if let Some(right) = right {
                let has = if right {
                    kind.has_right_stick()
                } else {
                    kind.has_left_stick()
                };
                if !has {
                    return Err(format!(
                        "{} にそのスティックはありません: {name}",
                        kind.device_name()
                    ));
                }
                let dir = Dir::parse(dir).ok_or_else(|| format!("不明な操作: {name}"))?;
                return Ok(Target::Stick { right, dir });
            }
        }
        Buttons::lookup(&n, kind).map(Target::Button)
    }

    pub fn name(&self) -> String {
        match *self {
            Target::Button(b) => b.pressed_names().join("+"),
            Target::Stick { right, dir } => {
                format!("{}stick-{}", if right { 'r' } else { 'l' }, dir.name())
            }
        }
    }
}

/// そのコントローラーで割り当てられる操作の一覧 (対話式の割り当てで順に尋ねる)。
pub fn all_targets(kind: Kind) -> Vec<Target> {
    const BUTTONS: [&str; 20] = [
        "a", "b", "x", "y", "up", "down", "left", "right", "l", "r", "zl", "zr", "sl", "sr",
        "plus", "minus", "lstick", "rstick", "home", "capture",
    ];
    let mut out: Vec<Target> = BUTTONS
        .iter()
        .filter_map(|n| Buttons::lookup(n, kind).ok())
        .map(Target::Button)
        .collect();
    for right in [false, true] {
        let has = if right {
            kind.has_right_stick()
        } else {
            kind.has_left_stick()
        };
        if has {
            out.extend(Dir::ALL.map(|dir| Target::Stick { right, dir }));
        }
    }
    out
}

/// XInput パッドの状態。スティックは -1.0..=1.0 (右・上が正)、トリガーは 0.0..=1.0。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PadSnapshot {
    pub buttons: u16,
    pub triggers: [f32; 2],
    pub sticks: [(f32, f32); 2],
}

/// XInput 非対応パッドの状態。軸は -1.0..=1.0 (値が大きい側が正)。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct JoySnapshot {
    pub buttons: u32,
    pub axes: [f32; 6],
    /// ハットスイッチの向き (右・上が正)。中立なら None
    pub pov: Option<(i8, i8)>,
}

/// ある瞬間の入力すべて。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inputs {
    pub keys: HashSet<u16>,
    pub pad: Option<PadSnapshot>,
    pub joy: Option<JoySnapshot>,
}

/// 円形の遊び。遊びの外側を 0..1 に引き伸ばし、大きさは 1 までに収める。
fn radial_deadzone((x, y): (f32, f32), deadzone: f32) -> (f32, f32) {
    let mag = x.hypot(y);
    if mag <= deadzone || mag == 0.0 {
        return (0.0, 0.0);
    }
    let scaled = ((mag - deadzone) / (1.0 - deadzone)).min(1.0);
    (x / mag * scaled, y / mag * scaled)
}

/// 軸ごとの遊び。
fn axial_deadzone(v: f32, deadzone: f32) -> f32 {
    let mag = v.abs();
    if mag <= deadzone {
        return 0.0;
    }
    ((mag - deadzone) / (1.0 - deadzone)).min(1.0).copysign(v)
}

/// 今押されている (倒されている) 入力をすべて挙げる。割り当ての有無は問わない。
pub fn active_sources(inp: &Inputs, deadzone: f32) -> Vec<Source> {
    let mut keys: Vec<u16> = inp.keys.iter().copied().collect();
    keys.sort_unstable();
    let mut all: Vec<Source> = keys.into_iter().map(Source::Key).collect();
    if inp.pad.is_some() {
        all.extend(PAD_BUTTONS.iter().map(|&(_, m)| Source::PadButton(m)));
        for right in [false, true] {
            all.push(Source::PadTrigger { right });
            all.extend(Dir::ALL.map(|dir| Source::PadStick { right, dir }));
        }
    }
    if inp.joy.is_some() {
        all.extend((1..=JOY_BUTTONS).map(Source::JoyButton));
        for axis in 0..JOY_AXES.len() as u8 {
            for positive in [true, false] {
                all.push(Source::JoyAxis { axis, positive });
            }
        }
        all.extend(Dir::ALL.map(Source::JoyPov));
    }
    all.retain(|s| s.active(inp, deadzone));
    all
}

/// 「新しく押された入力」を見つける。入力の確認と対話式の割り当てで使う。
#[derive(Default)]
pub struct PressDetector {
    prev: Option<HashSet<Source>>,
    devices: (bool, bool),
}

impl PressDetector {
    /// 前回の呼び出しから新しく押された入力を返す。
    /// 初回と、パッドの抜き差しがあった回は、その時点の状態を基準にするだけで何も返さない
    /// (最初から倒れている軸やトリガーを「押された」と誤認しないため)。
    pub fn update(&mut self, inp: &Inputs, deadzone: f32) -> Vec<Source> {
        let active = active_sources(inp, deadzone);
        let devices = (inp.pad.is_some(), inp.joy.is_some());
        let new = match &self.prev {
            Some(prev) if devices == self.devices => active
                .iter()
                .copied()
                .filter(|s| !prev.contains(s))
                .collect(),
            _ => Vec::new(),
        };
        self.prev = Some(active.into_iter().collect());
        self.devices = devices;
        new
    }
}

/// コントローラーの状態 (スティックは -1.0..=1.0)。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PadState {
    pub buttons: Buttons,
    pub left: (f32, f32),
    pub right: (f32, f32),
}

/// 入力と操作の割り当て表。
#[derive(Clone, Debug, PartialEq)]
pub struct Mapping {
    kind: Kind,
    bindings: Vec<(Source, Target)>,
    /// パッドのスティックの遊び (0.0..1.0)
    pub deadzone: f32,
}

const KEYS_PRO: &str = "\
w = lstick-up
s = lstick-down
a = lstick-left
d = lstick-right
up = rstick-up
down = rstick-down
left = rstick-left
right = rstick-right
l = a
k = b
i = x
j = y
t = up
g = down
f = left
h = right
q = l
e = r
shift = zl
space = zr
enter = plus
backspace = minus
c = lstick
v = rstick
p = home
home = home
o = capture
";

/// Xbox 配列のパッドは A/B と X/Y の位置が Switch と逆なので、位置が同じボタンに割り当てる
const PAD_PRO: &str = "\
pad:lstick-up = lstick-up
pad:lstick-down = lstick-down
pad:lstick-left = lstick-left
pad:lstick-right = lstick-right
pad:rstick-up = rstick-up
pad:rstick-down = rstick-down
pad:rstick-left = rstick-left
pad:rstick-right = rstick-right
pad:dpad-up = up
pad:dpad-down = down
pad:dpad-left = left
pad:dpad-right = right
pad:b = a
pad:a = b
pad:y = x
pad:x = y
pad:lb = l
pad:rb = r
pad:lt = zl
pad:rt = zr
pad:start = plus
pad:back = minus
pad:ls = lstick
pad:rs = rstick
pad:guide = home
";

// 縦持ち (2 本 1 組の片方として使うとき): パッドは左半分・右半分をそれぞれ受け持つ
const KEYS_L: &str = "\
w = lstick-up
s = lstick-down
a = lstick-left
d = lstick-right
up = lstick-up
down = lstick-down
left = lstick-left
right = lstick-right
t = up
g = down
f = left
h = right
q = l
shift = zl
backspace = minus
c = lstick
o = capture
1 = sl
2 = sr
";

const PAD_L: &str = "\
pad:lstick-up = lstick-up
pad:lstick-down = lstick-down
pad:lstick-left = lstick-left
pad:lstick-right = lstick-right
pad:dpad-up = up
pad:dpad-down = down
pad:dpad-left = left
pad:dpad-right = right
pad:lb = l
pad:lt = zl
pad:back = minus
pad:ls = lstick
";

const KEYS_R: &str = "\
w = rstick-up
s = rstick-down
a = rstick-left
d = rstick-right
up = rstick-up
down = rstick-down
left = rstick-left
right = rstick-right
l = a
k = b
i = x
j = y
e = r
space = zr
enter = plus
v = rstick
p = home
home = home
1 = sl
2 = sr
";

const PAD_R: &str = "\
pad:rstick-up = rstick-up
pad:rstick-down = rstick-down
pad:rstick-left = rstick-left
pad:rstick-right = rstick-right
pad:b = a
pad:a = b
pad:y = x
pad:x = y
pad:rb = r
pad:rt = zr
pad:start = plus
pad:rs = rstick
pad:guide = home
";

// 横持ち (1 本で使うとき): 本体が 90 度回るので、スティックの向きとボタンの役割も回す。
// キーボードの I/J/K/L とパッドの右側 4 ボタンは、画面上の X/Y/B/A の位置に対応させる。
const KEYS_L_SIDEWAYS: &str = "\
w = lstick-right
s = lstick-left
a = lstick-up
d = lstick-down
up = lstick-right
down = lstick-left
left = lstick-up
right = lstick-down
l = down
k = left
i = right
j = up
q = sl
e = sr
backspace = minus
c = lstick
o = capture
1 = l
2 = zl
";

const PAD_L_SIDEWAYS: &str = "\
pad:lstick-up = lstick-right
pad:lstick-down = lstick-left
pad:lstick-left = lstick-up
pad:lstick-right = lstick-down
pad:dpad-up = lstick-right
pad:dpad-down = lstick-left
pad:dpad-left = lstick-up
pad:dpad-right = lstick-down
pad:b = down
pad:a = left
pad:y = right
pad:x = up
pad:lb = sl
pad:rb = sr
pad:start = minus
pad:back = minus
pad:ls = lstick
pad:guide = capture
pad:lt = l
pad:rt = zl
";

const KEYS_R_SIDEWAYS: &str = "\
w = rstick-left
s = rstick-right
a = rstick-down
d = rstick-up
up = rstick-left
down = rstick-right
left = rstick-down
right = rstick-up
l = x
k = a
i = y
j = b
q = sl
e = sr
enter = plus
v = rstick
p = home
home = home
1 = r
2 = zr
";

const PAD_R_SIDEWAYS: &str = "\
pad:lstick-up = rstick-left
pad:lstick-down = rstick-right
pad:lstick-left = rstick-down
pad:lstick-right = rstick-up
pad:dpad-up = rstick-left
pad:dpad-down = rstick-right
pad:dpad-left = rstick-down
pad:dpad-right = rstick-up
pad:b = x
pad:a = a
pad:y = y
pad:x = b
pad:lb = sl
pad:rb = sr
pad:start = plus
pad:back = plus
pad:ls = rstick
pad:guide = home
pad:lt = r
pad:rt = zr
";

/// XInput 非対応パッドの既定の割り当てで使う、Xbox 配列の入力に当たる入力。
/// DualSense / DUALSHOCK 4 を Windows 標準のドライバーで読んだときの並びに合わせてある
/// (ボタン 1 から順に □ × ○ △ L1 R1 L2 R2 Create Options L3 R3 PS タッチパッド、
/// 左スティックが X / Y 軸、右スティックが Z / R 軸)。位置が同じボタン同士を対応させる。
const JOY_LAYOUT: &[(&str, &str)] = &[
    ("pad:lstick-up", "joy:y-"),
    ("pad:lstick-down", "joy:y+"),
    ("pad:lstick-left", "joy:x-"),
    ("pad:lstick-right", "joy:x+"),
    ("pad:rstick-up", "joy:r-"),
    ("pad:rstick-down", "joy:r+"),
    ("pad:rstick-left", "joy:z-"),
    ("pad:rstick-right", "joy:z+"),
    ("pad:dpad-up", "joy:pov-up"),
    ("pad:dpad-down", "joy:pov-down"),
    ("pad:dpad-left", "joy:pov-left"),
    ("pad:dpad-right", "joy:pov-right"),
    ("pad:a", "joy:button2"),
    ("pad:b", "joy:button3"),
    ("pad:x", "joy:button1"),
    ("pad:y", "joy:button4"),
    ("pad:lb", "joy:button5"),
    ("pad:rb", "joy:button6"),
    ("pad:lt", "joy:button7"),
    ("pad:rt", "joy:button8"),
    ("pad:back", "joy:button9"),
    ("pad:start", "joy:button10"),
    ("pad:ls", "joy:button11"),
    ("pad:rs", "joy:button12"),
    ("pad:guide", "joy:button13"),
];

/// Xbox 配列のパッド向けの既定の割り当てを、XInput 非対応パッド向けに書き直す。
fn joy_defaults(pad: &str, kind: Kind) -> String {
    let mut out = String::new();
    for line in pad.lines() {
        let Some((source, targets)) = line.split_once(" = ") else {
            continue;
        };
        let joy = JOY_LAYOUT
            .iter()
            .find(|(p, _)| *p == source)
            .map(|(_, j)| *j)
            .expect("既定の割り当てに使う入力はすべて対応表にある");
        out.push_str(&format!("{joy} = {targets}\n"));
    }
    // Xbox 配列には無いタッチパッドの押し込みは、キャプチャーボタンにする
    if Buttons::lookup("capture", kind).is_ok() {
        out.push_str("joy:button14 = capture\n");
    }
    out
}

/// 割り当てファイルの文字コードを解釈する (UTF-8、または PowerShell のリダイレクトで作られる UTF-16LE)。
pub fn decode_text(bytes: &[u8]) -> Result<String, String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16(&units).map_err(|_| "文字コードを解釈できません".to_string());
    }
    String::from_utf8(bytes.to_vec())
        .map_err(|_| "文字コードを解釈できません (UTF-8 で保存してください)".to_string())
}

impl Mapping {
    /// そのコントローラー向けの既定の割り当て。
    pub fn default_for(kind: Kind, sideways: bool) -> Mapping {
        let (keys, pad) = match (kind, sideways) {
            (Kind::Pro, _) => (KEYS_PRO, PAD_PRO),
            (Kind::JoyConL, false) => (KEYS_L, PAD_L),
            (Kind::JoyConR, false) => (KEYS_R, PAD_R),
            (Kind::JoyConL, true) => (KEYS_L_SIDEWAYS, PAD_L_SIDEWAYS),
            (Kind::JoyConR, true) => (KEYS_R_SIDEWAYS, PAD_R_SIDEWAYS),
        };
        let joy = joy_defaults(pad, kind);
        Mapping::parse(&format!("{keys}{pad}{joy}"), kind).expect("既定の割り当ては正しい")
    }

    /// 割り当てファイルの内容を読む。書かれていない入力には何も割り当てない。
    pub fn parse(text: &str, kind: Kind) -> Result<Mapping, String> {
        let mut map = Mapping {
            kind,
            bindings: Vec::new(),
            deadzone: DEFAULT_DEADZONE,
        };
        let text = text.trim_start_matches('\u{feff}');
        for (i, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let err = |msg: String| format!("{} 行目: {msg}", i + 1);
            let (left, right) = line
                .split_once('=')
                .map(|(l, r)| (l.trim(), r.trim()))
                .filter(|(l, r)| !l.is_empty() && !r.is_empty())
                .ok_or_else(|| err("`入力 = 操作` の形で書いてください".into()))?;
            if left.eq_ignore_ascii_case("pad-deadzone") {
                let pct: f32 = right
                    .trim_end_matches('%')
                    .parse()
                    .ok()
                    .filter(|p| (0.0..=90.0).contains(p))
                    .ok_or_else(|| err("pad-deadzone は 0..90 (%) で指定してください".into()))?;
                map.deadzone = pct / 100.0;
                continue;
            }
            let source = Source::parse(left).map_err(err)?;
            // 同じ入力を 2 回書いたら後の行が有効
            map.bindings.retain(|(s, _)| *s != source);
            for t in right.split_whitespace() {
                if t.eq_ignore_ascii_case("none") {
                    continue;
                }
                let target = Target::parse(t, kind).map_err(err)?;
                if !map.bindings.contains(&(source, target)) {
                    map.bindings.push((source, target));
                }
            }
        }
        Ok(map)
    }

    /// 入力ごとにまとめた割り当て (書かれた順)。
    fn grouped(&self, class: Class) -> Vec<(Source, Vec<Target>)> {
        let mut out: Vec<(Source, Vec<Target>)> = Vec::new();
        for &(s, t) in self.bindings.iter().filter(|(s, _)| s.class() == class) {
            match out.iter_mut().find(|(src, _)| *src == s) {
                Some((_, ts)) => ts.push(t),
                None => out.push((s, vec![t])),
            }
        }
        out
    }

    fn lines(&self, class: Class) -> Vec<String> {
        self.grouped(class)
            .into_iter()
            .map(|(s, ts)| {
                let names: Vec<String> = ts.iter().map(Target::name).collect();
                format!("{s} = {}", names.join(" "))
            })
            .collect()
    }

    /// 割り当てファイルとして保存する内容。
    pub fn to_text(&self) -> String {
        let mut out = format!(
            "\
# switch-bt-controller 割り当てファイル ({name})
#
# 書き方:  入力 = 操作      (# 以降はコメント。行を消すとその割り当ては無くなります)
#   入力  キーボード: a-z 0-9 up down left right space enter shift ctrl alt f1-f12 など
#         pad:名前   XInput 対応のゲームパッド (pad:a pad:lb pad:lt pad:lstick-up pad:dpad-up など)
#         joy:名前   それ以外のゲームパッド (joy:button1 joy:x+ joy:pov-up など。
#                    既定の割り当ては DualSense / DUALSHOCK 4 の並びです)
#   操作  {buttons}
#         {sticks}
#         空白で区切って複数書くと同時押しになります (例: z = zl zr)
# 入力の名前は `switch-bt-controller inputs` で実際に押して確かめられます。
# `switch-bt-controller assign` を使うと、押して選ぶだけでこのファイルを書き換えられます。

# ゲームパッドのスティックの遊び (%)
pad-deadzone = {deadzone}
",
            name = self.kind.device_name(),
            buttons = all_targets(self.kind)
                .iter()
                .filter(|t| matches!(t, Target::Button(_)))
                .map(Target::name)
                .collect::<Vec<_>>()
                .join(" "),
            sticks = match self.kind {
                Kind::Pro =>
                    "lstick-up lstick-down lstick-left lstick-right rstick-up ... (スティックを倒す方向)",
                Kind::JoyConL =>
                    "lstick-up lstick-down lstick-left lstick-right (スティックを倒す方向)",
                Kind::JoyConR =>
                    "rstick-up rstick-down rstick-left rstick-right (スティックを倒す方向)",
            },
            deadzone = (self.deadzone * 100.0).round() as u32,
        );
        for (title, class) in [
            ("キーボード", Class::Keyboard),
            ("ゲームパッド (XInput 対応、Xbox 系)", Class::Pad),
            ("ゲームパッド (XInput 非対応、DualSense など)", Class::Joy),
        ] {
            let lines = self.lines(class);
            if lines.is_empty() {
                continue;
            }
            out.push_str(&format!("\n# {title}\n"));
            for l in lines {
                out.push_str(&l);
                out.push('\n');
            }
        }
        out
    }

    /// 割り当てファイルとして保存する。
    pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
        std::fs::write(path, self.to_text())
            .map_err(|e| format!("{} に保存できません: {e}", path.display()))
    }

    /// 割り当ての一覧 (画面表示用)。
    pub fn describe(&self) -> String {
        let mut out = String::new();
        for (title, class, columns, width) in [
            ("キーボード", Class::Keyboard, 3, 24),
            ("ゲームパッド (Xbox 系)", Class::Pad, 2, 36),
            (
                "ゲームパッド (DualSense など、Xbox 系以外)",
                Class::Joy,
                2,
                36,
            ),
        ] {
            let lines = self.lines(class);
            if lines.is_empty() {
                continue;
            }
            out.push_str(&format!("{title}:\n"));
            for row in lines.chunks(columns) {
                let mut line = String::from(" ");
                for cell in row {
                    line.push_str(&format!(" {cell:<width$}"));
                }
                out.push_str(line.trim_end());
                out.push('\n');
            }
        }
        out.trim_end().to_string()
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// 割り当てに使われているキーの仮想キーコード。
    pub fn keys(&self) -> Vec<u16> {
        let mut keys: Vec<u16> = self
            .bindings
            .iter()
            .filter_map(|(s, _)| match s {
                Source::Key(vk) => Some(*vk),
                _ => None,
            })
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// 操作から、その出どころ (キーボード、Xbox 系パッド、それ以外のパッド) の割り当てを外す。
    pub fn clear(&mut self, target: Target, class: Class) {
        self.bindings
            .retain(|(s, t)| !(*t == target && s.class() == class));
    }

    /// XInput 非対応パッドの入力を使っているか。
    pub fn uses_joy(&self) -> bool {
        self.bindings.iter().any(|(s, _)| s.class() == Class::Joy)
    }

    pub fn targets_of(&self, source: Source) -> Vec<Target> {
        self.bindings
            .iter()
            .filter(|(s, _)| *s == source)
            .map(|(_, t)| *t)
            .collect()
    }

    pub fn sources_of(&self, target: Target) -> Vec<Source> {
        self.bindings
            .iter()
            .filter(|(_, t)| *t == target)
            .map(|(s, _)| *s)
            .collect()
    }

    /// 操作に入力を割り当て直す。
    /// その入力に付いていた割り当てと、出どころが同じ入力 (キーボード同士、Xbox 系パッド同士、
    /// それ以外のパッド同士) からその操作への割り当ては外す。出どころの違う割り当ては両立する。
    pub fn assign(&mut self, source: Source, target: Target) {
        self.bindings
            .retain(|(s, t)| *s != source && !(*t == target && s.class() == source.class()));
        self.bindings.push((source, target));
    }

    /// 入力からコントローラーの状態を求める。
    pub fn state(&self, inp: &Inputs) -> PadState {
        let mut buttons = Buttons::default();
        // スティックごとの、右・左・上・下へ倒す強さ
        let mut tilt = [[0.0f32; 4]; 2];
        for &(source, target) in &self.bindings {
            let v = source.value(inp, self.deadzone);
            if v <= 0.0 {
                continue;
            }
            match target {
                Target::Button(b) => {
                    if v >= source.threshold() {
                        buttons.insert(b);
                    }
                }
                Target::Stick { right, dir } => {
                    // 同じ方向に複数の入力が重なったら、強い方を採る
                    // (同じパッドが 2 通りに見えていても、倒した量が 2 倍にならない)
                    let slot = match dir {
                        Dir::Right => 0,
                        Dir::Left => 1,
                        Dir::Up => 2,
                        Dir::Down => 3,
                    };
                    let t = &mut tilt[right as usize][slot];
                    *t = t.max(v);
                }
            }
        }
        // 反対方向の同時押しは打ち消し合う。斜めは円周上に収める。
        let stick = |t: [f32; 4]| {
            let (x, y) = (t[0] - t[1], t[2] - t[3]);
            let mag = x.hypot(y);
            if mag > 1.0 {
                (x / mag, y / mag)
            } else {
                (x, y)
            }
        };
        PadState {
            buttons,
            left: stick(tilt[0]),
            right: stick(tilt[1]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [Kind; 3] = [Kind::Pro, Kind::JoyConL, Kind::JoyConR];

    fn keys(names: &[&str]) -> Inputs {
        Inputs {
            keys: names.iter().map(|k| parse_key(k).unwrap()).collect(),
            ..Inputs::default()
        }
    }

    fn pad(p: PadSnapshot) -> Inputs {
        Inputs {
            pad: Some(p),
            ..Inputs::default()
        }
    }

    fn pad_buttons(names: &[&str]) -> Inputs {
        let mut buttons = 0;
        for n in names {
            match Source::parse(&format!("pad:{n}")).unwrap() {
                Source::PadButton(m) => buttons |= m,
                other => panic!("ボタンではない: {other}"),
            }
        }
        pad(PadSnapshot {
            buttons,
            ..PadSnapshot::default()
        })
    }

    fn btn(name: &str, kind: Kind) -> Buttons {
        Buttons::lookup(name, kind).unwrap()
    }

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4
    }

    #[test]
    fn key_names() {
        assert_eq!(parse_key("W"), Some(0x57));
        assert_eq!(parse_key("0"), Some(0x30));
        assert_eq!(parse_key("up"), Some(0x26));
        assert_eq!(parse_key("Space"), Some(0x20));
        assert_eq!(parse_key("f1"), Some(0x70));
        assert_eq!(parse_key("f12"), Some(0x7B));
        assert_eq!(parse_key("f25"), None);
        assert_eq!(parse_key("num5"), Some(0x65));
        assert_eq!(parse_key("vkBA"), Some(0xBA));
        assert_eq!(parse_key("vk0"), None);
        assert_eq!(parse_key("hoge"), None);
        assert_eq!(parse_key("あ"), None);
        // 名前と仮想キーコードは往復できる
        for vk in 1..=0xFEu16 {
            assert_eq!(parse_key(&key_name(vk)), Some(vk), "vk 0x{vk:02X}");
        }
    }

    #[test]
    fn source_names_round_trip() {
        for name in [
            "w",
            "space",
            "vkba",
            "pad:a",
            "pad:guide",
            "pad:dpad-left",
            "pad:lt",
            "pad:rt",
            "pad:lstick-up",
            "pad:rstick-right",
            "joy:button1",
            "joy:button32",
            "joy:x+",
            "joy:v-",
            "joy:pov-down",
        ] {
            assert_eq!(Source::parse(name).unwrap().to_string(), name);
        }
        // 別名
        assert_eq!(Source::parse("PAD:L1").unwrap().to_string(), "pad:lb");
        assert_eq!(Source::parse("pad:r2").unwrap().to_string(), "pad:rt");
        assert_eq!(Source::parse("pad:select").unwrap().to_string(), "pad:back");
        assert_eq!(Source::parse("pad:up").unwrap().to_string(), "pad:dpad-up");
        assert_eq!(Source::parse("joy:7").unwrap().to_string(), "joy:button7");
        for bad in [
            "pad:hoge",
            "pad:lstick",
            "joy:button0",
            "joy:button33",
            "joy:w+",
            "joy:x",
            "esc",
            "",
        ] {
            assert!(Source::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn default_maps_are_valid_and_round_trip() {
        for kind in KINDS {
            for sideways in [false, true] {
                let map = Mapping::default_for(kind, sideways);
                assert!(!map.bindings.is_empty());
                assert!(map.uses_joy());
                assert!(map.describe().contains("キーボード"));
                assert!(map.describe().contains("ゲームパッド"));
                // 保存した内容を読み直すと同じ割り当てになる
                let text = map.to_text();
                assert_eq!(Mapping::parse(&text, kind).unwrap(), map, "{text}");
                // W とパッドの左スティックはどの設定でも何かを動かす
                let neutral = PadState::default();
                assert_ne!(map.state(&keys(&["w"])), neutral);
            }
        }
    }

    #[test]
    fn every_target_is_reachable_by_default() {
        // 既定の割り当てで、そのコントローラーの全操作がキーボードから出せる
        for kind in KINDS {
            for sideways in [false, true] {
                let map = Mapping::default_for(kind, sideways);
                for t in all_targets(kind) {
                    assert!(
                        map.sources_of(t).iter().any(|s| s.is_keyboard()),
                        "{:?} sideways={sideways}: {} にキーが無い",
                        kind,
                        t.name()
                    );
                }
            }
        }
        assert_eq!(all_targets(Kind::Pro).len(), 18 + 8);
        assert_eq!(all_targets(Kind::JoyConL).len(), 11 + 4);
        assert_eq!(all_targets(Kind::JoyConR).len(), 11 + 4);
    }

    #[test]
    fn wasd_moves_left_stick() {
        let map = Mapping::default_for(Kind::Pro, false);
        let s = map.state(&keys(&["w"]));
        assert_eq!((s.left, s.right), ((0.0, 1.0), (0.0, 0.0)));
        assert_eq!(s.buttons, Buttons::default());
        // 斜めは円周上
        let d = std::f32::consts::FRAC_1_SQRT_2;
        assert!(close(map.state(&keys(&["w", "d"])).left, (d, d)));
        // 反対方向は打ち消す
        assert_eq!(map.state(&keys(&["a", "d", "s"])).left, (0.0, -1.0));
        // 矢印キーは右スティック
        let s = map.state(&keys(&["left"]));
        assert_eq!((s.left, s.right), ((0.0, 0.0), (-1.0, 0.0)));
    }

    #[test]
    fn keyboard_buttons_and_combinations() {
        let map = Mapping::default_for(Kind::Pro, false);
        let s = map.state(&keys(&["l", "space", "w"]));
        let mut want = btn("a", Kind::Pro);
        want.insert(btn("zr", Kind::Pro));
        assert_eq!(s.buttons, want);
        assert_eq!(s.left, (0.0, 1.0));
        // 割り当ての無いキーは無視
        assert_eq!(map.state(&keys(&["z"])), PadState::default());
    }

    #[test]
    fn pad_buttons_follow_position() {
        let map = Mapping::default_for(Kind::Pro, false);
        // Xbox 配列の B (右) は Switch の A (右)
        assert_eq!(map.state(&pad_buttons(&["b"])).buttons, btn("a", Kind::Pro));
        assert_eq!(map.state(&pad_buttons(&["a"])).buttons, btn("b", Kind::Pro));
        assert_eq!(map.state(&pad_buttons(&["x"])).buttons, btn("y", Kind::Pro));
        let s = map.state(&pad_buttons(&["lb", "rb", "start", "dpad-up", "guide"]));
        let mut want = Buttons::default();
        for n in ["l", "r", "plus", "up", "home"] {
            want.insert(btn(n, Kind::Pro));
        }
        assert_eq!(s.buttons, want);
        // パッドが無ければ何も押されない
        assert_eq!(map.state(&Inputs::default()), PadState::default());
    }

    #[test]
    fn pad_sticks_are_analog() {
        let map = Mapping::default_for(Kind::Pro, false);
        let stick = |l: (f32, f32), r: (f32, f32)| {
            map.state(&pad(PadSnapshot {
                sticks: [l, r],
                ..PadSnapshot::default()
            }))
        };
        // 倒しきると端まで
        assert!(close(stick((0.0, 1.0), (0.0, 0.0)).left, (0.0, 1.0)));
        assert!(close(stick((0.0, 0.0), (-1.0, 0.0)).right, (-1.0, 0.0)));
        // 遊びの内側は中立
        assert_eq!(stick((0.1, -0.1), (0.0, 0.14)), PadState::default());
        // 遊びの外側は 0..1 に引き伸ばされる: (0.575 - 0.15) / 0.85 = 0.5
        assert!(close(stick((0.575, 0.0), (0.0, 0.0)).left, (0.5, 0.0)));
        // 斜めも向きを保つ
        let s = stick((-0.6, 0.6), (0.0, 0.0)).left;
        assert!(s.0 < -0.5 && (s.0 + s.1).abs() < 1e-4, "{s:?}");
        // 四隅まで振れるパッドでも大きさは 1 まで
        let s = stick((1.0, 1.0), (0.0, 0.0)).left;
        assert!((s.0.hypot(s.1) - 1.0).abs() < 1e-4, "{s:?}");
        // キーボードと同時に使っても範囲を超えない
        let mut inp = pad(PadSnapshot {
            sticks: [(0.0, 1.0), (0.0, 0.0)],
            ..PadSnapshot::default()
        });
        inp.keys.insert(parse_key("w").unwrap());
        assert!(close(map.state(&inp).left, (0.0, 1.0)));
    }

    #[test]
    fn triggers_and_axes_as_buttons() {
        let map = Mapping::default_for(Kind::Pro, false);
        let trig = |l: f32, r: f32| {
            map.state(&pad(PadSnapshot {
                triggers: [l, r],
                ..PadSnapshot::default()
            }))
            .buttons
        };
        assert_eq!(trig(0.05, 0.0), Buttons::default());
        assert_eq!(trig(0.2, 0.0), btn("zl", Kind::Pro));
        assert_eq!(trig(0.0, 1.0), btn("zr", Kind::Pro));

        // スティックをボタンに、トリガーをスティックに割り当てることもできる
        let map = Mapping::parse(
            "pad:rstick-up = x\npad:lt = lstick-left\npad:rt = lstick-right\n",
            Kind::Pro,
        )
        .unwrap();
        let s = map.state(&pad(PadSnapshot {
            triggers: [0.0, 0.5],
            sticks: [(0.0, 0.0), (0.0, 0.4)],
            ..PadSnapshot::default()
        }));
        assert_eq!(s.buttons, Buttons::default());
        assert!(close(s.left, (0.5, 0.0)));
        let s = map.state(&pad(PadSnapshot {
            sticks: [(0.0, 0.0), (0.0, 0.9)],
            ..PadSnapshot::default()
        }));
        assert_eq!(s.buttons, btn("x", Kind::Pro));
    }

    #[test]
    fn dualsense_works_with_the_default_mapping() {
        let map = Mapping::default_for(Kind::Pro, false);
        let joy = |j: JoySnapshot| {
            map.state(&Inputs {
                joy: Some(j),
                ..Inputs::default()
            })
        };
        // 何も触っていない状態。L2 / R2 のアナログ値 (U / V 軸) は中立が端にある
        let rest = JoySnapshot {
            axes: [0.0, 0.0, 0.0, 0.0, -1.0, -1.0],
            ..JoySnapshot::default()
        };
        assert_eq!(joy(rest), PadState::default());
        // ボタン番号は 1 から □ × ○ △ L1 R1 L2 R2 Create Options L3 R3 PS タッチパッド。
        // 右側の 4 つは、位置が同じボタンになる (○ = A、× = B、□ = Y、△ = X)
        for (number, name) in [
            (1, "y"),
            (2, "b"),
            (3, "a"),
            (4, "x"),
            (5, "l"),
            (6, "r"),
            (7, "zl"),
            (8, "zr"),
            (9, "minus"),
            (10, "plus"),
            (11, "lstick"),
            (12, "rstick"),
            (13, "home"),
            (14, "capture"),
        ] {
            let s = joy(JoySnapshot {
                buttons: 1 << (number - 1),
                ..rest
            });
            assert_eq!(s.buttons, btn(name, Kind::Pro), "ボタン {number}");
            assert_eq!((s.left, s.right), ((0.0, 0.0), (0.0, 0.0)));
        }
        // 左スティックは X / Y 軸、右スティックは Z / R 軸。Y と R は値が小さい側が上
        let s = joy(JoySnapshot {
            axes: [-1.0, -1.0, 1.0, 1.0, -1.0, -1.0],
            ..rest
        });
        let d = std::f32::consts::FRAC_1_SQRT_2;
        assert!(close(s.left, (-d, d)), "{:?}", s.left);
        assert!(close(s.right, (d, -d)), "{:?}", s.right);
        assert_eq!(s.buttons, Buttons::default());
        // 方向キーはハットスイッチ
        let s = joy(JoySnapshot {
            pov: Some((1, -1)),
            ..rest
        });
        let mut want = btn("right", Kind::Pro);
        want.insert(btn("down", Kind::Pro));
        assert_eq!(s.buttons, want);
        // Xbox 系パッドの既定の割り当てはそのまま (B の位置が A)
        let s = map.state(&pad(PadSnapshot {
            buttons: 0x2000,
            ..PadSnapshot::default()
        }));
        assert_eq!(s.buttons, btn("a", Kind::Pro));

        // Joy-Con の既定にも、同じ並びで入っている
        let left = Mapping::default_for(Kind::JoyConL, false);
        let s = left.state(&Inputs {
            joy: Some(JoySnapshot {
                buttons: 1 << 4 | 1 << 13,
                axes: [0.0, 1.0, 0.0, 0.0, -1.0, -1.0],
                ..JoySnapshot::default()
            }),
            ..Inputs::default()
        });
        let mut want = btn("l", Kind::JoyConL);
        want.insert(btn("capture", Kind::JoyConL));
        assert_eq!(s.buttons, want);
        assert!(close(s.left, (0.0, -1.0)));
        let right = Mapping::default_for(Kind::JoyConR, true);
        let s = right.state(&Inputs {
            joy: Some(JoySnapshot {
                buttons: 1 << 2,
                ..rest
            }),
            ..Inputs::default()
        });
        assert_eq!(s.buttons, btn("x", Kind::JoyConR));
    }

    #[test]
    fn joystick_sources() {
        let map = Mapping::parse(
            "joy:button1 = a\njoy:button32 = b\njoy:y- = lstick-up\njoy:x+ = lstick-right\n\
             joy:pov-up = up\njoy:pov-left = left\njoy:z+ = zr\n",
            Kind::Pro,
        )
        .unwrap();
        assert!(map.uses_joy());
        let joy = |j: JoySnapshot| {
            map.state(&Inputs {
                joy: Some(j),
                ..Inputs::default()
            })
        };
        let s = joy(JoySnapshot {
            buttons: 1 | 1 << 31,
            ..JoySnapshot::default()
        });
        let mut want = btn("a", Kind::Pro);
        want.insert(btn("b", Kind::Pro));
        assert_eq!(s.buttons, want);
        // Y 軸は値が小さい側が上
        let s = joy(JoySnapshot {
            axes: [1.0, -1.0, 0.0, 0.0, 0.0, 0.0],
            ..JoySnapshot::default()
        });
        let d = std::f32::consts::FRAC_1_SQRT_2;
        assert!(close(s.left, (d, d)));
        // 斜めのハットスイッチは 2 方向
        let s = joy(JoySnapshot {
            pov: Some((-1, 1)),
            ..JoySnapshot::default()
        });
        let mut want = btn("up", Kind::Pro);
        want.insert(btn("left", Kind::Pro));
        assert_eq!(s.buttons, want);
        // 中立が端にある軸 (トリガーなど) は半分を超えたら押した扱い
        let z = |v: f32| {
            joy(JoySnapshot {
                axes: [0.0, 0.0, v, 0.0, 0.0, 0.0],
                ..JoySnapshot::default()
            })
            .buttons
        };
        assert_eq!(z(-1.0), Buttons::default());
        assert_eq!(z(0.3), Buttons::default());
        assert_eq!(z(0.9), btn("zr", Kind::Pro));
    }

    #[test]
    fn sideways_joycon_rotates() {
        // Joy-Con (L) 横持ち: 画面上の「上」は本体の「右」
        let map = Mapping::default_for(Kind::JoyConL, true);
        assert_eq!(map.state(&keys(&["w"])).left, (1.0, 0.0));
        assert_eq!(map.state(&keys(&["a"])).left, (0.0, 1.0));
        // 画面上の A (右のボタン) は本体の「下」ボタン
        assert_eq!(map.state(&keys(&["l"])).buttons, btn("down", Kind::JoyConL));
        assert_eq!(map.state(&keys(&["q"])).buttons, btn("sl", Kind::JoyConL));
        // パッドも同じ向きに回る
        let up = pad(PadSnapshot {
            sticks: [(0.0, 1.0), (0.0, 0.0)],
            ..PadSnapshot::default()
        });
        assert!(close(map.state(&up).left, (1.0, 0.0)));
        assert_eq!(
            map.state(&pad_buttons(&["b"])).buttons,
            btn("down", Kind::JoyConL)
        );
        assert_eq!(
            map.state(&pad_buttons(&["lb"])).buttons,
            btn("sl", Kind::JoyConL)
        );
        assert!(close(
            map.state(&pad_buttons(&["dpad-left"])).left,
            (0.0, 1.0)
        ));

        // Joy-Con (R) 横持ち: 画面上の「上」は本体の「左」
        let map = Mapping::default_for(Kind::JoyConR, true);
        let s = map.state(&keys(&["w"]));
        assert_eq!((s.left, s.right), ((0.0, 0.0), (-1.0, 0.0)));
        assert_eq!(map.state(&keys(&["l"])).buttons, btn("x", Kind::JoyConR));
        assert_eq!(map.state(&keys(&["e"])).buttons, btn("sr", Kind::JoyConR));
        assert!(close(map.state(&up).right, (-1.0, 0.0)));
        assert_eq!(
            map.state(&pad_buttons(&["b"])).buttons,
            btn("x", Kind::JoyConR)
        );

        // 縦持ちはそのまま。パッドは右半分だけを使う
        let map = Mapping::default_for(Kind::JoyConR, false);
        assert_eq!(map.state(&keys(&["w"])).right, (0.0, 1.0));
        assert_eq!(map.state(&keys(&["l"])).buttons, btn("a", Kind::JoyConR));
        assert_eq!(map.state(&up), PadState::default());
        assert_eq!(map.state(&pad_buttons(&["lb"])), PadState::default());
        assert_eq!(
            map.state(&pad_buttons(&["rb"])).buttons,
            btn("r", Kind::JoyConR)
        );
    }

    #[test]
    fn mapping_file_syntax() {
        let map = Mapping::parse(
            "\u{feff}# 自分用\nz = a   # Z を A に\nW = rstick-up\n- = minus\nx = zl zr\n\
             pad:a = a\nPad-Deadzone = 30\nq = b\nq = y\nm = none\n",
            Kind::Pro,
        )
        .unwrap();
        assert_eq!(map.state(&keys(&["z"])).buttons, btn("a", Kind::Pro));
        let s = map.state(&keys(&["w"]));
        assert_eq!((s.left, s.right), ((0.0, 0.0), (0.0, 1.0)));
        assert_eq!(map.state(&keys(&["-"])).buttons, btn("minus", Kind::Pro));
        // 操作側の別名 (- は minus)
        let alias = Mapping::parse("z = -\ny = +\n", Kind::Pro).unwrap();
        assert_eq!(alias.state(&keys(&["z"])).buttons, btn("minus", Kind::Pro));
        assert_eq!(alias.state(&keys(&["y"])).buttons, btn("plus", Kind::Pro));
        // 1 つの入力に複数の操作
        let mut both = btn("zl", Kind::Pro);
        both.insert(btn("zr", Kind::Pro));
        assert_eq!(map.state(&keys(&["x"])).buttons, both);
        // 同じ入力を 2 回書いたら後が有効
        assert_eq!(map.state(&keys(&["q"])).buttons, btn("y", Kind::Pro));
        assert_eq!(map.state(&keys(&["m"])), PadState::default());
        // ファイルに無い入力は既定の割り当ても持たない
        assert_eq!(map.state(&keys(&["l"])), PadState::default());
        assert_eq!(map.state(&pad_buttons(&["a"])).buttons, btn("a", Kind::Pro));
        assert_eq!(map.state(&pad_buttons(&["b"])), PadState::default());
        assert_eq!(map.deadzone, 0.3);
        assert!(map.to_text().contains("pad-deadzone = 30"));
        assert!(map.to_text().contains("x = zl zr"));

        let err = |text: &str, kind: Kind| Mapping::parse(text, kind).unwrap_err();
        assert!(err("\nhoge = a", Kind::Pro).contains("2 行目"));
        assert!(err("z = hoge", Kind::Pro).contains("1 行目"));
        assert!(err("z", Kind::Pro).contains("入力 = 操作"));
        assert!(err("z =", Kind::Pro).contains("入力 = 操作"));
        assert!(err("esc = a", Kind::Pro).contains("Esc"));
        assert!(err("z = sl", Kind::Pro).contains("ありません"));
        assert!(err("z = rstick-up", Kind::JoyConL).contains("ありません"));
        assert!(err("pad-deadzone = 95", Kind::Pro).contains("pad-deadzone"));
        // Joy-Con では stick-up と書ける
        let map = Mapping::parse("z = stick-up", Kind::JoyConL).unwrap();
        assert_eq!(map.state(&keys(&["z"])).left, (0.0, 1.0));
        assert!(map.to_text().contains("z = lstick-up"));
    }

    #[test]
    fn text_encodings() {
        assert_eq!(decode_text("z = a\n".as_bytes()).unwrap(), "z = a\n");
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("# あ\nz = a".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode_text(&utf16).unwrap(), "# あ\nz = a");
        assert!(decode_text(&[0x82, 0xA0]).is_err());
    }

    #[test]
    fn assign_replaces_within_the_same_device() {
        let mut map = Mapping::default_for(Kind::Pro, false);
        let a = Target::Button(btn("a", Kind::Pro));
        let key = |n: &str| Source::parse(n).unwrap();
        // 既定では、位置が同じボタン (Xbox 系の B、DualSense の ○) が A になる
        assert_eq!(
            map.sources_of(a),
            vec![key("l"), key("pad:b"), key("joy:button3")]
        );
        // キーを割り当て直すと、前のキーは外れるがパッドの割り当ては残る
        map.assign(key("z"), a);
        assert_eq!(
            map.sources_of(a),
            vec![key("pad:b"), key("joy:button3"), key("z")]
        );
        assert_eq!(map.state(&keys(&["l"])), PadState::default());
        // 別の操作に使われていた入力を割り当てると、元の操作からは外れる
        map.assign(key("pad:a"), a);
        assert_eq!(
            map.sources_of(a),
            vec![key("joy:button3"), key("z"), key("pad:a")]
        );
        assert!(
            map.sources_of(Target::Button(btn("b", Kind::Pro)))
                .iter()
                .all(|s| *s != key("pad:a"))
        );
        // Xbox 系以外のパッドの割り当ては、Xbox 系パッドの割り当てとは別に持つ
        map.assign(key("joy:button2"), a);
        assert_eq!(
            map.sources_of(a),
            vec![key("z"), key("pad:a"), key("joy:button2")]
        );
        // 割り当てを外す (出どころごと)
        let mut cleared = map.clone();
        cleared.clear(a, Class::Keyboard);
        assert_eq!(
            cleared.sources_of(a),
            vec![key("pad:a"), key("joy:button2")]
        );
        cleared.clear(a, Class::Joy);
        assert_eq!(cleared.sources_of(a), vec![key("pad:a")]);
        cleared.clear(a, Class::Pad);
        assert!(cleared.sources_of(a).is_empty());
        assert!(map.keys().contains(&0x5A) && !map.keys().contains(&0x4C));
        // 保存して読み直しても同じ割り当て (並び順は機器ごとにまとめ直される)
        let reloaded = Mapping::parse(&map.to_text(), Kind::Pro).unwrap();
        assert_eq!(reloaded.to_text(), map.to_text());
        assert_eq!(reloaded.sources_of(a), map.sources_of(a));
    }

    #[test]
    fn press_detector_reports_only_new_presses() {
        let dz = DEFAULT_DEADZONE;
        let mut det = PressDetector::default();
        // 初回は基準を取るだけ (トリガーが最初から引かれていても報告しない)
        let mut inp = pad(PadSnapshot {
            triggers: [1.0, 0.0],
            ..PadSnapshot::default()
        });
        assert!(det.update(&inp, dz).is_empty());
        // 新しく押されたものだけが出る
        inp.keys.insert(0x57);
        inp.pad.as_mut().unwrap().buttons = 0x1000;
        let names: Vec<String> = det.update(&inp, dz).iter().map(|s| s.to_string()).collect();
        assert_eq!(names, ["w", "pad:a"]);
        // 押しっぱなしは 1 回だけ
        assert!(det.update(&inp, dz).is_empty());
        // 離して押し直すとまた出る
        inp.pad.as_mut().unwrap().triggers = [0.0, 0.0];
        assert!(det.update(&inp, dz).is_empty());
        inp.pad.as_mut().unwrap().triggers = [0.6, 0.0];
        inp.pad.as_mut().unwrap().sticks = [(0.0, -0.9), (0.3, 0.0)];
        let names: Vec<String> = det.update(&inp, dz).iter().map(|s| s.to_string()).collect();
        assert_eq!(names, ["pad:lt", "pad:lstick-down"]);
        // パッドが外れた・つながった回は基準を取り直す
        let unplugged = Inputs {
            joy: Some(JoySnapshot {
                axes: [0.0, 0.0, -1.0, 0.0, 0.0, 0.0],
                ..JoySnapshot::default()
            }),
            ..Inputs::default()
        };
        assert!(det.update(&unplugged, dz).is_empty());
        let mut pressed = unplugged.clone();
        pressed.joy.as_mut().unwrap().buttons = 0b100;
        pressed.joy.as_mut().unwrap().pov = Some((1, 0));
        let names: Vec<String> = det
            .update(&pressed, dz)
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(names, ["joy:button3", "joy:pov-right"]);
    }
}
