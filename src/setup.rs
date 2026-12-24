//! コントローラー (ドングル) の初期化。ここだけはコマンド応答を同期的に待つ。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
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

/// コマンドの応答を待つ長さ
const TIMEOUT: Duration = Duration::from_secs(5);
/// 片付けの間に、コマンドの応答を待つ長さ (応答しなくなったドングルを、いつまでも待たない)
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(1);

const INTERRUPTED: &str = "中断されました";

pub struct Options {
    /// Bluetooth のデバイス名 ("Pro Controller" など)
    pub name: &'static str,
    pub fw: Option<PathBuf>,
    pub fw_config: Option<PathBuf>,
    /// ファームウェアを探すディレクトリ (exe のある場所など)
    pub search_dirs: Vec<PathBuf>,
}

/// コマンドを 1 つずつ送って応答を待つ、ドングルとのやり取り。接続を始めるまでの間に使う。
pub struct Link<'a> {
    t: &'a dyn Transport,
    rx: &'a Receiver<Msg>,
    /// やり取りの間に届いた操作 (ボタンなど)。接続を始めてから、届いた順に反映する
    deferred: RefCell<Vec<ConsoleMsg>>,
    /// コマンドの応答を待っている間に届いた LE のイベント
    le_events: RefCell<VecDeque<Vec<u8>>>,
    /// 終了を頼まれた
    quit: Cell<bool>,
    /// 片付けの途中。終了を頼まれていても、最後まで進める
    cleaning: Cell<bool>,
}

impl<'a> Link<'a> {
    pub fn new(t: &'a dyn Transport, rx: &'a Receiver<Msg>) -> Link<'a> {
        Link {
            t,
            rx,
            deferred: RefCell::default(),
            le_events: RefCell::default(),
            quit: Cell::new(false),
            cleaning: Cell::new(false),
        }
    }

    /// やり取りの間に届いて、まだ反映していない操作を取り出す。
    pub fn take_deferred(&self) -> Vec<ConsoleMsg> {
        self.deferred.take()
    }

    /// 終了を頼まれていたらエラーにする。
    pub fn check_quit(&self) -> Result<()> {
        if self.quit.get() {
            bail!(INTERRUPTED);
        }
        Ok(())
    }

    /// 片付けをする。終了を頼まれても途中でやめず、応答は短めに待つ。
    pub fn clean_up<T>(&self, work: impl FnOnce() -> T) -> T {
        let before = self.cleaning.replace(true);
        let result = work();
        self.cleaning.set(before);
        result
    }

    /// 応答を待たずにコマンドを送る。
    pub fn send(&self, opcode: u16, params: &[u8]) -> Result<()> {
        let pkt = hci::command(opcode, params);
        if opcode != op::RTL_DOWNLOAD {
            log::trace!("HCI> CMD {:02X?}", pkt);
        }
        self.t.send_command(&pkt)
    }

    /// 次のイベントを待つ。deadline までに届かなければ None。
    fn next_event(&self, deadline: Instant) -> Result<Option<Vec<u8>>> {
        loop {
            if !self.cleaning.get() {
                self.check_quit()?;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Msg::Hci(Incoming::Event(e))) => return Ok(Some(e)),
                Ok(Msg::Hci(Incoming::Acl(_))) => {}
                Ok(Msg::Hci(Incoming::Error(s))) => bail!(s),
                Ok(Msg::Console(ConsoleMsg::Quit)) => self.quit.set(true),
                Ok(Msg::Console(m)) => self.deferred.borrow_mut().push(m),
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => bail!("USB 受信スレッドが終了しました"),
            }
        }
    }

    /// 次の LE のイベント (LE Meta のパラメータ) を待つ。deadline までに届かなければ None。
    pub fn next_le_event(&self, deadline: Instant) -> Result<Option<Vec<u8>>> {
        if let Some(e) = self.le_events.borrow_mut().pop_front() {
            return Ok(Some(e));
        }
        while Instant::now() < deadline {
            match self.next_event(deadline)? {
                Some(e) => {
                    trace_event(&e);
                    if let Some(p) = le_meta(&e) {
                        return Ok(Some(p.to_vec()));
                    }
                }
                None => break,
            }
        }
        Ok(None)
    }

    /// 溜めてある LE のイベントを捨てる (前のやり取りの残りを、これから待つものと取り違えないように)。
    pub fn forget_le_events(&self) {
        self.le_events.borrow_mut().clear();
    }

    /// コマンドを送り、Command Complete の戻りパラメータ (ステータス含む) を返す。
    fn cmd_raw(&self, opcode: u16, params: &[u8]) -> Result<Vec<u8>> {
        self.send(opcode, params)?;
        let deadline = Instant::now()
            + if self.cleaning.get() {
                CLEANUP_TIMEOUT
            } else {
                TIMEOUT
            };
        while Instant::now() < deadline {
            let Some(e) = self.next_event(deadline)? else {
                break;
            };
            if opcode != op::RTL_DOWNLOAD {
                trace_event(&e);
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
            if let Some(p) = le_meta(&e) {
                self.le_events.borrow_mut().push_back(p.to_vec());
            }
        }
        bail!("HCI コマンド 0x{opcode:04X} の応答がありません (タイムアウト)")
    }

    /// 成功必須のコマンド。ステータスを除いた戻りパラメータを返す。
    pub fn cmd(&self, opcode: u16, params: &[u8]) -> Result<Vec<u8>> {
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

    pub fn read_local_version(&self) -> Result<LocalVersion> {
        let r = self.cmd(op::READ_LOCAL_VERSION_INFORMATION, &[])?;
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

    pub fn read_bd_addr(&self) -> Result<BdAddr> {
        let r = self.cmd(op::READ_BD_ADDR, &[])?;
        if r.len() < 6 {
            bail!("Read BD_ADDR の応答が短すぎます");
        }
        Ok(BdAddr::from_slice(&r))
    }

    /// 書き込んだファームウェアを捨てさせて、電源を入れた直後 (ROM) の状態に戻す。
    /// 設定で変えたアドレスも元に戻る。戻ったことを版数で確かめ、戻っていなければエラーにする。
    pub fn drop_firmware(&self, wait: Duration) -> Result<LocalVersion> {
        // 応答は返らないことがあるので待たない。チップが立ち直るまで待ち、その間に届いたものは読み捨てる
        // (送れたかどうかも、最後に版数を読めば分かる)
        if let Err(e) = self.send(op::RTL_DROP_FIRMWARE, &[]) {
            log::debug!("ファームウェアを捨てるコマンドの送信: {e:#}");
        }
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            if self.next_event(deadline)?.is_none() {
                break;
            }
        }
        self.forget_le_events();
        let v = self.read_local_version()?;
        if v.rom_chip().is_none() {
            bail!(
                "ドングルが ROM の状態に戻りません (LMP subver 0x{:04X}, HCI rev 0x{:04X})",
                v.lmp_subver,
                v.hci_rev
            );
        }
        Ok(v)
    }
}

/// LE Meta イベントなら、そのパラメータ (先頭がイベントの種類)。
fn le_meta(e: &[u8]) -> Option<&[u8]> {
    match e {
        [evt::LE_META, len, rest @ ..] if *len > 0 && rest.len() >= *len as usize => {
            Some(&rest[..*len as usize])
        }
        _ => None,
    }
}

/// 受け取ったイベントを詳細ログに書く。
/// 周りの機器が出している広告は、数が多いうえに他の人の機器のアドレスが入っているので書かない。
fn trace_event(e: &[u8]) {
    if le_meta(e).is_some_and(|p| p[0] == evt::LE_ADVERTISING_REPORT) {
        return;
    }
    log::trace!("HCI< EVT {:02X?}", e);
}

pub struct LocalVersion {
    hci_ver: u8,
    hci_rev: u16,
    pub manufacturer: u16,
    lmp_subver: u16,
}

impl LocalVersion {
    /// ROM の状態 (ファームウェアを書き込む前) の、知っている Realtek 製チップか。
    /// 戻り値は `realtek::rom_chip` と同じ。
    pub fn rom_chip(&self) -> Option<(&'static str, u8, &'static str)> {
        realtek::rom_chip(self.lmp_subver, self.hci_rev)
    }
}

fn find_file(explicit: &Option<PathBuf>, dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.clone());
    }
    dirs.iter()
        .flat_map(|d| [d.join("firmware").join(name), d.join(name)])
        .find(|p| p.is_file())
}

