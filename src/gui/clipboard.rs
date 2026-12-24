//! クリップボードとの文字のやり取り。

/// text をクリップボードに入れる。入れられたら true。
#[cfg(windows)]
pub fn copy(text: &str) -> bool {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetActiveWindow() -> *mut c_void;
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, data: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(memory: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(memory: *mut c_void) -> i32;
        fn GlobalFree(memory: *mut c_void) -> *mut c_void;
    }
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 2;

    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        // 他のプログラムがクリップボードを開いている間は開けないので、少し待って試し直す
        let mut opened = false;
        for attempt in 0..10 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if OpenClipboard(GetActiveWindow()) != 0 {
                opened = true;
                break;
            }
        }
        if !opened {
            return false;
        }
        EmptyClipboard();
        let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
        let mut ok = false;
        if !memory.is_null() {
            let to = GlobalLock(memory).cast::<u16>();
            if !to.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), to, wide.len());
                GlobalUnlock(memory);
                // 渡せたら、メモリは Windows のものになる
                ok = !SetClipboardData(CF_UNICODETEXT, memory).is_null();
            }
            if !ok {
                GlobalFree(memory);
            }
        }
        CloseClipboard();
        ok
    }
}

/// Windows 以外は表示の確認にしか使わないので、何もしない。
#[cfg(not(windows))]
pub fn copy(_text: &str) -> bool {
    false
}

/// クリップボードの文字を読む。文字が入っていなければ None。
#[cfg(windows)]
pub fn paste() -> Option<String> {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalLock(memory: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(memory: *mut c_void) -> i32;
        fn GlobalSize(memory: *mut c_void) -> usize;
    }
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let mut text = None;
        let memory = GetClipboardData(CF_UNICODETEXT);
        if !memory.is_null() {
            let from = GlobalLock(memory).cast::<u16>();
            if !from.is_null() {
                let all = std::slice::from_raw_parts(from, GlobalSize(memory) / 2);
                let len = all.iter().position(|c| *c == 0).unwrap_or(all.len());
                text = Some(String::from_utf16_lossy(&all[..len]));
                GlobalUnlock(memory);
            }
        }
        CloseClipboard();
        text
    }
}

#[cfg(not(windows))]
pub fn paste() -> Option<String> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    /// コピーした文字が、そのままクリップボードから読める。
    /// 開発中の PC でクリップボードの中身を消してしまわないよう、CI でだけ実行する。
    #[test]
    fn copied_text_can_be_read_back() {
        if std::env::var_os("SBC_TEST_CLIPBOARD").is_none() {
            eprintln!(
                "クリップボードを書き換えるテストは省略しました (SBC_TEST_CLIPBOARD=1 で実行)"
            );
            return;
        }
        let text =
            "{\n  \"mcpServers\": { \"名前\": \"D:\\\\フォルダ\\\\switch-bt-controller.exe\" }\n}";
        assert!(super::copy(text), "クリップボードに入れられません");
        assert_eq!(super::paste().as_deref(), Some(text));
    }
}
