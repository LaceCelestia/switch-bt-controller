//! 画面 (標準エラー) とログファイルの両方へ出すロガー。
//! 画面は指定レベルまで、ファイルには HCI のやり取りも含めて全部書く。
//!
//! ログファイルは大きくなりすぎないよう、一定の大きさを超えたら、それまでの分を
//! 「～.old.log」に移して最初から書き直す (残るのは最大で 2 つ分)。

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::notify::Notifier;

/// 画面に表示するための直近のログ (新しいものが後ろ)。
pub type LogLines = Arc<Mutex<VecDeque<String>>>;

/// メモリに残す行数の上限
const MEMORY_LINES: usize = 300;
/// ログファイル 1 つの大きさの上限
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// ログファイルと、今までに書いた量。
struct FileSink {
    path: PathBuf,
    file: Option<File>,
    written: u64,
    limit: u64,
}

/// それまでの分を移す先 (switch-bt-controller.log なら switch-bt-controller.old.log)。
fn old_path(path: &Path) -> PathBuf {
    path.with_extension("old.log")
}

impl FileSink {
    fn write(&mut self, line: &str) {
        if self.written + line.len() as u64 > self.limit {
            self.rotate();
        }
        // 1 行を 1 回の書き込みで出す (途中で終了しても行が欠けにくく、書き込みの回数も少ない)
        if let Some(file) = &mut self.file
            && file.write_all(line.as_bytes()).is_ok()
        {
            self.written += line.len() as u64;
        }
    }

    fn rotate(&mut self) {
        // Windows では開いているファイルの名前は変えられないので、先に閉じる
        self.file = None;
        let old = old_path(&self.path);
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&self.path, &old);
        self.file = File::create(&self.path).ok();
        self.written = 0;
    }
}

struct Logger {
    console: LevelFilter,
    file: Option<Mutex<FileSink>>,
    memory: Option<(LogLines, Notifier)>,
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
        if let Some((memory, notifier)) = self.memory.as_ref().filter(|_| r.level() <= Level::Info)
        {
            {
                let mut lines = memory.lock().unwrap();
                for l in format_line(r).lines() {
                    if lines.len() >= MEMORY_LINES {
                        lines.pop_front();
                    }
                    lines.push_back(l.to_string());
                }
            }
            // 画面に新しい行を出してもらう
            notifier.notify();
        }
        if let Some(sink) = &self.file {
            let t = self.start.elapsed();
            let line = format!(
                "{:5}.{:03} {:5} {}\n",
                t.as_secs(),
                t.subsec_millis(),
                r.level(),
                r.args()
            );
            sink.lock().unwrap().write(&line);
        }
    }

    fn flush(&self) {
        if let Some(sink) = &self.file
            && let Some(file) = &mut sink.lock().unwrap().file
        {
            let _ = file.flush();
        }
    }
}

pub fn init(console: LevelFilter, file: Option<&Path>) {
    install(console, file, None);
}

/// 画面付き版用: 標準エラーには出さず、Info 以上を memory に残して notifier で知らせる。
pub fn init_with_memory(file: Option<&Path>, memory: LogLines, notifier: Notifier) {
    install(LevelFilter::Off, file, Some((memory, notifier)));
}

fn install(console: LevelFilter, file: Option<&Path>, memory: Option<(LogLines, Notifier)>) {
    let file = file.and_then(|p| match File::create(p) {
        Ok(f) => Some(Mutex::new(FileSink {
            path: p.to_path_buf(),
            file: Some(f),
            written: 0,
            limit: MAX_FILE_BYTES,
        })),
        Err(e) => {
            let msg = format!("[警告] ログファイル {} を作成できません: {e}", p.display());
            match &memory {
                Some((lines, _)) => lines.lock().unwrap().push_back(msg),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_file_is_capped_and_the_previous_part_is_kept() {
        let dir = std::env::temp_dir().join(format!("sbc-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.log");
        let old = old_path(&path);
        assert_eq!(old, dir.join("test.old.log"));
        let mut sink = FileSink {
            path: path.clone(),
            file: Some(File::create(&path).unwrap()),
            written: 0,
            limit: 100,
        };
        let line = format!("{}\n", "x".repeat(39));
        sink.write(&line);
        sink.write(&line);
        assert_eq!(std::fs::read_to_string(&path).unwrap().len(), 80);
        assert!(!old.exists());
        // 上限を超える行は、新しいファイルの先頭に書く
        sink.write(&line);
        assert_eq!(std::fs::read_to_string(&old).unwrap().len(), 80);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), line);
        // 2 回目は、前の「それまでの分」を置き換える
        sink.write(&line);
        sink.write("y\n");
        sink.write(&line);
        assert_eq!(
            std::fs::read_to_string(&old).unwrap(),
            format!("{line}{line}y\n")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), line);
        drop(sink);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
