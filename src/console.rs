//! 標準入力から受け取るコマンドの解釈と実行。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use crate::mapping::{self, Mapping, Target};
use crate::msg::{ConsoleMsg, Msg};
use crate::play;
use crate::procon::{Buttons, Kind, LEFT_CAL, RIGHT_CAL};

/// タップ時にボタンを押している時間と、離した後の待ち時間 (ミリ秒)
pub const TAP_MS: u64 = 100;
const MAX_DEPTH: usize = 8;
/// 1 回に解釈できる動作の数の上限 (repeat の回数の書き間違いでメモリを使い切らないため)
const MAX_ACTIONS: usize = 1_000_000;
/// API から受け取るスクリプトの長さの上限 (バイト)
pub const MAX_SCRIPT_BYTES: usize = 64 * 1024;

/// Switch にコントローラーとして認識済みか (メインループが更新する)
pub static READY: AtomicBool = AtomicBool::new(false);

/// コマンドの実行に使う状態。
pub struct Ctx {
    pub kind: Kind,
    /// キーボード・ゲームパッドの割り当て
    pub mapping: Mapping,
    /// 割り当てファイルの場所 (無ければ assign で作る)
    pub map_path: PathBuf,
}

impl Ctx {
    pub fn show_mapping(&self) {
        let note = if self.map_path.exists() {
            ""
        } else {
            " (まだ無いので既定の割り当てを使っています)"
        };
        println!("割り当てファイル: {}{note}", self.map_path.display());
        println!("{}", self.mapping.describe());
    }