/// ROM の状態の Realtek 製チップにファームウェアを書き込む。ROM の状態でなければ何もしない。
/// config を渡すと、設定ファイルの代わりにその設定を付ける。
pub fn load_realtek_firmware(
    s: &Link,
    v: &LocalVersion,
    opts: &Options,
    config: Option<Vec<u8>>,
) -> Result<()> {
    let Some((chip, project_id, prefix)) = v.rom_chip() else {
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
    let cfg = match (
        config,
        find_file(&opts.fw_config, &opts.search_dirs, &cfg_name),
    ) {
        (Some(config), _) => config,
        (None, Some(p)) => {
            std::fs::read(&p).with_context(|| format!("{} を読めません", p.display()))?
        }
        (None, None) => Vec::new(),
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

pub fn init(s: &Link, opts: &Options) -> Result<ControllerInfo> {
    s.cmd(op::RESET, &[]).context("HCI Reset に失敗しました")?;
    let mut v = s.read_local_version()?;
    log::debug!(
        "コントローラー: HCI ver {} rev 0x{:04X}, メーカー 0x{:04X}, LMP subver 0x{:04X}",
        v.hci_ver,
        v.hci_rev,
        v.manufacturer,
        v.lmp_subver
    );

    if v.manufacturer == realtek::MANUFACTURER_REALTEK {
        let was_rom = v.rom_chip().is_some();
        load_realtek_firmware(s, &v, opts, None)?;
        if was_rom {
            s.cmd(op::RESET, &[])
                .context("ファームウェア書き込み後の HCI Reset に失敗しました")?;
            v = s.read_local_version()?;
            log::debug!(
                "書き込み後: HCI rev 0x{:04X}, LMP subver 0x{:04X}",
                v.hci_rev,
                v.lmp_subver
            );
            if v.rom_chip().is_some() {
                bail!("ファームウェアを書き込みましたが、チップが ROM 状態のままです");
            }
        }
    }

    let addr = s.read_bd_addr()?;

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
    s.cmd(op::SET_EVENT_MASK, &hci::EVENT_MASK.to_le_bytes())?;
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
