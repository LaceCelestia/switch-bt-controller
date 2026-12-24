//! switch-bt-controller: Windows から Nintendo Switch を Bluetooth の Pro Controller / Joy-Con として操作する。
//!
//! 専用の USB Bluetooth ドングルを WinUSB 経由で直接叩き (Windows の Bluetooth スタックは使わない)、
//! HCI / L2CAP / SDP / HID を自前で話す。コマンドライン版 (`switch-bt-controller`) と
//! 画面付き版 (`switch-bt-controller-gui`) がこのライブラリを共有する。
//!
//! 接続と入力のまとめ役は `service` にあり、画面・ローカル API (`http`)・MCP サーバー (`mcp`) が
//! 同じものを使う。

pub mod api;
pub mod console;
pub mod engine;
pub mod files;
pub mod gamepad;
pub mod hci;
pub mod host;
pub mod http;
pub mod logger;
pub mod mapping;
pub mod mcp;
pub mod mixer;
pub mod msg;
pub mod notify;
pub mod play;
pub mod procon;
pub mod realtek;
pub mod sdp;
pub mod service;
pub mod session;
pub mod setup;
pub mod storage;
#[cfg(test)]
mod tests;
pub mod usb;
pub mod wake;
#[cfg(test)]
mod wake_tests;
