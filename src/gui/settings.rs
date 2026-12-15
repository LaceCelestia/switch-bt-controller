//! 画面付き版の設定 (exe と同じ場所の gui-settings.txt)。

use std::path::Path;

use switch_bt_controller::procon::Kind;
use switch_bt_controller::usb;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub kind: Kind,
    /// 使うドングル。None なら自動
    pub device: Option<(u16, u16)>,
    /// 他のウィンドウが前面でもキーボードを使う
    pub background_keys: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            kind: Kind::Pro,
            device: None,
            background_keys: false,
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
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        format!(
            "controller = {}\ndevice = {}\nbackground-keys = {}\n",
            self.kind.slug(),
            match self.device {
                Some((v, p)) => format!("{v:04X}:{p:04X}"),
                None => "auto".to_string(),
            },
            self.background_keys as u8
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
        for s in [
            Settings::default(),
            Settings {
                kind: Kind::JoyConL,
                device: Some((0x2357, 0x0604)),
                background_keys: true,
            },
        ] {
            assert_eq!(Settings::parse(&s.to_text()), s, "{}", s.to_text());
        }
        // 壊れた行は無視する
        let s = Settings::parse("controller = wii\ndevice = hoge\nxxx\nbackground-keys = 1\n");
        assert_eq!(
            s,
            Settings {
                background_keys: true,
                ..Settings::default()
            }
        );
    }
}
