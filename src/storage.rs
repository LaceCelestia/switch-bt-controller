//! ペアリング情報 (Switch のアドレスとリンクキー) と、起こすときにまねるコントローラーの保存。

use std::path::Path;

use anyhow::{Context, Result};

use crate::hci::BdAddr;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Pairing {
    /// ペアリングしたときのドングルのアドレス
    pub adapter: BdAddr,
    pub switch: BdAddr,
    pub link_key: [u8; 16],
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn unhex16(s: &str) -> Option<[u8; 16]> {
    let s = s.trim();
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// `名前=値` の並びから値を取り出す。# で始まる行は読まない。
fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim())
}

impl Pairing {
    pub fn to_text(&self) -> String {
        format!(
            "# switch-bt-controller のペアリング情報。リンクキーは秘密情報なので共有しないでください。\nadapter={}\nswitch={}\nlink_key={}\n",
            self.adapter,
            self.switch,
            hex(&self.link_key)
        )
    }

    pub fn from_text(text: &str) -> Option<Pairing> {
        Some(Pairing {
            adapter: BdAddr::parse(value(text, "adapter")?)?,
            switch: BdAddr::parse(value(text, "switch")?)?,
            link_key: unhex16(value(text, "link_key")?)?,
        })
    }

    pub fn load(path: &Path) -> Option<Pairing> {
        Pairing::from_text(&std::fs::read_to_string(path).ok()?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        std::fs::write(path, self.to_text())
            .with_context(|| format!("{} に保存できません", path.display()))
    }
}

/// プロコン2 の製品番号 (ベンダーは任天堂 = 0x057E)
pub const PRO_CONTROLLER_2: u16 = 0x2069;

/// スリープ中の Switch 2 を起こすときに、信号をまねるコントローラー。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WakeController {
    pub addr: BdAddr,
    /// 製品番号
    pub product: u16,
}

impl WakeController {
    /// アドレスだけを指定して登録する。製品番号はプロコン2 のものとする。
    pub fn from_address(text: &str) -> Option<WakeController> {
        let addr = BdAddr::parse(text)?;
        // 全部 0 や全部 F は、実在する機器のアドレスではない
        (addr.0 != [0; 6] && addr.0 != [0xFF; 6]).then_some(WakeController {
            addr,
            product: PRO_CONTROLLER_2,
        })
    }

    /// コントローラーの種類の呼び名。
    pub fn product_name(&self) -> String {
        match self.product {
            0x2066 => "Joy-Con 2 (R)".to_string(),
            0x2067 => "Joy-Con 2 (L)".to_string(),
            PRO_CONTROLLER_2 => "プロコン2".to_string(),
            0x2073 => "ゲームキューブ コントローラー (Switch 2 用)".to_string(),
            other => format!("Switch 2 用コントローラー ({other:04X})"),
        }
    }

    /// 画面や案内に出す説明。アドレスは、どれを登録したか見分けられるだけの末尾 2 バイトだけを出す
    /// (画面の写真などから、全体が知られないように)。
    pub fn label(&self) -> String {
        let b = self.addr.to_be_bytes();
        format!("{} (末尾 {:02X}:{:02X})", self.product_name(), b[4], b[5])
    }

    pub fn to_text(&self) -> String {
        format!(
            "# スリープ中の Switch 2 を起こすときに、信号をまねるコントローラー。\n\
             # このアドレスと Switch 2 のアドレスが分かると本体を起こせるので、公開しないでください。\n\
             controller={}\nproduct={:04X}\n",
            self.addr, self.product
        )
    }

    pub fn from_text(text: &str) -> Option<WakeController> {
        let mut c = WakeController::from_address(value(text, "controller")?)?;
        if let Some(product) = value(text, "product") {
            c.product = u16::from_str_radix(product, 16).ok()?;
        }
        Some(c)
    }

    pub fn load(path: &Path) -> Option<WakeController> {
        WakeController::from_text(&std::fs::read_to_string(path).ok()?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        std::fs::write(path, self.to_text())
            .with_context(|| format!("{} に保存できません", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_controller_roundtrip() {
        let c = WakeController::from_address(" 11:22:33:44:55:66 ").unwrap();
        assert_eq!(c.product, PRO_CONTROLLER_2);
        assert_eq!(WakeController::from_text(&c.to_text()), Some(c));
        assert_eq!(c.label(), "プロコン2 (末尾 55:66)");
        assert!(!c.label().contains("11:22"), "アドレス全体は出さない");
        // 製品番号の行が無ければプロコン2。ハイフン区切りでもよい
        let same = WakeController::from_text("controller = 11-22-33-44-55-66").unwrap();
        assert_eq!(same, c);
        let joycon = WakeController {
            product: 0x2066,
            ..c
        };
        assert_eq!(WakeController::from_text(&joycon.to_text()), Some(joycon));
        assert!(joycon.label().starts_with("Joy-Con 2 (R)"));
        for bad in [
            "",
            "controller=",
            "controller=11:22:33:44:55",
            "controller=00:00:00:00:00:00",
            "controller=FF:FF:FF:FF:FF:FF",
            "controller=11:22:33:44:55:66\nproduct=pro",
            "# controller=11:22:33:44:55:66",
        ] {
            assert_eq!(WakeController::from_text(bad), None, "{bad}");
        }
    }

    #[test]
    fn roundtrip() {
        let p = Pairing {
            adapter: BdAddr::parse("00:1A:7D:DA:71:13").unwrap(),
            switch: BdAddr::parse("98:B6:E9:AA:BB:CC").unwrap(),
            link_key: [0xAB; 16],
        };
        assert_eq!(Pairing::from_text(&p.to_text()), Some(p));
        assert_eq!(Pairing::from_text("switch=xx"), None);
    }
}
