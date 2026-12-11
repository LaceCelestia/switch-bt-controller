//! 画面 (標準エラー) とログファイルの両方へ出すロガー。
//! 画面は指定レベルまで、ファイルには HCI のやり取りも含めて全部書く。

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use log::{Level, LevelFilter, Log, Metadata, Record};

struct Logger {
    console: LevelFilter,
    file: Option<Mutex<File>>,
    start: Instant,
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
            match r.level() {
                Level::Error => eprintln!("[エラー] {}", r.args()),
                Level::Warn => eprintln!("[警告] {}", r.args()),
                Level::Info => eprintln!("{}", r.args()),
                _ => eprintln!("  {}", r.args()),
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
    let file = file.and_then(|p| match File::create(p) {
        Ok(f) => Some(Mutex::new(f)),
        Err(e) => {
            eprintln!("[警告] ログファイル {} を作成できません: {e}", p.display());
            None
        }
    });
    let max = if file.is_some() {
        LevelFilter::Trace
    } else {
        console
    };
    let _ = log::set_boxed_logger(Box::new(Logger {
        console,
        file,
        start: Instant::now(),
    }));
    log::set_max_level(max);
}
