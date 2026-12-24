//! Realtek (RTL8761B 系) ドングル用のファームウェアパッチ読み込み。
//!
//! RTL8761B は電源投入直後は ROM のままで、ホストが毎回 HCI ベンダーコマンドで
//! パッチを流し込む必要がある。ファイル形式と手順は Linux の btrtl ドライバと同じ。

use anyhow::{Result, bail};

use crate::hci::BdAddr;

pub const MANUFACTURER_REALTEK: u16 = 0x005D;
const EPATCH_SIGNATURE: &[u8; 8] = b"Realtech";
const EPATCH_SIGNATURE_V2: &[u8; 8] = b"RTBTCore";
const EXTENSION_SIG: [u8; 4] = [0x51, 0x04, 0xFD, 0x77];
const HEADER_LEN: usize = 14; // signature(8) + fw_version(4) + num_patches(2)
pub const FRAG_LEN: usize = 252;

/// ROM 状態 (パッチ未適用) のチップとして知っている組み合わせ。
/// 戻り値は (チップ名, epatch 内の project id, 既定のファイル名の接頭辞)。
pub fn rom_chip(lmp_subver: u16, hci_rev: u16) -> Option<(&'static str, u8, &'static str)> {
    match (lmp_subver, hci_rev) {
        (0x8761, 0x000B) => Some(("RTL8761B", 14, "rtl8761bu")),
        _ => None,
    }
}

/// epatch (v1) ファイルから、この ROM バージョン向けのパッチ本体を取り出す。
pub fn extract_patch(fw: &[u8], project_id: u8, rom_version: u8) -> Result<Vec<u8>> {
    if fw.len() < HEADER_LEN + EXTENSION_SIG.len() + 3 {
        bail!("ファームウェアファイルが短すぎます");
    }
    if &fw[..8] == EPATCH_SIGNATURE_V2 {
        bail!("epatch v2 形式 (RTBTCore) のファームウェアには対応していません");
    }
    if &fw[..8] != EPATCH_SIGNATURE {
        bail!("Realtek のファームウェアファイルではありません (署名不一致)");
    }
    if fw[fw.len() - 4..] != EXTENSION_SIG {
        bail!("ファームウェア末尾の拡張セクション署名が一致しません");
    }

    // 末尾から命令列をたどって project id を探す。
    let mut pos = fw.len() - EXTENSION_SIG.len();
    let mut found = None;
    while pos >= HEADER_LEN + 3 {
        let opcode = fw[pos - 1];
        let length = fw[pos - 2] as usize;
        let data = fw[pos - 3];
        pos -= 3;
        if opcode == 0xFF {
            break;
        }
        if length == 0 {
            bail!("ファームウェアの拡張セクションが壊れています");
        }
        if opcode == 0 && length == 1 {
            found = Some(data);
            break;
        }
        if pos < length {
            break;
        }
        pos -= length;
    }
    match found {
        Some(id) if id == project_id => {}
        Some(id) => {
            bail!("このファームウェアは別のチップ用です (project id {id}, 期待値 {project_id})")
        }
        None => bail!("ファームウェアから project id が見つかりません"),
    }

    let fw_version = &fw[8..12];
    let num_patches = u16::from_le_bytes([fw[12], fw[13]]) as usize;
    if fw.len() < HEADER_LEN + 8 * num_patches {
        bail!("ファームウェアのパッチテーブルが壊れています");
    }
    let chip_id_base = HEADER_LEN;
    let len_base = chip_id_base + 2 * num_patches;
    let off_base = len_base + 2 * num_patches;
    let mut patch = None;
    for i in 0..num_patches {
        let chip_id = u16::from_le_bytes([fw[chip_id_base + 2 * i], fw[chip_id_base + 2 * i + 1]]);
        if chip_id == rom_version as u16 + 1 {
            let len = u16::from_le_bytes([fw[len_base + 2 * i], fw[len_base + 2 * i + 1]]) as usize;
            let off = u32::from_le_bytes([
                fw[off_base + 4 * i],
                fw[off_base + 4 * i + 1],
                fw[off_base + 4 * i + 2],
                fw[off_base + 4 * i + 3],
            ]) as usize;
            patch = Some((off, len));
            break;
        }
    }
    let Some((off, len)) = patch else {
        bail!("ROM バージョン {rom_version} 用のパッチがファームウェアに含まれていません");
    };
    if len < 4 || off == 0 || off > fw.len() || len > fw.len() - off {
        bail!("ファームウェアのパッチ位置が不正です");
    }
    // 本体の末尾 4 バイトは fw_version で置き換える。
    let mut out = fw[off..off + len - 4].to_vec();
    out.extend_from_slice(fw_version);
    Ok(out)
}

/// 設定データの目印 (0x8723AB55)
const CONFIG_SIGNATURE: [u8; 4] = [0x55, 0xAB, 0x23, 0x87];
/// 設定の項目のうち、Bluetooth アドレス (このチップでの番号)
const CONFIG_BD_ADDR: u16 = 0x0030;

