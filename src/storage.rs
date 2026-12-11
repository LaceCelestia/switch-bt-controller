//! ペアリング情報 (Switch のアドレスとリンクキー) の保存。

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
        let get = |key: &str| {
            text.lines()
                .filter(|l| !l.trim_start().starts_with('#'))
                .filter_map(|l| l.split_once('='))
                .find(|(k, _)| k.trim() == key)
                .map(|(_, v)| v.trim().to_string())
        };
        Some(Pairing {
            adapter: BdAddr::parse(&get("adapter")?)?,
            switch: BdAddr::parse(&get("switch")?)?,
            link_key: unhex16(&get("link_key")?)?,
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

#[cfg(test)]
mod tests {
    use super::*;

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
