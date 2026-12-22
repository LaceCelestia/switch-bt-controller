//! 状態が変わったことを画面へ知らせる口。
//!
//! 画面は何も起きていない間は描き直さず、入力や接続の状態が変わったときだけここから起こされる。

use std::sync::{Arc, Mutex};

type Callback = Arc<dyn Fn() + Send + Sync>;

/// 知らせる先を後から差し替えられる呼び鈴。複製しても同じ呼び鈴を指す。
#[derive(Clone, Default)]
pub struct Notifier(Arc<Mutex<Option<Callback>>>);

impl Notifier {
    /// 知らせる先を決める (画面なら「描き直して」と頼む関数)。
    pub fn set(&self, callback: impl Fn() + Send + Sync + 'static) {
        *self.0.lock().unwrap() = Some(Arc::new(callback));
    }

    /// 状態が変わったことを知らせる。知らせる先が無ければ何もしない。
    pub fn notify(&self) {
        // 呼び出しの最中は鍵を持たない (呼ばれた側が別の鍵を取っても絡まない)
        let callback = self.0.lock().unwrap().clone();
        if let Some(callback) = callback {
            callback();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[test]
    fn clones_ring_the_same_bell() {
        let notifier = Notifier::default();
        notifier.notify();
        let count = Arc::new(AtomicU32::new(0));
        let seen = count.clone();
        let other = notifier.clone();
        other.set(move || {
            seen.fetch_add(1, Ordering::Relaxed);
        });
        notifier.notify();
        other.notify();
        assert_eq!(count.load(Ordering::Relaxed), 2);
    }
}
