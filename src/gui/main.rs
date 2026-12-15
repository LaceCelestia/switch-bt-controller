//! 画面付き版 (switch-bt-controller-gui)。
//! ダブルクリックで起動し、接続・キーコンフィグ・入力の確認を 1 つのウィンドウで行う。

// 配布用のビルドでは、黒いコンソール画面を出さない
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod labels;
mod session;
mod settings;
#[cfg(test)]
mod tests;
mod worker;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;

use switch_bt_controller::logger::{self, LogLines};
use switch_bt_controller::{engine, files};

use crate::app::{DeviceEntry, GuiApp, Lister, SelfTest};
use crate::session::Starter;

const TITLE: &str = "Switch BT Controller";

const USAGE: &str = "\
switch-bt-controller-gui: 画面付き版。オプション無しで起動してください。

動作確認用のオプション:
  --fake-engine     ドングルも Switch も使わず、接続の進み方だけをまねる
  --self-test       画面を出して一通り動かし、自動で閉じる (成功なら終了コード 0)
  --fake-pad NAME   そのゲームパッド (dualsense または dualshock4) がつながっているものとして表示する
  --data-dir PATH   設定・割り当て・ログを置く場所 (既定は exe と同じ場所)";

struct Args {
    fake_engine: bool,
    self_test: bool,
    /// つながっているものとして扱うパッドの (VID, PID)
    fake_pad: Option<(u16, u16)>,
    data_dir: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        fake_engine: false,
        self_test: false,
        fake_pad: None,
        data_dir: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--fake-engine" => args.fake_engine = true,
            "--self-test" => args.self_test = true,
            "--fake-pad" => {
                args.fake_pad = Some(match it.next().as_deref() {
                    Some("dualsense") => (0x054C, 0x0CE6),
                    Some("dualshock4") => (0x054C, 0x09CC),
                    _ => {
                        return Err(format!(
                            "--fake-pad には dualsense か dualshock4 を指定してください\n\n{USAGE}"
                        ));
                    }
                });
            }
            "--data-dir" => {
                let dir = it.next().ok_or("--data-dir には場所を指定してください")?;
                args.data_dir = Some(PathBuf::from(dir));
            }
            other => return Err(format!("不明なオプション: {other}\n\n{USAGE}")),
        }
    }
    Ok(args)
}

/// コンソールが無いので、起動できないときはダイアログで知らせる。
#[cfg(windows)]
fn alert(text: &str) {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            window: *mut c_void,
            text: *const u16,
            caption: *const u16,
            kind: u32,
        ) -> i32;
    }
    const MB_ICONERROR: u32 = 0x10;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            wide(TITLE).as_ptr(),
            MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn alert(text: &str) {
    eprintln!("{text}");
}

/// Windows に入っている日本語フォントを読み込む。
#[cfg(windows)]
fn japanese_font() -> Option<(&'static str, Vec<u8>)> {
    let windows = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let dir = PathBuf::from(windows).join("Fonts");
    ["YuGothM.ttc", "meiryo.ttc", "msgothic.ttc"]
        .into_iter()
        .find_map(|name| Some((name, std::fs::read(dir.join(name)).ok()?)))
}

#[cfg(not(windows))]
fn japanese_font() -> Option<(&'static str, Vec<u8>)> {
    None
}

/// 日本語を表示できるようにし、文字の大きさと間隔を整える。
pub fn setup_style(ctx: &egui::Context) {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    use egui::{FontData, FontFamily, FontId, TextStyle};

    if let Some((name, bytes)) = japanese_font() {
        log::debug!("font: {name}");
        ctx.add_font(FontInsert {
            name: name.to_string(),
            data: FontData::from_owned(bytes),
            families: [FontFamily::Proportional, FontFamily::Monospace]
                .into_iter()
                .map(|family| InsertFontFamily {
                    family,
                    priority: FontPriority::Lowest,
                })
                .collect(),
        });
    }
    // 上で読めなかった場合や、それ以外の文字は OS のフォントから探す
    ctx.add_font_provider(Arc::new(
        egui_system_font_provider::SystemFontProvider::new().with_locale(Some("ja")),
    ));
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (
                TextStyle::Small,
                FontId::new(11.5, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(14.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Heading,
                FontId::new(19.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            ),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 5.0);
        style.spacing.button_padding = egui::vec2(8.0, 3.0);
    });
}

/// 動作確認用の、偽のデバイス一覧 (PC 内蔵の Bluetooth と専用ドングル)。
fn fake_devices() -> Vec<DeviceEntry> {
    vec![
        DeviceEntry {
            id: (0x0E8D, 0x0717),
            name: "Wireless_Device".to_string(),
            usable: false,
        },
        DeviceEntry {
            id: (0x2357, 0x0604),
            name: "TP-Link UB500 Adapter".to_string(),
            usable: true,
        },
    ]
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            alert(&e);
            std::process::exit(2);
        }
    };
    let base = args.data_dir.clone().unwrap_or_else(files::base_dir);
    let logs = LogLines::default();
    logger::init_with_memory(
        Some(&base.join("switch-bt-controller-gui.log")),
        logs.clone(),
    );
    log::debug!("switch-bt-controller-gui {}", env!("CARGO_PKG_VERSION"));
    std::panic::set_hook(Box::new(|info| {
        log::error!("内部エラー: {info}");
        log::logger().flush();
        alert(&format!(
            "内部エラーで終了します。\n{info}\n\n詳細は switch-bt-controller-gui.log にあります。"
        ));
    }));
    engine::raise_timer_resolution();

    let passed = Arc::new(AtomicBool::new(false));
    let received = Arc::new(Mutex::new(Vec::new()));
    let fake = args.fake_engine || args.self_test;
    let fake_pad = args.fake_pad;
    let starter: Starter = if fake {
        let (received, step) = (
            received.clone(),
            Duration::from_millis(if args.self_test { 100 } else { 1500 }),
        );
        Box::new(move |opts| session::fake(opts, step, received.clone()))
    } else {
        Box::new(session::real)
    };
    let lister: Lister = if fake {
        Box::new(|| Ok(fake_devices()))
    } else {
        Box::new(app::real_devices)
    };
    let self_test = args
        .self_test
        .then(|| SelfTest::new(passed.clone(), received));
    if args.self_test {
        // 画面が出ないまま固まった場合でも、必ず終わるようにする
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(90));
            log::error!("self-test: 失敗 (画面が出ないまま時間切れ)");
            log::logger().flush();
            std::process::exit(3);
        });
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([1000.0, 680.0])
            .with_min_inner_size([880.0, 540.0]),
        centered: true,
        ..Default::default()
    };
    let result = eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            setup_style(&cc.egui_ctx);
            let mut app = GuiApp::new(base, logs, starter, lister);
            app.self_test = self_test;
            worker::spawn(app.shared(), fake_pad);
            Ok(Box::new(app))
        }),
    );
    log::logger().flush();
    if let Err(e) = result {
        log::error!("画面を初期化できません: {e}");
        log::logger().flush();
        if !args.self_test {
            alert(&format!(
                "画面を初期化できませんでした。\n{e}\n\nグラフィックドライバを更新しても直らないときは、コマンドライン版 (switch-bt-controller.exe) を使ってください。"
            ));
        }
        std::process::exit(1);
    }
    if args.self_test && !passed.load(Ordering::Relaxed) {
        std::process::exit(1);
    }
}
