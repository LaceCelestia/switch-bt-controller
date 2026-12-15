//! コントローラー (ドングル) の初期化。ここだけはコマンド応答を同期的に待つ。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use crate::hci::{self, BdAddr, evt, op};
use crate::host::{ControllerInfo, Transport};
use crate::msg::{ConsoleMsg, Incoming, Msg};
use crate::realtek;

/// Class of Device: Peripheral / Gamepad
pub const DEVICE_CLASS: u32 = 0x00_2508;

pub struct Options {
    /// Bluetooth のデバイス名 ("Pro Controller" など)
    pub name: &'static str,
    pub fw: Option<PathBuf>,
    pub fw_config: Option<PathBuf>,
    /// ファームウェアを探すディレクトリ (exe のある場所など)
    pub search_dirs: Vec<PathBuf>,
}

struct Sync<'a> {
    t: &'a dyn Transport,
    rx: &'a Receiver<Msg>,
}

impl Sync<'_> {
    /// コマンドを送り、Command Complete の戻りパラメータ (ステータス含む) を返す。
    fn cmd_raw(&self, opcode: u16, params: &[u8]) -> Result<Vec<u8>> {
        let pkt = hci::command(opcode, params);
        if opcode != op::RTL_DOWNLOAD {
            log::trace!("HCI> CMD {:02X?}", pkt);
        }
        self.t.send_command(&pkt)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Msg::Hci(Incoming::Event(e))) => {
                    if opcode != op::RTL_DOWNLOAD {
                        log::trace!("HCI< EVT {:02X?}", e);
                    }
                    if e.len() >= 6
                        && e[0] == evt::COMMAND_COMPLETE
                        && u16::from_le_bytes([e[3], e[4]]) == opcode
                    {
                        return Ok(e[5..].to_vec());
                    }
                    if e.len() >= 6
                        && e[0] == evt::COMMAND_STATUS
                        && u16::from_le_bytes([e[4], e[5]]) == opcode
                        && e[2] != 0
                    {
                        return Ok(vec![e[2]]);
                    }
                }
                Ok(Msg::Hci(Incoming::Acl(_))) => {}
                Ok(Msg::Hci(Incoming::Error(s))) => bail!(s),
                Ok(Msg::Console(ConsoleMsg::Quit)) => bail!("中断されました"),
                Ok(Msg::Console(_)) => {}
                Err(RecvTimeoutError::Timeout) => {
                    bail!("HCI コマンド 0x{opcode:04X} の応答がありません (タイムアウト)")
                }
                Err(RecvTimeoutError::Disconnected) => bail!("USB 受信スレッドが終了しました"),
            }
        }
    }

    /// 成功必須のコマンド。ステータスを除いた戻りパラメータを返す。
    fn cmd(&self, opcode: u16, params: &[u8]) -> Result<Vec<u8>> {
        let r = self.cmd_raw(opcode, params)?;
        match r.first() {
            Some(0) => Ok(r[1..].to_vec()),
            Some(&s) => bail!(
                "HCI コマンド 0x{opcode:04X} が失敗しました: 0x{s:02X} ({})",
                hci::status_name(s)
            ),
            None => bail!("HCI コマンド 0x{opcode:04X} の応答が空です"),
        }
    }

    /// 失敗しても続行してよいコマンド。
    fn cmd_optional(&self, opcode: u16, params: &[u8]) {
        if let Err(e) = self.cmd(opcode, params) {
            log::warn!("{e} (続行します)");
        }
    }
}

struct LocalVersion {
    hci_ver: u8,
    hci_rev: u16,
    manufacturer: u16,
    lmp_subver: u16,
}

fn read_local_version(s: &Sync) -> Result<LocalVersion> {
    let r = s.cmd(op::READ_LOCAL_VERSION_INFORMATION, &[])?;
    if r.len() < 8 {
        bail!("Read Local Version の応答が短すぎます");
    }
    Ok(LocalVersion {
        hci_ver: r[0],
        hci_rev: u16::from_le_bytes([r[1], r[2]]),
        manufacturer: u16::from_le_bytes([r[4], r[5]]),
        lmp_subver: u16::from_le_bytes([r[6], r[7]]),
    })
}

fn find_file(explicit: &Option<PathBuf>, dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.clone());
    }
    dirs.iter()
        .flat_map(|d| [d.join("firmware").join(name), d.join(name)])
        .find(|p| p.is_file())
}

fn load_realtek_firmware(s: &Sync, v: &LocalVersion, opts: &Options) -> Result<()> {
    let Some((chip, project_id, prefix)) = realtek::rom_chip(v.lmp_subver, v.hci_rev) else {
        // ファームウェアを読み込んだ後は、抜くか電源が切れるまで ROM とは別の版数を名乗る
        log::debug!(
            "Realtek 製チップ (lmp_subver=0x{:04X}, hci_rev=0x{:04X}) は ROM の状態ではないので、ファームウェアは読み込み済みとして続行します",
            v.lmp_subver,
            v.hci_rev
        );
        return Ok(());
    };
    let fw_name = format!("{prefix}_fw.bin");
    let cfg_name = format!("{prefix}_config.bin");
    let fw_path = find_file(&opts.fw, &opts.search_dirs, &fw_name).ok_or_else(|| {
        anyhow!(
            "{chip} にはファームウェア {fw_name} が必要です。exe と同じ場所の firmware フォルダに置くか、--fw で指定してください"
        )
    })?;
    let fw =
        std::fs::read(&fw_path).with_context(|| format!("{} を読めません", fw_path.display()))?;
    let cfg = match find_file(&opts.fw_config, &opts.search_dirs, &cfg_name) {
        Some(p) => std::fs::read(&p).with_context(|| format!("{} を読めません", p.display()))?,
        None => Vec::new(),
    };

    let r = s.cmd(op::RTL_READ_ROM_VERSION, &[])?;
    let rom_version = *r
        .first()
        .ok_or_else(|| anyhow!("ROM バージョンが読めません"))?;
    log::info!(
        "{chip} (ROM バージョン {rom_version}) にファームウェアを書き込みます: {}",
        fw_path.display()
    );
    let mut image = realtek::extract_patch(&fw, project_id, rom_version)?;
    image.extend_from_slice(&cfg);
    let frags = realtek::download_fragments(&image);
    for (i, f) in frags.iter().enumerate() {
        s.cmd(op::RTL_DOWNLOAD, f)
            .with_context(|| format!("ファームウェア書き込み失敗 ({}/{})", i + 1, frags.len()))?;
    }
    log::info!("ファームウェア書き込み完了 ({} バイト)", image.len());
    Ok(())
}

