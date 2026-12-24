//! 設定やログなど、exe と同じ場所に置くファイルの場所と読み込み。

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};

use crate::mapping::{self, Mapping};
use crate::procon::Kind;
use crate::setup;

/// exe と同じ場所 (設定やログの既定の置き場)。
pub fn base_dir() -> PathBuf {
    setup::default_search_dirs()
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Joy-Con はファイル名に種類を入れ、Pro Controller や左右を同時に動かしても混ざらないようにする。
pub fn suffix(kind: Kind) -> String {
    match kind {
        Kind::Pro => String::new(),
        _ => format!("-{}", kind.slug()),
    }
}

/// ペアリング情報の既定の保存先。
pub fn pairing_path(base: &Path, kind: Kind) -> PathBuf {
    base.join(format!("pairing{}.txt", suffix(kind)))
}

/// スリープから起こすときにまねるコントローラーの、既定の保存先 (コントローラーの種類によらず 1 つ)。
pub fn wake_path(base: &Path) -> PathBuf {
    base.join("wake-controller.txt")
}

/// 詳細ログの既定の出力先。
pub fn log_path(base: &Path, kind: Kind) -> PathBuf {
    base.join(format!("switch-bt-controller{}.log", suffix(kind)))
}

/// 割り当てファイルの既定の場所。
pub fn mapping_path(base: &Path, kind: Kind) -> PathBuf {
    base.join(format!("mapping{}.txt", suffix(kind)))
}

/// 割り当てファイルを読む。無ければ既定の割り当てを使う。
/// 戻り値は (割り当て, ファイルがあったか)。
pub fn load_mapping(path: &Path, kind: Kind, sideways: bool) -> Result<(Mapping, bool)> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let map = mapping::decode_text(&bytes)
                .and_then(|text| Mapping::parse(&text, kind))
                .map_err(|e| anyhow!("割り当てファイル {}: {e}", path.display()))?;
            Ok((map, true))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok((Mapping::default_for(kind, sideways), false))
        }
        Err(e) => Err(anyhow!(
            "割り当てファイル {} を読めません: {e}",
            path.display()
        )),
    }
}
