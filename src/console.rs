//! 標準入力から受け取るコマンドの解釈と実行。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use crate::msg::{ConsoleMsg, Msg};
use crate::procon::{Buttons, LEFT_CAL, RIGHT_CAL};

/// タップ時にボタンを押している時間と、離した後の待ち時間 (ミリ秒)
pub const TAP_MS: u64 = 100;
const MAX_DEPTH: usize = 8;

/// Switch にコントローラーとして認識済みか (メインループが更新する)
pub static READY: AtomicBool = AtomicBool::new(false);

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
    Status,
    Help,
    Quit,
}

pub const HELP: &str = "\
コマンド一覧 (1 行に ; で区切って複数書けます)
  a / b / x / y / l / r / zl / zr / plus / minus / home / capture
  up / down / left / right / lstick / rstick
      ボタンを短く押す。複数並べると同時押し (例: l r)
      末尾に時間を付けるとその間押し続ける (例: a 2000ms)
  hold <ボタン...>        押しっぱなしにする
  release [ボタン...]     離す (省略時は全ボタンを離しスティックも中心へ)
  stick <l|r> <up|down|left|right|center> [時間ms]
  stick <l|r> <X> <Y> [時間ms]   X, Y は -100..100 (右・上が正)
      時間を付けるとその後に中心へ戻す
  wait <ミリ秒>
  waitready               Switch に認識されるまで待つ (スクリプトの先頭用)
  repeat <回数> <コマンド>
  run <ファイル>          ファイルの各行を順に実行 (# 以降はコメント)
  status                  接続状態を表示
  quit                    終了";

fn parse_ms(tok: &str) -> Option<u64> {
    tok.strip_suffix("ms")?.parse().ok()
}

fn parse_buttons(toks: &[&str]) -> Result<Buttons, String> {
    let mut b = Buttons::default();
    for t in toks {
        b.insert(Buttons::from_name(t).ok_or_else(|| format!("不明なボタン: {t}"))?);
    }
    Ok(b)
}

/// 1 行を解釈して動作の列にする。
pub fn parse_line(line: &str) -> Result<Vec<Action>, String> {
    parse_depth(line, 0)
}

fn parse_depth(line: &str, depth: usize) -> Result<Vec<Action>, String> {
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
            let actions = parse_depth(body, depth + 1)?;
            for _ in 0..n {
                out.extend(actions.iter().cloned());
            }
            return Ok(out);
        }
        let (part, tail) = rest.split_once(';').unwrap_or((rest, ""));
        rest = tail;
        let toks: Vec<&str> = part.split_whitespace().collect();
        if !toks.is_empty() {
            out.extend(parse_command(&toks, depth)?);
        }
    }
}

fn parse_command(toks: &[&str], depth: usize) -> Result<Vec<Action>, String> {
    let cmd = toks[0].to_ascii_lowercase();
    let args = &toks[1..];
    match cmd.as_str() {
        "quit" | "exit" | "q" => Ok(vec![Action::Quit]),
        "help" | "?" => Ok(vec![Action::Help]),
        "status" => Ok(vec![Action::Status]),
        "waitready" => Ok(vec![Action::WaitReady]),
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
            Ok(vec![Action::Press(parse_buttons(args)?)])
        }
        "release" => {
            if args.is_empty() {
                Ok(vec![Action::ReleaseAll])
            } else {
                Ok(vec![Action::Release(parse_buttons(args)?)])
            }
        }
        "stick" => {
            const USAGE: &str = "使い方: stick <l|r> <up|down|left|right|center | X Y> [時間ms]";
            let right = match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("l" | "left") => false,
                Some("r" | "right") => true,
                _ => return Err(USAGE.into()),
            };
            let mut rest = &args[1..];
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
        "run" => {
            let path = args.first().ok_or("使い方: run <ファイル>")?;
            if depth >= MAX_DEPTH {
                return Err("repeat / run の入れ子が深すぎます".into());
            }
            let text = std::fs::read_to_string(Path::new(path))
                .map_err(|e| format!("{path} を読めません: {e}"))?;
            let mut out = Vec::new();
            for (i, l) in text.lines().enumerate() {
                out.extend(
                    parse_depth(l, depth + 1).map_err(|e| format!("{path}:{}: {e}", i + 1))?,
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
            let b = parse_buttons(names).map_err(|e| format!("{e} (help で一覧を表示)"))?;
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
pub fn execute(actions: &[Action], tx: &Sender<Msg>) -> bool {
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
            Action::Status => send(ConsoleMsg::Status),
            Action::Help => {
                println!("{HELP}");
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

/// 標準入力を読み続けるスレッドを起動する。
pub fn spawn(tx: Sender<Msg>) {
    thread::Builder::new()
        .name("console".into())
        .spawn(move || {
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
                match parse_line(&line) {
                    Ok(actions) => {
                        if !execute(&actions, &tx) {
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
        Buttons::from_name(n).unwrap()
    }

    #[test]
    fn tap_and_hold() {
        let a = btn("a");
        assert_eq!(
            parse_line("a").unwrap(),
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
            parse_line("L R 500ms").unwrap(),
            vec![
                Action::Press(lr),
                Action::Wait(500),
                Action::Release(lr),
                Action::Wait(TAP_MS)
            ]
        );
        assert_eq!(
            parse_line("hold zl").unwrap(),
            vec![Action::Press(btn("zl"))]
        );
        assert_eq!(parse_line("release").unwrap(), vec![Action::ReleaseAll]);
        assert_eq!(
            parse_line("release zl").unwrap(),
            vec![Action::Release(btn("zl"))]
        );
    }

    #[test]
    fn sticks_and_wait() {
        assert_eq!(
            parse_line("stick l up 300ms").unwrap(),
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
            parse_line("stick r -50 100").unwrap(),
            vec![Action::Stick {
                right: true,
                x: -0.5,
                y: 1.0
            }]
        );
        assert_eq!(
            parse_line("wait 250; wait 10ms").unwrap(),
            vec![Action::Wait(250), Action::Wait(10)]
        );
        assert!(parse_line("stick l 200 0").is_err());
        assert!(parse_line("stick x up").is_err());
    }

    #[test]
    fn repeat_comments_errors() {
        let v = parse_line("repeat 3 hold a; wait 5 # コメント").unwrap();
        assert_eq!(v.len(), 6);
        assert_eq!(v[4], Action::Press(btn("a")));
        assert_eq!(v[5], Action::Wait(5));
        assert_eq!(parse_line("  # 何もしない").unwrap(), vec![]);
        assert!(parse_line("foo").is_err());
        assert!(parse_line("repeat x a").is_err());
        assert_eq!(parse_line("quit").unwrap(), vec![Action::Quit]);
    }
}