    /// 押して選ぶ対話式の割り当て。変更があればファイルに保存する。
    pub fn assign(&mut self, targets: &[Target]) {
        let all;
        let targets = if targets.is_empty() {
            all = mapping::all_targets(self.kind);
            &all[..]
        } else {
            targets
        };
        if !play::assign(&mut self.mapping, targets) {
            return;
        }
        match self.mapping.save(&self.map_path) {
            Ok(()) => println!("割り当てを {} に保存しました", self.map_path.display()),
            Err(e) => println!("{e} (今回の起動中だけ有効です)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Press(Buttons),
    Release(Buttons),
    /// 全ボタンを離し、スティックを中心へ戻す
    ReleaseAll,
    /// 倒し量 -1.0..=1.0 (右・上が正)
    Stick {
        right: bool,
        x: f32,
        y: f32,
    },
    Wait(u64),
    /// Switch にコントローラーとして認識されるまで待つ
    WaitReady,
    /// スリープ中の Switch 2 を起こしてから、つなぎ直す
    Wake {
        unlock: bool,
    },
    Status,
    /// 操作モード (キーボードとゲームパッドの入力をそのまま送る)
    Play,
    /// 今の割り当てを表示
    ShowMap,
    /// 押した入力の名前を表示
    Inputs,
    /// 対話式の割り当て (空なら全操作)
    Assign(Vec<Target>),
    Help,
    Quit,
}

/// そのコントローラー向けのコマンド一覧。
pub fn help_text(kind: Kind) -> String {
    let stick = match kind {
        Kind::Pro => "stick <l|r>",
        _ => "stick",
    };
    format!(
        "\
コマンド一覧 ({name}。1 行に ; で区切って複数書けます)
  {buttons}
      ボタンを短く押す。複数並べると同時押し (例: {example})
      末尾に時間を付けるとその間押し続ける (例: {first} 2000ms)
  hold <ボタン...>        押しっぱなしにする
  release [ボタン...]     離す (省略時は全ボタンを離しスティックも中心へ)
  {stick} <up|down|left|right|center> [時間ms]
  {stick} <X> <Y> [時間ms]   X, Y は -100..100 (右・上が正)
      時間を付けるとその後に中心へ戻す
  wait <ミリ秒>
  waitready               Switch に認識されるまで待つ (スクリプトの先頭用)
  wake [unlock]           スリープ中の Switch 2 を起こしてつなぐ (unlock: ロック画面を閉じる A も押す)
  repeat <回数> <コマンド>
  run <ファイル>          ファイルの各行を順に実行 (# 以降はコメント)
  play                    操作モード: キーボードとゲームパッドでそのまま操作する (Esc で戻る)
  map                     キーボードとゲームパッドの割り当てを表示
  assign [操作...]        割り当てを変える。操作ごとに使いたいキーやパッドのボタンを押す
                          (省略時は全操作を順に。例: assign a b lstick-up)
  inputs                  押したキーやパッドのボタンの名前を表示 (割り当てファイルを書くとき用)
  status                  接続状態を表示
  quit                    終了",
        name = kind.device_name(),
        buttons = Buttons::names(kind).join(" / "),
        example = kind.register_buttons(),
        first = Buttons::names(kind)[0],
    )
}

fn parse_ms(tok: &str) -> Option<u64> {
    tok.strip_suffix("ms")?.parse().ok()
}

fn parse_buttons(toks: &[&str], kind: Kind) -> Result<Buttons, String> {
    let mut b = Buttons::default();
    for t in toks {
        b.insert(Buttons::lookup(t, kind)?);
    }
    Ok(b)
}

/// 1 行を解釈して動作の列にする。
pub fn parse_line(line: &str, kind: Kind) -> Result<Vec<Action>, String> {
    parse_depth(line, 0, kind, true)
}

/// API (AI や外部ツール) から受け取ったスクリプトを解釈する。複数行でもよい。
/// ボタン・スティック・待ち時間だけを受け付け、ファイルを読む run と、
/// コンソールで人が使うためのコマンド (play / assign / status など) は断る。
pub fn parse_script(text: &str, kind: Kind) -> Result<Vec<Action>, String> {
    if text.len() > MAX_SCRIPT_BYTES {
        return Err(format!(
            "スクリプトが長すぎます (上限 {} KB)",
            MAX_SCRIPT_BYTES / 1024
        ));
    }
    let many = text.lines().count() > 1;
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let actions = parse_depth(line, 0, kind, false)
            .and_then(|actions| match actions.iter().find_map(console_only) {
                Some(name) => Err(format!(
                    "{name} はスクリプトでは使えません (使えるのはボタン、hold、release、stick、wait、waitready、repeat)"
                )),
                None => Ok(actions),
            })
            .map_err(|e| {
                if many {
                    format!("{} 行目: {e}", i + 1)
                } else {
                    e
                }
            })?;
        out.extend(actions);
        if out.len() > MAX_ACTIONS {
            return Err("スクリプトの動作が多すぎます".to_string());
        }
    }
    Ok(out)
}

/// コンソールで人が使うための動作なら、そのコマンドの名前。
fn console_only(action: &Action) -> Option<&'static str> {
    match action {
        Action::Press(_)
        | Action::Release(_)
        | Action::ReleaseAll
        | Action::Stick { .. }
        | Action::Wait(_)
        | Action::WaitReady => None,
        Action::Wake { .. } => Some("wake"),
        Action::Status => Some("status"),
        Action::Play => Some("play"),
        Action::ShowMap => Some("map"),
        Action::Inputs => Some("inputs"),
        Action::Assign(_) => Some("assign"),
        Action::Help => Some("help"),
        Action::Quit => Some("quit"),
    }
}

/// 動作の列に含まれる待ち時間の合計 (ミリ秒)。waitready で待つ時間は含まない。
pub fn total_wait_ms(actions: &[Action]) -> u64 {
    actions
        .iter()
        .map(|a| match a {
            Action::Wait(ms) => *ms,
            _ => 0,
        })
        .sum()
}

/// スクリプトの書き方 (API の説明に使う)。
pub fn script_help(kind: Kind) -> String {
    let stick = match kind {
        Kind::Pro => "stick <l|r>",
        _ => "stick",
    };
    format!(
        "\
スクリプトの書き方 ({name})。; か改行で区切って順に実行します。
  {buttons}
      ボタンを 100 ミリ秒押して離し、100 ミリ秒待つ。複数並べると同時押し (例: {example})
      末尾に時間を付けるとその間押し続ける (例: {first} 2000ms)
  hold <ボタン...>        押しっぱなしにする (release まで続く)
  release [ボタン...]     離す (省略時は全ボタンを離しスティックも中心へ)
  {stick} <up|down|left|right|center> [時間ms]
  {stick} <X> <Y> [時間ms]   X, Y は -100..100 (右・上が正)。時間を付けるとその後に中心へ戻す
  wait <ミリ秒>
  waitready               Switch に認識されるまで待つ
  repeat <回数> <コマンド>  行の残りを繰り返す
  # 以降はコメント",
        name = kind.device_name(),
        buttons = Buttons::names(kind).join(" / "),
        example = kind.register_buttons(),
        first = Buttons::names(kind)[0],
    )
}

fn parse_depth(line: &str, depth: usize, kind: Kind, files: bool) -> Result<Vec<Action>, String> {
    // Windows PowerShell のパイプや、メモ帳の「BOM 付き UTF-8」は先頭に U+FEFF を付ける
    let line = line.trim_start_matches('\u{feff}');
    let mut rest = line.split('#').next().unwrap_or("");
    let mut out = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return Ok(out);
        }
        // repeat は行の残り全体 (; を含む) を繰り返す
        let mut head = rest.splitn(3, char::is_whitespace);
        if head
            .next()
            .is_some_and(|t| t.eq_ignore_ascii_case("repeat"))
        {
            const USAGE: &str = "使い方: repeat <回数> <コマンド>";
            let n: usize = head.next().and_then(|s| s.parse().ok()).ok_or(USAGE)?;
            let body = head.next().ok_or(USAGE)?;
            if depth >= MAX_DEPTH {
                return Err("repeat / run の入れ子が深すぎます".into());
            }
            let actions = parse_depth(body, depth + 1, kind, files)?;
            if actions.len().saturating_mul(n) > MAX_ACTIONS {
                return Err("repeat の回数が多すぎます".into());
            }
            for _ in 0..n {
                out.extend(actions.iter().cloned());
            }
            return Ok(out);
        }
        let (part, tail) = rest.split_once(';').unwrap_or((rest, ""));
        rest = tail;
        let toks: Vec<&str> = part.split_whitespace().collect();
        if !toks.is_empty() {
            out.extend(parse_command(&toks, depth, kind, files)?);
        }
    }
}