/// ドングルのアドレスを一時的に変える設定データ。ファームウェアの設定ファイル
/// (rtl8761bu_config.bin) と同じ形で、パッチの後ろに付けて一緒に書き込む。
/// 変わるのはチップのメモリの上だけで、ファームウェアを捨てるか電源が切れると元に戻る。
pub fn address_config(addr: BdAddr) -> Vec<u8> {
    let mut item = CONFIG_BD_ADDR.to_le_bytes().to_vec();
    item.push(addr.0.len() as u8);
    item.extend_from_slice(&addr.0);
    let mut out = CONFIG_SIGNATURE.to_vec();
    out.extend_from_slice(&(item.len() as u16).to_le_bytes());
    out.extend_from_slice(&item);
    out
}

/// ダウンロードコマンド (0xFC20) のパラメータ列に分割する。
/// 各要素は [index, data...]。最後の断片は index の bit7 を立てる。
pub fn download_fragments(image: &[u8]) -> Vec<Vec<u8>> {
    let chunks: Vec<&[u8]> = if image.is_empty() {
        vec![&[][..]]
    } else {
        image.chunks(FRAG_LEN).collect()
    };
    let n = chunks.len();
    let mut j: u8 = 0;
    let mut out = Vec::with_capacity(n);
    for (i, c) in chunks.into_iter().enumerate() {
        let mut index = j;
        j += 1;
        if index == 0x7F {
            j = 1;
        }
        if i == n - 1 {
            index |= 0x80;
        }
        let mut p = Vec::with_capacity(1 + c.len());
        p.push(index);
        p.extend_from_slice(c);
        out.push(p);
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn sample_fw() -> Vec<u8> {
        // ヘッダ + パッチ 2 個 (chip id 1, 2) + 拡張セクション
        let mut fw = Vec::new();
        fw.extend_from_slice(EPATCH_SIGNATURE);
        fw.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]); // fw_version
        fw.extend_from_slice(&2u16.to_le_bytes());
        fw.extend_from_slice(&1u16.to_le_bytes());
        fw.extend_from_slice(&2u16.to_le_bytes());
        fw.extend_from_slice(&8u16.to_le_bytes()); // len 1
        fw.extend_from_slice(&6u16.to_le_bytes()); // len 2
        fw.extend_from_slice(&0x30u32.to_le_bytes());
        fw.extend_from_slice(&0x38u32.to_le_bytes());
        fw.resize(0x30, 0);
        fw.extend_from_slice(&[1, 2, 3, 4, 0xEE, 0xEE, 0xEE, 0xEE]);
        fw.extend_from_slice(&[9, 8, 0xEE, 0xEE, 0xEE, 0xEE]);
        fw.extend_from_slice(&[0xFF, 14, 0x01, 0x00]); // EOF, project id 命令
        fw.extend_from_slice(&EXTENSION_SIG);
        fw
    }

    #[test]
    fn extract() {
        let fw = sample_fw();
        assert_eq!(
            extract_patch(&fw, 14, 0).unwrap(),
            vec![1, 2, 3, 4, 0x11, 0x22, 0x33, 0x44]
        );
        assert_eq!(
            extract_patch(&fw, 14, 1).unwrap(),
            vec![9, 8, 0x11, 0x22, 0x33, 0x44]
        );
        assert!(extract_patch(&fw, 14, 2).is_err());
        assert!(extract_patch(&fw, 3, 0).is_err());
    }

    #[test]
    fn address_config_is_one_item() {
        let addr = BdAddr::parse("11:22:33:44:55:66").unwrap();
        assert_eq!(
            address_config(addr),
            [
                0x55, 0xAB, 0x23, 0x87, // 目印
                0x09, 0x00, // 続きの長さ
                0x30, 0x00, 0x06, // 項目の番号と長さ
                0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // アドレス (逆順)
            ]
        );
    }

    #[test]
    fn fragments() {
        let img = vec![0u8; FRAG_LEN * 2 + 10];
        let f = download_fragments(&img);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0][0], 0);
        assert_eq!(f[1][0], 1);
        assert_eq!(f[2][0], 0x82);
        assert_eq!(f[2].len(), 11);
        // index は 0x7F の次に 1 へ戻る
        let img = vec![0u8; FRAG_LEN * 130];
        let f = download_fragments(&img);
        assert_eq!(f[0x7F][0], 0x7F);
        assert_eq!(f[0x80][0], 1);
        assert_eq!(f[129][0], 0x82);
    }
}

#[cfg(test)]
mod real_file {
    /// 実物のファームウェアで確かめる。RTL_FW=<rtl8761bu_fw.bin のパス> を指定したときだけ動く。
    #[test]
    fn parse_real_firmware() {
        let Ok(path) = std::env::var("RTL_FW") else {
            return;
        };
        let fw = std::fs::read(path).unwrap();
        for rom in 0..2u8 {
            let img = super::extract_patch(&fw, 14, rom).unwrap();
            assert!(img.len() > 1000);
            assert_eq!(img[img.len() - 4..], fw[8..12]);
            let frags = super::download_fragments(&img);
            assert_eq!(frags.iter().map(|f| f.len() - 1).sum::<usize>(), img.len());
            assert_eq!(frags.last().unwrap()[0] & 0x80, 0x80);
            println!("rom {rom}: {} bytes, {} fragments", img.len(), frags.len());
        }
        assert!(super::extract_patch(&fw, 14, 5).is_err());
    }
}
