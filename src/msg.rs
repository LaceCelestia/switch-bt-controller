//! メインループに届くメッセージ。

use crate::procon::Buttons;

pub enum Incoming {
    Event(Vec<u8>),
    Acl(Vec<u8>),
    Error(String),
}

pub enum ConsoleMsg {
    /// ボタンを押す (既に押されているものは維持)
    Press(Buttons),
    /// ボタンを離す
    Release(Buttons),
    /// 押されているボタンをこの組み合わせに置き換える (操作モード)
    SetButtons(Buttons),
    /// スティック位置 (0..=0xFFF, 中心 0x800)
    Stick {
        right: bool,
        x: u16,
        y: u16,
    },
    Status,
    /// ペアリング済みの Switch を起こしてから、つなぎ直す (つながっていないときだけ)。
    /// unlock: つながったあと A を 1 回押して、ロック画面を閉じる
    Wake {
        unlock: bool,
    },
    Quit,
}

pub enum Msg {
    Hci(Incoming),
    Console(ConsoleMsg),
}