fn parse_command(
    toks: &[&str],
    depth: usize,
    kind: Kind,
    files: bool,
) -> Result<Vec<Action>, String> {
    let cmd = toks[0].to_ascii_lowercase();
    let args = &toks[1..];
    match cmd.as_str() {
        "quit" | "exit" | "q" => Ok(vec![Action::Quit]),
        "help" | "?" => Ok(vec![Action::Help]),
        "status" => Ok(vec![Action::Status]),
        "play" | "keys" | "pad" => Ok(vec![Action::Play]),
        "map" | "mapping" => Ok(vec![Action::ShowMap]),
        "inputs" | "monitor" => Ok(vec![Action::Inputs]),
        "assign" => {
            let targets = args
                .iter()
                .map(|t| Target::parse(t, kind))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(vec![Action::Assign(targets)])
        }
        "waitready" => Ok(vec![Action::WaitReady]),
        "wake" => match args {
            [] => Ok(vec![Action::Wake { unlock: false }]),
            [word] if word.eq_ignore_ascii_case("unlock") => {
                Ok(vec![Action::Wake { unlock: true }])
            }
            _ => Err("使い方: wake [unlock]".into()),
        },
        "wait" | "sleep" => {
            let t = args.first().ok_or("使い方: wait <ミリ秒>")?;
            let ms = parse_ms(t)
                .or_else(|| t.parse().ok())
                .ok_or_else(|| format!("時間として解釈できません: {t}"))?;
            Ok(vec![Action::Wait(ms)])
        }
        "hold" | "press" => {
            if args.is_empty() {
                return Err("使い方: hold <ボタン...>".into());
            }
            Ok(vec![Action::Press(parse_buttons(args, kind)?)])
        }
        "release" => {
            if args.is_empty() {
                Ok(vec![Action::ReleaseAll])
            } else {
                Ok(vec![Action::Release(parse_buttons(args, kind)?)])
            }
        }
        "stick" => {
            const USAGE: &str = "使い方: stick <l|r> <up|down|left|right|center | X Y> [時間ms] (Joy-Con では l|r を省略可)";
            let first = args.first().map(|s| s.to_ascii_lowercase());
            let (right, mut rest) = match kind {
                Kind::Pro => match first.as_deref() {
                    Some("l" | "left") => (false, &args[1..]),
                    Some("r" | "right") => (true, &args[1..]),
                    _ => return Err(USAGE.into()),
                },
                // Joy-Con のスティックは 1 本なので、どちらかの指定は省略できる
                _ => {
                    let own_right = kind == Kind::JoyConR;
                    match first.as_deref() {
                        Some("l") if !own_right => (false, &args[1..]),
                        Some("r") if own_right => (true, &args[1..]),
                        Some("l" | "r") => {
                            return Err(format!(
                                "{} にそのスティックはありません",
                                kind.device_name()
                            ));
                        }
                        _ => (own_right, args),
                    }
                }
            };
            let dur = rest.last().and_then(|t| parse_ms(t));
            if dur.is_some() {
                rest = &rest[..rest.len() - 1];
            }
            let (x, y) = match rest {
                [d] => match d.to_ascii_lowercase().as_str() {
                    "up" => (0.0, 1.0),
                    "down" => (0.0, -1.0),
                    "left" => (-1.0, 0.0),
                    "right" => (1.0, 0.0),
                    "center" | "centre" | "neutral" => (0.0, 0.0),
                    _ => return Err(USAGE.into()),
                },
                [x, y] => {
                    let p = |s: &str| -> Result<f32, String> {
                        let v: f32 = s
                            .parse()
                            .map_err(|_| format!("数値として解釈できません: {s}"))?;
                        if !(-100.0..=100.0).contains(&v) {
                            return Err("スティックの値は -100..100 で指定してください".into());
                        }
                        Ok(v / 100.0)
                    };
                    (p(x)?, p(y)?)
                }
                _ => return Err(USAGE.into()),
            };
            let mut v = vec![Action::Stick { right, x, y }];
            if let Some(ms) = dur {
                v.push(Action::Wait(ms));
                v.push(Action::Stick {
                    right,
                    x: 0.0,
                    y: 0.0,
                });
            }
            Ok(v)
        }
        "run" if !files => Err("run (ファイルの実行) はスクリプトでは使えません".into()),
        "run" => {
            let path = args.first().ok_or("使い方: run <ファイル>")?;
            if depth >= MAX_DEPTH {
                return Err("repeat / run の入れ子が深すぎます".into());
            }
            let text = std::fs::read(Path::new(path))
                .map_err(|e| format!("{path} を読めません: {e}"))
                .and_then(|bytes| {
                    crate::mapping::decode_text(&bytes).map_err(|e| format!("{path}: {e}"))
                })?;
            let mut out = Vec::new();
            for (i, l) in text.lines().enumerate() {
                out.extend(
                    parse_depth(l, depth + 1, kind, files)
                        .map_err(|e| format!("{path}:{}: {e}", i + 1))?,
                );
            }
            Ok(out)
        }
        _ => {
            // ボタン名の並び = タップ (末尾に 500ms のような時間があればその間押す)
            let mut names = toks;
            let dur = names.last().and_then(|t| parse_ms(t));
            if dur.is_some() {
                names = &names[..names.len() - 1];
            }
            if names.is_empty() {
                return Err(format!("不明なコマンド: {}", toks[0]));
            }
            let b = parse_buttons(names, kind).map_err(|e| format!("{e} (help で一覧を表示)"))?;
            Ok(vec![
                Action::Press(b),
                Action::Wait(dur.unwrap_or(TAP_MS)),
                Action::Release(b),
                Action::Wait(TAP_MS),
            ])
        }
    }
}

