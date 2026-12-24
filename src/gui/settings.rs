//! 画面付き版の設定 (exe と同じ場所の gui-settings.txt)。

use std::path::Path;

use eframe::egui::ThemePreference;

use switch_bt_controller::api;
use switch_bt_controller::procon::Kind;
use switch_bt_controller::usb;

/// 画面の配色。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeChoice {
    /// Windows の設定 (アプリのモード) に合わせる
    #[default]
    Auto,
    Dark,
    Light,
}

impl ThemeChoice {
    fn slug(self) -> &'static str {
        match self {
            ThemeChoice::Auto => "auto",
            ThemeChoice::Dark => "dark",
            ThemeChoice::Light => "light",
        }
    }

    pub fn parse(s: &str) -> Option<ThemeChoice> {
        [ThemeChoice::Auto, ThemeChoice::Dark, ThemeChoice::Light]
            .into_iter()
            .find(|t| t.slug() == s)
    }

    pub fn preference(self) -> ThemePreference {
        match self {
            ThemeChoice::Auto => ThemePreference::System,
            ThemeChoice::Dark => ThemePreference::Dark,
            ThemeChoice::Light => ThemePreference::Light,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub kind: Kind,
    /// 使うドングル。None なら自動
    pub device: Option<(u16, u16)>,
    /// 他のウィンドウが前面でもキーボードを使う
    pub background_keys: bool,
    /// AI や外部ツールからの操作を受け付ける (この PC の中からだけ)
    pub api: bool,
    /// その受付に使うポート番号
    pub api_port: u16,
    /// スリープから起こしたあと、A を 1 回押してロック画面を閉じる
    pub wake_unlock: bool,
    pub theme: ThemeChoice,
    /// ログの欄を開いておく
    pub log_open: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            kind: Kind::Pro,
            device: None,
            background_keys: false,
            api: false,
            api_port: api::DEFAULT_PORT,
            wake_unlock: false,
            theme: ThemeChoice::Auto,
            log_open: false,
        }
    }
}

impl Settings {
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "controller" => s.kind = Kind::parse(value).unwrap_or(s.kind),
                "device" => s.device = usb::parse_vid_pid(value),
                "background-keys" => s.background_keys = value == "1",
                "api" => s.api = value == "1",
                "api-port" => s.api_port = value.parse().unwrap_or(s.api_port),
                "wake-unlock" => s.wake_unlock = value == "1",
                "theme" => s.theme = ThemeChoice::parse(value).unwrap_or(s.theme),
                "log" => s.log_open = value == "1",
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        format!(
            "controller = {}\ndevice = {}\nbackground-keys = {}\napi = {}\napi-port = {}\nwake-unlock = {}\ntheme = {}\nlog = {}\n",
            self.kind.slug(),
            match self.device {
                Some((v, p)) => format!("{v:04X}:{p:04X}"),
                None => "auto".to_string(),
            },
            self.background_keys as u8,
            self.api as u8,
            self.api_port,
            self.wake_unlock as u8,
            self.theme.slug(),
            self.log_open as u8,
        )
    }

    /// 読めなければ既定値。
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path)
            .map(|t| Settings::parse(&t))
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Err(e) = std::fs::write(path, self.to_text()) {
            log::warn!("設定を {} に保存できません: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        assert_eq!(Settings::parse(""), Settings::default());
        // 受付は、頼まれるまで開かない
        assert!(!Settings::default().api);
        for s in [
            Settings::default(),
            Settings {
                kind: Kind::JoyConL,
                device: Some((0x2357, 0x0604)),
                background_keys: true,
                api: true,
                api_port: 40000,
                wake_unlock: true,
                theme: ThemeChoice::Light,
                log_open: true,
            },
        ] {
            assert_eq!(Settings::parse(&s.to_text()), s, "{}", s.to_text());
        }
        // 壊れた行は無視する
        let s = Settings::parse(
            "controller = wii\ndevice = hoge\nxxx\nbackground-keys = 1\napi-port = x\ntheme = pink\n",
        );
        assert_eq!(
            s,
            Settings {
                background_keys: true,
                ..Settings::default()
            }
        );
        // 前の版 (0.4) の設定ファイルもそのまま読める
        let old = Settings::parse("controller = joycon-r\ndevice = auto\nbackground-keys = 0\n");
        assert_eq!(
            old,
            Settings {
                kind: Kind::JoyConR,
                ..Settings::default()
            }
        );
    }
}
