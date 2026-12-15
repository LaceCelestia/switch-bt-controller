//! 画面 (標準エラー) とログファイルの両方へ出すロガー。
//! 画面は指定レベルまで、ファイルには HCI のやり取りも含めて全部書く。

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use log::{Level, LevelFilter, Log, Metadata, Record};

/// 画面に表示するための直近のログ (新しいものが後ろ)。
pub type LogLines = Arc<Mutex<VecDeque<String>>>;

/// メモリに残す行数の上限
const MEMORY_LINES: usize = 300;

struct Logger {
    console: LevelFilter,
    file: Option<Mutex<File>>,
    memory: Option<LogLines>,
    start: Instant,
}

fn format_line(r: &Record) -> String {
    match r.level() {
        Level::Error => format!("[エラー] {}", r.args()),
        Level::Warn => format!("[警告] {}", r.args()),
        Level::Info => format!("{}", r.args()),
        _ => format!("  {}", r.args()),
    }
}

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.target().starts_with(env!("CARGO_CRATE_NAME"))
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        if r.level() <= self.console {
            eprintln!("{}", format_line(r));
        }
        if let Some(memory) = self.memory.as_ref().filter(|_| r.level() <= Level::Info) {
            let mut lines = memory.lock().unwrap();
            for l in format_line(r).lines() {
                if lines.len() >= MEMORY_LINES {
                    lines.pop_front();
                }
                lines.push_back(l.to_string());
            }
        }
        if let Some(f) = &self.file {
            let t = self.start.elapsed();
            let _ = writeln!(
                f.lock().unwrap(),
                "{:5}.{:03} {:5} {}",
                t.as_secs(),
                t.subsec_millis(),
                r.level(),
                r.args()
            );
        }
    }

    fn flush(&self) {
        if let Some(f) = &self.file {
            let _ = f.lock().unwrap().flush();
        }
    }
}

pub fn init(console: LevelFilter, file: Option<&Path>) {
    install(console, file, None);
}

/// 画面付き版用: 標準エラーには出さず、Info 以上を memory に残す。
pub fn init_with_memory(file: Option<&Path>, memory: LogLines) {
    install(LevelFilter::Off, file, Some(memory));
}

fn install(console: LevelFilter, file: Option<&Path>, memory: Option<LogLines>) {
    let file = file.and_then(|p| match File::create(p) {
        Ok(f) => Some(Mutex::new(f)),
        Err(e) => {
            let msg = format!("[警告] ログファイル {} を作成できません: {e}", p.display());
            match &memory {
                Some(m) => m.lock().unwrap().push_back(msg),
                None => eprintln!("{msg}"),
            }
            None
        }
    });
    let max = if file.is_some() {
        LevelFilter::Trace
    } else if memory.is_some() {
        LevelFilter::Info
    } else {
        console
    };
    let _ = log::set_boxed_logger(Box::new(Logger {
        console,
        file,
        memory,
        start: Instant::now(),
    }));
    log::set_max_level(max);
}