/// 動作列を順に実行する。待ち時間はこのスレッドで眠って作る。
/// 戻り値が false なら終了要求。
pub fn execute(actions: &[Action], tx: &Sender<Msg>, ctx: &mut Ctx) -> bool {
    let kind = ctx.kind;
    let send = |m: ConsoleMsg| tx.send(Msg::Console(m)).is_ok();
    for a in actions {
        let ok = match a {
            Action::Press(b) => send(ConsoleMsg::Press(*b)),
            Action::Release(b) => send(ConsoleMsg::Release(*b)),
            Action::ReleaseAll => {
                send(ConsoleMsg::Release(Buttons([0xFF; 3])))
                    && send(stick_msg(false, 0.0, 0.0))
                    && send(stick_msg(true, 0.0, 0.0))
            }
            Action::Stick { right, x, y } => send(stick_msg(*right, *x, *y)),
            Action::Wait(ms) => {
                thread::sleep(Duration::from_millis(*ms));
                true
            }
            Action::WaitReady => {
                while !READY.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(50));
                }
                true
            }
            Action::Wake { unlock } => send(ConsoleMsg::Wake { unlock: *unlock }),
            Action::Status => send(ConsoleMsg::Status),
            Action::Play => play::play(&ctx.mapping, kind, tx),
            Action::ShowMap => {
                ctx.show_mapping();
                true
            }
            Action::Inputs => {
                play::monitor(&ctx.mapping);
                true
            }
            Action::Assign(targets) => {
                ctx.assign(targets);
                true
            }
            Action::Help => {
                println!("{}", help_text(kind));
                true
            }
            Action::Quit => {
                send(ConsoleMsg::Quit);
                return false;
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

fn stick_msg(right: bool, x: f32, y: f32) -> ConsoleMsg {
    let cal = if right { RIGHT_CAL } else { LEFT_CAL };
    let (x, y) = cal.raw(x, y);
    ConsoleMsg::Stick { right, x, y }
}

/// 標準入力を読み続けるスレッドを起動する。initial は最初に実行する動作。
pub fn spawn(tx: Sender<Msg>, mut ctx: Ctx, initial: Vec<Action>) {
    thread::Builder::new()
        .name("console".into())
        .spawn(move || {
            let kind = ctx.kind;
            if !execute(&initial, &tx, &mut ctx) {
                return;
            }
            let stdin = std::io::stdin();
            let mut line = String::new();
            loop {
                line.clear();
                match stdin.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        // 入力が閉じられた (パイプ実行の終端など)
                        let _ = tx.send(Msg::Console(ConsoleMsg::Quit));
                        return;
                    }
                    Ok(_) => {}
                }
                match parse_line(&line, kind) {
                    Ok(actions) => {
                        if !execute(&actions, &tx, &mut ctx) {
                            return;
                        }
                    }
                    Err(e) => println!("{e}"),
                }
            }
        })
        .expect("thread spawn");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn btn(n: &str) -> Buttons {
        Buttons::lookup(n, Kind::Pro).unwrap()
    }

    #[test]
    fn tap_and_hold() {
        let a = btn("a");
        assert_eq!(
            parse_line("a", Kind::Pro).unwrap(),
            vec![
                Action::Press(a),
                Action::Wait(TAP_MS),
                Action::Release(a),
                Action::Wait(TAP_MS)
            ]
        );
        let mut lr = btn("l");
        lr.insert(btn("r"));
        assert_eq!(
            parse_line("L R 500ms", Kind::Pro).unwrap(),
            vec![
                Action::Press(lr),
                Action::Wait(500),
                Action::Release(lr),
                Action::Wait(TAP_MS)
            ]
        );
        assert_eq!(
            parse_line("hold zl", Kind::Pro).unwrap(),
            vec![Action::Press(btn("zl"))]
        );
        assert_eq!(
            parse_line("release", Kind::Pro).unwrap(),
            vec![Action::ReleaseAll]
        );
        assert_eq!(
            parse_line("release zl", Kind::Pro).unwrap(),
            vec![Action::Release(btn("zl"))]
        );
    }

    #[test]
    fn sticks_and_wait() {
        assert_eq!(
            parse_line("stick l up 300ms", Kind::Pro).unwrap(),
            vec![
                Action::Stick {
                    right: false,
                    x: 0.0,
                    y: 1.0
                },
                Action::Wait(300),
                Action::Stick {
                    right: false,
                    x: 0.0,
                    y: 0.0
                }
            ]
        );
        assert_eq!(
            parse_line("stick r -50 100", Kind::Pro).unwrap(),
            vec![Action::Stick {
                right: true,
                x: -0.5,
                y: 1.0
            }]
        );
        assert_eq!(
            parse_line("wait 250; wait 10ms", Kind::Pro).unwrap(),
            vec![Action::Wait(250), Action::Wait(10)]
        );
        assert!(parse_line("stick l 200 0", Kind::Pro).is_err());
        assert!(parse_line("stick x up", Kind::Pro).is_err());
    }

    #[test]
    fn repeat_comments_errors() {
        let v = parse_line("repeat 3 hold a; wait 5 # コメント", Kind::Pro).unwrap();
        assert_eq!(v.len(), 6);
        assert_eq!(v[4], Action::Press(btn("a")));
        assert_eq!(v[5], Action::Wait(5));
        assert_eq!(parse_line("  # 何もしない", Kind::Pro).unwrap(), vec![]);
        assert!(parse_line("foo", Kind::Pro).is_err());
        assert!(parse_line("repeat x a", Kind::Pro).is_err());
        assert_eq!(parse_line("quit", Kind::Pro).unwrap(), vec![Action::Quit]);
    }

    /// Windows PowerShell 5.1 から `"wait 3000" | switch-bt-controller` と流し込むと、
    /// 最初の行の先頭に BOM が付く。メモ帳で保存したスクリプトにも付くことがある。
    #[test]
    fn leading_bom_is_ignored() {
        assert_eq!(
            parse_line("\u{feff}wait 3000\r\n", Kind::Pro).unwrap(),
            vec![Action::Wait(3000)]
        );
        let dir = std::env::temp_dir().join(format!("sbc-bom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let utf8 = dir.join("utf8.txt");
        std::fs::write(&utf8, "\u{feff}wait 7\nhold a # 押す\n").unwrap();
        let utf16 = dir.join("utf16.txt");
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "wait 9\r\n".encode_utf16() {
            bytes.extend(unit.to_le_bytes());
        }
        std::fs::write(&utf16, bytes).unwrap();
        let run = |p: &std::path::Path| parse_line(&format!("run {}", p.display()), Kind::Pro);
        assert_eq!(
            run(&utf8).unwrap(),
            vec![Action::Wait(7), Action::Press(btn("a"))]
        );
        assert_eq!(run(&utf16).unwrap(), vec![Action::Wait(9)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scripts_from_the_api() {
        let kind = Kind::Pro;
        let v = parse_script("l r\n# コメント\nwait 50; stick l up 200ms\n", kind).unwrap();
        assert_eq!(v.len(), 4 + 1 + 3);
        assert_eq!(total_wait_ms(&v), 100 + 100 + 50 + 200);
        assert_eq!(
            parse_script("waitready; hold a; release", kind).unwrap(),
            vec![
                Action::WaitReady,
                Action::Press(btn("a")),
                Action::ReleaseAll
            ]
        );
        assert_eq!(parse_script("", kind).unwrap(), vec![]);
        // 人がコンソールで使うためのコマンドと、ファイルを読む run は受け付けない
        for cmd in [
            "play", "assign a", "inputs", "map", "wake", "status", "help", "quit",
        ] {
            let e = parse_script(cmd, kind).unwrap_err();
            assert!(e.contains("スクリプトでは使えません"), "{cmd}: {e}");
        }
        let e = parse_script("a; run C:\\secret.txt", kind).unwrap_err();
        assert!(e.contains("run"), "{e}");
        let e = parse_script("repeat 2 run x.txt", kind).unwrap_err();
        assert!(e.contains("run"), "{e}");
        // 何行目が悪いかを伝える
        let e = parse_script("a\nfoo\n", kind).unwrap_err();
        assert!(e.starts_with("2 行目: "), "{e}");
        assert!(!parse_script("foo", kind).unwrap_err().contains("行目"));
        // 大きすぎる繰り返しや長すぎるスクリプトは断る
        assert!(parse_script("repeat 100000000 a", kind).is_err());
        assert!(parse_line("repeat 100000000 a", kind).is_err());
        assert!(parse_script(&"a;".repeat(MAX_SCRIPT_BYTES), kind).is_err());
        assert!(script_help(kind).contains("zl") && script_help(Kind::JoyConL).contains("sl"));
    }

    #[test]
    fn joycon_commands() {
        let l = Kind::JoyConL;
        let r = Kind::JoyConR;
        // SL+SR の同時押し
        let mut slsr = Buttons::lookup("sl", l).unwrap();
        slsr.insert(Buttons::lookup("sr", l).unwrap());
        assert_eq!(parse_line("sl sr", l).unwrap()[0], Action::Press(slsr));
        // 無いボタンはエラー
        assert!(parse_line("a", l).is_err());
        assert!(parse_line("sl", Kind::Pro).is_err());
        // スティックは左右の指定を省略できる
        assert_eq!(
            parse_line("stick up", l).unwrap(),
            vec![Action::Stick {
                right: false,
                x: 0.0,
                y: 1.0
            }]
        );
        assert_eq!(
            parse_line("stick left 200ms", r).unwrap(),
            vec![
                Action::Stick {
                    right: true,
                    x: -1.0,
                    y: 0.0
                },
                Action::Wait(200),
                Action::Stick {
                    right: true,
                    x: 0.0,
                    y: 0.0
                }
            ]
        );
        assert_eq!(
            parse_line("stick r 50 -50", r).unwrap(),
            vec![Action::Stick {
                right: true,
                x: 0.5,
                y: -0.5
            }]
        );
        assert!(parse_line("stick r up", l).is_err());
        assert!(parse_line("stick l up", r).is_err());
        assert!(parse_line("stick", l).is_err());
        assert!(help_text(l).contains("sl"));
        assert!(!help_text(Kind::Pro).contains(" sl "));
    }

    #[test]
    fn input_mode_commands() {
        let kind = Kind::Pro;
        assert_eq!(parse_line("play", kind).unwrap(), vec![Action::Play]);
        assert_eq!(parse_line("map", kind).unwrap(), vec![Action::ShowMap]);
        assert_eq!(parse_line("inputs", kind).unwrap(), vec![Action::Inputs]);
        assert_eq!(
            parse_line("assign", kind).unwrap(),
            vec![Action::Assign(vec![])]
        );
        assert_eq!(
            parse_line("assign A lstick-up", kind).unwrap(),
            vec![Action::Assign(vec![
                Target::parse("a", kind).unwrap(),
                Target::parse("lstick-up", kind).unwrap()
            ])]
        );
        assert!(parse_line("assign hoge", kind).is_err());
        assert!(parse_line("assign rstick-up", Kind::JoyConL).is_err());
        // スクリプトの中でも使える
        assert_eq!(
            parse_line("waitready; play", kind).unwrap(),
            vec![Action::WaitReady, Action::Play]
        );
        assert_eq!(
            parse_line("wake; waitready", kind).unwrap(),
            vec![Action::Wake { unlock: false }, Action::WaitReady]
        );
        assert_eq!(
            parse_line("wake unlock", kind).unwrap(),
            vec![Action::Wake { unlock: true }]
        );
        assert!(parse_line("wake now", kind).is_err());
        for cmd in ["play", "map", "assign", "inputs", "wake"] {
            assert!(help_text(kind).contains(cmd));
        }
    }
}
