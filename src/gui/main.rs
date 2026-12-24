//! 画面付き版 (switch-bt-controller-gui)。
//! ダブルクリックで起動し、接続・キーコンフィグ・入力の確認を 1 つのウィンドウで行う。

// 配布用のビルドでは、黒いコンソール画面を出さない
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod clipboard;
mod fonts;
mod labels;
mod pad_view;
mod settings;
#[cfg(test)]
mod tests;
mod theme;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;

use switch_bt_controller::logger::{self, LogLines};
use switch_bt_controller::notify::Notifier;
use switch_bt_controller::service::{self, Lister};
use switch_bt_controller::session::{self, Starter};
use switch_bt_controller::{engine, files, mixer};

use crate::app::{Demo, GuiApp, SelfTest, Shot};

const TITLE: &str = "Switch BT Controller";

const USAGE: &str = "\
switch-bt-controller-gui: 画面付き版。オプション無しで起動してください。

動作確認用のオプション:
  --fake-engine      ドングルも Switch も使わず、接続の進み方だけをまねる
  --self-test        画面を出して一通り動かし、自動で閉じる (成功なら終了コード 0)
  --fake-pad NAME    そのゲームパッド (dualsense または dualshock4) がつながっているものとして表示する
  --data-dir PATH    設定・割り当て・ログを置く場所 (既定は exe と同じ場所)
  --demo             偽の接続につなぎ、いくつか入力を入れた状態にする (見本の画面用)
  --screenshot PATH  画面が落ち着いたら PNG に保存して閉じる
  --size WxH         ウィンドウの大きさ (例: 900x560)
  --zoom N           表示を N 倍に拡大する (例: 2。細かい画像を撮るとき用。ウィンドウも N 倍になる)";

struct Args {
    fake_engine: bool,
    self_test: bool,
    /// つながっているものとして扱うパッドの (VID, PID)
    fake_pad: Option<(u16, u16)>,
    data_dir: Option<PathBuf>,
    demo: bool,
    screenshot: Option<PathBuf>,
    size: [f32; 2],
    zoom: f32,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        fake_engine: false,
        self_test: false,
        fake_pad: None,
        data_dir: None,
        demo: false,
        screenshot: None,
        size: [1240.0, 910.0],
        zoom: 1.0,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--fake-engine" => args.fake_engine = true,
            "--self-test" => args.self_test = true,
            "--demo" => args.demo = true,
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
            "--screenshot" => {
                let path = it
                    .next()
                    .ok_or("--screenshot には保存先を指定してください")?;
                args.screenshot = Some(PathBuf::from(path));
            }
            "--size" => {
                let size = it.next().and_then(|s| {
                    let (w, h) = s.split_once('x')?;
                    Some([w.parse().ok()?, h.parse().ok()?])
                });
                args.size = size.ok_or("--size には 900x560 のように指定してください")?;
            }
            "--zoom" => {
                let zoom = it.next().and_then(|s| s.parse::<f32>().ok());
                args.zoom = zoom
                    .filter(|z| (0.5..=4.0).contains(z))
                    .ok_or("--zoom には 0.5 から 4 の数値を指定してください")?;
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

/// 日本語を表示できるようにし、配色と文字の大きさを決める。
pub fn setup_style(ctx: &egui::Context) {
    fonts::install(ctx);
    theme::apply(ctx);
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
    // ログに行が増えたら、画面に知らせる
    let log_bell = Notifier::default();
    logger::init_with_memory(
        Some(&base.join("switch-bt-controller-gui.log")),
        logs.clone(),
        log_bell.clone(),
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
    let fake = args.fake_engine || args.self_test || args.demo;
    let fake_pad = args.fake_pad;
    let starter: Starter = if fake {
        let (received, step) = (
            received.clone(),
            Duration::from_millis(if args.self_test || args.demo {
                100
            } else {
                1500
            }),
        );
        Box::new(move |opts, notifier| session::fake(opts, notifier, step, received.clone()))
    } else {
        Box::new(session::real)
    };
    let lister: Lister = if fake {
        Box::new(|| Ok(service::fake_devices()))
    } else {
        Box::new(service::real_devices)
    };
    let self_test = args
        .self_test
        .then(|| SelfTest::new(passed.clone(), received));
    let unattended = args.self_test || args.screenshot.is_some();
    if unattended {
        // 画面が出ないまま固まった場合でも、必ず終わるようにする
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(90));
            log::error!("self-test: 失敗 (画面が出ないまま時間切れ)");
            log::logger().flush();
            std::process::exit(3);
        });
    }
    let (demo, screenshot) = (args.demo, args.screenshot.clone());
    let zoom = args.zoom;

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_icon(theme::app_icon())
            .with_inner_size([args.size[0] * zoom, args.size[1] * zoom])
            .with_min_inner_size([900.0 * zoom, 560.0 * zoom]),
        centered: true,
        ..Default::default()
    };
    let result = eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            if zoom != 1.0 {
                cc.egui_ctx.set_zoom_factor(zoom);
            }
            setup_style(&cc.egui_ctx);
            let mut app = GuiApp::new(base, logs, starter, lister);
            app.self_test = self_test;
            app.demo = demo.then(Demo::default);
            app.shot = screenshot.map(Shot::new);
            app.attach(&cc.egui_ctx, &log_bell);
            mixer::spawn(app.shared(), fake_pad);
            Ok(Box::new(app))
        }),
    );
    log::logger().flush();
    if let Err(e) = result {
        log::error!("画面を初期化できません: {e}");
        log::logger().flush();
        if !unattended {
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