pub fn init(t: &dyn Transport, rx: &Receiver<Msg>, opts: &Options) -> Result<ControllerInfo> {
    let s = Sync { t, rx };

    s.cmd(op::RESET, &[]).context("HCI Reset に失敗しました")?;
    let mut v = read_local_version(&s)?;
    log::debug!(
        "コントローラー: HCI ver {} rev 0x{:04X}, メーカー 0x{:04X}, LMP subver 0x{:04X}",
        v.hci_ver,
        v.hci_rev,
        v.manufacturer,
        v.lmp_subver
    );

    if v.manufacturer == realtek::MANUFACTURER_REALTEK {
        let was_rom = realtek::rom_chip(v.lmp_subver, v.hci_rev).is_some();
        load_realtek_firmware(&s, &v, opts)?;
        if was_rom {
            s.cmd(op::RESET, &[])
                .context("ファームウェア書き込み後の HCI Reset に失敗しました")?;
            v = read_local_version(&s)?;
            log::debug!(
                "書き込み後: HCI rev 0x{:04X}, LMP subver 0x{:04X}",
                v.hci_rev,
                v.lmp_subver
            );
            if realtek::rom_chip(v.lmp_subver, v.hci_rev).is_some() {
                bail!("ファームウェアを書き込みましたが、チップが ROM 状態のままです");
            }
        }
    }

    let r = s.cmd(op::READ_BD_ADDR, &[])?;
    if r.len() < 6 {
        bail!("Read BD_ADDR の応答が短すぎます");
    }
    let addr = BdAddr::from_slice(&r);

    let r = s.cmd(op::READ_BUFFER_SIZE, &[])?;
    if r.len() < 7 {
        bail!("Read Buffer Size の応答が短すぎます");
    }
    let acl_mtu = u16::from_le_bytes([r[0], r[1]]) as usize;
    let acl_pkts = u16::from_le_bytes([r[3], r[4]]) as usize;
    log::debug!("ACL バッファ: {acl_mtu} バイト x {acl_pkts} 個");
    if acl_mtu == 0 || acl_pkts == 0 {
        bail!("このコントローラーは Bluetooth Classic (BR/EDR) の ACL に対応していないようです");
    }

    // SSP 関連のイベントまで受け取る
    s.cmd(op::SET_EVENT_MASK, &0x3DBF_F807_FFFB_FFFFu64.to_le_bytes())?;
    s.cmd(op::WRITE_SIMPLE_PAIRING_MODE, &[0x01]).context(
        "Secure Simple Pairing を有効にできません (Bluetooth 2.1 以降のドングルが必要です)",
    )?;
    s.cmd_optional(op::WRITE_AUTHENTICATION_ENABLE, &[0x00]);
    // ロールスイッチとスニフモードを許可
    s.cmd_optional(
        op::WRITE_DEFAULT_LINK_POLICY_SETTINGS,
        &0x0005u16.to_le_bytes(),
    );
    s.cmd_optional(op::WRITE_PAGE_TIMEOUT, &0x2000u16.to_le_bytes());

    // Switch から見つけてもらいやすいよう、スキャン間隔を既定 (1.28〜2.56 秒) より短い 640ms にする
    let scan = [0x00, 0x04, 0x12, 0x00];
    s.cmd_optional(op::WRITE_PAGE_SCAN_ACTIVITY, &scan);
    s.cmd_optional(op::WRITE_INQUIRY_SCAN_ACTIVITY, &scan);

    let cod = DEVICE_CLASS.to_le_bytes();
    s.cmd(op::WRITE_CLASS_OF_DEVICE, &cod[..3])?;
    let mut name = [0u8; 248];
    name[..opts.name.len()].copy_from_slice(opts.name.as_bytes());
    s.cmd(op::WRITE_LOCAL_NAME, &name)?;

    // 検索結果に名前が載るよう EIR にも入れておく
    s.cmd_optional(op::WRITE_INQUIRY_MODE, &[0x02]);
    let mut eir = [0u8; 241];
    eir[1] = opts.name.len() as u8 + 1;
    eir[2] = 0x09; // Complete Local Name
    eir[3..3 + opts.name.len()].copy_from_slice(opts.name.as_bytes());
    s.cmd_optional(op::WRITE_EXTENDED_INQUIRY_RESPONSE, &eir);

    Ok(ControllerInfo {
        addr,
        acl_mtu,
        acl_pkts,
    })
}

/// ファームウェアなどを探す既定のディレクトリ (exe の場所とカレント)。
pub fn default_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        dirs.push(d);
    }
    if let Some(d) = std::env::current_dir().ok().filter(|d| !dirs.contains(d)) {
        dirs.push(d);
    }
    dirs
}
