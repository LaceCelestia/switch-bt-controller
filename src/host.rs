//! 最小限の Bluetooth Classic ホストスタック。
//!
//! HID デバイスとして Switch とつながるのに必要な部分だけを実装する:
//!   - ACL 接続の受け入れ / 発呼、SSP (Just Works) ペアリング、リンクキー管理
//!   - L2CAP シグナリング (接続・設定・切断・情報要求)
//!   - PSM 1 (SDP)、PSM 0x11 (HID Control)、PSM 0x13 (HID Interrupt)
//!
//! USB から届いたパケットを `on_event` / `on_acl` に渡し、`poll` で結果を受け取る
//! イベント駆動の作りで、内部ではブロックしない。

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::hci::{self, BdAddr, evt, op};
use crate::sdp;

pub const PSM_SDP: u16 = 0x0001;
pub const PSM_HID_CONTROL: u16 = 0x0011;
pub const PSM_HID_INTERRUPT: u16 = 0x0013;

const CID_SIGNALING: u16 = 0x0001;
const DEFAULT_MTU: u16 = 672;

mod sig {
    pub const COMMAND_REJECT: u8 = 0x01;
    pub const CONNECTION_REQUEST: u8 = 0x02;
    pub const CONNECTION_RESPONSE: u8 = 0x03;
    pub const CONFIGURE_REQUEST: u8 = 0x04;
    pub const CONFIGURE_RESPONSE: u8 = 0x05;
    pub const DISCONNECTION_REQUEST: u8 = 0x06;
    pub const DISCONNECTION_RESPONSE: u8 = 0x07;
    pub const ECHO_REQUEST: u8 = 0x08;
    pub const ECHO_RESPONSE: u8 = 0x09;
    pub const INFORMATION_REQUEST: u8 = 0x0A;
    pub const INFORMATION_RESPONSE: u8 = 0x0B;
}

pub trait Transport {
    fn send_command(&self, pkt: &[u8]) -> Result<()>;
    fn send_acl(&self, pkt: &[u8]) -> Result<()>;
}

/// 初期化時にコントローラーから読み出した情報。
#[derive(Clone, Debug)]
pub struct ControllerInfo {
    pub addr: BdAddr,
    /// ACL データパケット 1 個に載せられる最大バイト数
    pub acl_mtu: usize,
    /// コントローラーが同時に抱えられる ACL パケット数
    pub acl_pkts: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HostEvent {
    /// ACL リンクが張られた
    Connected {
        peer: BdAddr,
        incoming: bool,
    },
    /// 発呼 (再接続) に失敗した
    ConnectFailed {
        status: u8,
    },
    /// 認証に失敗した (リンクキーが合わない等)
    AuthFailed {
        status: u8,
    },
    /// ペアリングが完了しリンクキーを受け取った
    LinkKey {
        peer: BdAddr,
        key: [u8; 16],
    },
    /// HID の Control / Interrupt 両チャンネルが開いた
    HidOpen {
        peer: BdAddr,
    },
    /// Interrupt チャンネルで受信したデータ (Switch からの出力レポート)
    Interrupt(Vec<u8>),
    /// Control チャンネルで受信したデータ
    Control(Vec<u8>),
    Disconnected {
        reason: u8,
    },
}

struct Channel {
    psm: u16,
    local_cid: u16,
    remote_cid: u16,
    /// 相手の設定要求に応答済み
    remote_cfg_done: bool,
    /// こちらの設定要求に成功応答をもらった
    local_cfg_done: bool,
    cfg_req_sent: bool,
    open: bool,
    /// 相手が受け取れる最大サイズ
    remote_mtu: u16,
}

struct Conn {
    handle: u16,
    peer: BdAddr,
    /// こちらから発呼した接続か
    initiator: bool,
    encrypted: bool,
    l2cap_started: bool,
    hid_reported: bool,
    channels: Vec<Channel>,
    /// 受信中の L2CAP フレーム (ACL 断片の組み立て用)
    rx: Vec<u8>,
    /// 送信済みでまだ完了通知が来ていない ACL パケット数
    outstanding: usize,
    /// 相手が IO Capability Response で示した認証要件
    remote_auth_req: Option<u8>,
}

pub struct Host {
    t: Box<dyn Transport>,
    pub info: ControllerInfo,
    /// ペアリング待ち受け中は保存済みリンクキーを使わず、必ず新規ペアリングする
    pub pairing_mode: bool,
    /// SDP の PnP 情報に載せるプロダクト ID (既定は Pro Controller)
    pub product_id: u16,
    link_keys: HashMap<BdAddr, [u8; 16]>,
    cmd_credits: u8,
    cmd_queue: VecDeque<Vec<u8>>,
    acl_credits: usize,
    acl_queue: VecDeque<Vec<u8>>,
    conn: Option<Conn>,
    connecting: Option<BdAddr>,
    next_cid: u16,
    next_sig_id: u8,
    events: VecDeque<HostEvent>,
    /// 送信に失敗した場合のエラー (メインループが拾って終了する)
    pub fatal: Option<String>,
    /// 振動の指示をログに書いた時刻と、それ以降に省いた数
    rumble_logged: Option<Instant>,
    rumble_skipped: u32,
}

fn le16(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

impl Host {
    pub fn new(t: Box<dyn Transport>, info: ControllerInfo) -> Host {
        let acl_credits = info.acl_pkts.max(1);
        Host {
            t,
            info,
            pairing_mode: false,
            product_id: 0x2009,
            link_keys: HashMap::new(),
            cmd_credits: 1,
            cmd_queue: VecDeque::new(),
            acl_credits,
            acl_queue: VecDeque::new(),
            conn: None,
            connecting: None,
            next_cid: 0x0040,
            next_sig_id: 1,
            events: VecDeque::new(),
            fatal: None,
            rumble_logged: None,
            rumble_skipped: 0,
        }
    }

    /// 受け取った HID レポートを詳細ログに書く。
    /// Switch は振動の指示 (0x10) を絶えず送ってくる。全部書くとログが際限なく大きくなるので、
    /// 1 秒に 1 個だけ書き、その間に省いた数を添える。
    fn trace_hid_in(&mut self, payload: &[u8]) {
        if !log::log_enabled!(log::Level::Trace) {
            return;
        }
        if !payload.starts_with(&[0xA2, 0x10]) {
            log::trace!("HID< {:02X?}", payload);
            return;
        }
        let now = Instant::now();
        if self
            .rumble_logged
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1))
        {
            self.rumble_skipped += 1;
            return;
        }
        match std::mem::take(&mut self.rumble_skipped) {
            0 => log::trace!("HID< {:02X?}", payload),
            n => log::trace!("HID< {:02X?} (この前の振動の指示 {n} 個は省略)", payload),
        }
        self.rumble_logged = Some(now);
    }

    pub fn poll(&mut self) -> Option<HostEvent> {
        self.events.pop_front()
    }

    pub fn set_link_key(&mut self, peer: BdAddr, key: [u8; 16]) {
        self.link_keys.insert(peer, key);
    }

    pub fn is_connected(&self) -> bool {
        self.conn.is_some()
    }

    pub fn is_connecting(&self) -> bool {
        self.connecting.is_some()
    }

    pub fn hid_open(&self) -> bool {
        self.conn.as_ref().is_some_and(|c| c.hid_reported)
    }

    // ---------------------------------------------------------------- HCI コマンド

    fn cmd(&mut self, opcode: u16, params: &[u8]) {
        self.cmd_queue.push_back(hci::command(opcode, params));
        self.flush_cmds();
    }

    fn flush_cmds(&mut self) {
        while self.cmd_credits > 0 {
            let Some(pkt) = self.cmd_queue.pop_front() else {
                return;
            };
            if pkt[..2] == op::LINK_KEY_REQUEST_REPLY.to_le_bytes() {
                log::trace!("HCI> CMD {:02X?} (リンクキーは伏せています)", &pkt[..9]);
            } else {
                log::trace!("HCI> CMD {:02X?}", pkt);
            }
            self.cmd_credits -= 1;
            if let Err(e) = self.t.send_command(&pkt) {
                self.fatal = Some(e.to_string());
                return;
            }
        }
    }

    /// 0: 無効, 2: 接続のみ受け付け, 3: 検出可能 + 接続受け付け
    pub fn set_scan(&mut self, mode: u8) {
        self.cmd(op::WRITE_SCAN_ENABLE, &[mode]);
    }

    /// ペアリング済みの相手へこちらから接続する。
    pub fn connect(&mut self, peer: BdAddr) {
        if self.conn.is_some() || self.connecting.is_some() {
            return;
        }
        self.connecting = Some(peer);
        let mut p = peer.0.to_vec();
        p.extend_from_slice(&0xCC18u16.to_le_bytes()); // DM1/DH1/DM3/DH3/DM5/DH5
        p.push(0x01); // page scan repetition mode R1
        p.push(0x00);
        p.extend_from_slice(&0u16.to_le_bytes()); // clock offset 不明
        p.push(0x01); // ロールスイッチ許可
        self.cmd(op::CREATE_CONNECTION, &p);
    }

    pub fn disconnect(&mut self) {
        if let Some(c) = &self.conn {
            let mut p = c.handle.to_le_bytes().to_vec();
            p.push(0x13);
            self.cmd(op::DISCONNECT, &p);
        }
    }

    /// ドングルを取り出す (リンクはそのまま。使い直すときは初期化からやり直す)。
    pub fn into_transport(self) -> Box<dyn Transport> {
        self.t
    }

    /// 終了時にドングルをリセットして、リンクや検出可能状態を片付ける。
    pub fn shutdown(&mut self) {
        let _ = self.t.send_command(&hci::command(op::RESET, &[]));
    }

    // ---------------------------------------------------------------- HCI イベント

    pub fn on_event(&mut self, e: &[u8]) {
        if e.len() < 2 || e.len() < 2 + e[1] as usize {
            log::warn!("短すぎる HCI イベント: {:02X?}", e);
            return;
        }
        let code = e[0];
        let p = &e[2..2 + e[1] as usize];
        match code {
            evt::NUMBER_OF_COMPLETED_PACKETS => {}
            evt::LINK_KEY_NOTIFICATION => {
                log::trace!(
                    "HCI< EVT {:02X?} (リンクキーは伏せています)",
                    &e[..e.len().min(8)]
                )
            }
            _ => log::trace!("HCI< EVT {:02X?}", e),
        }
        match code {
            evt::COMMAND_COMPLETE if p.len() >= 3 => {
                self.cmd_credits = p[0];
                let opcode = le16(p, 1);
                if let Some(&status) = p.get(3).filter(|s| **s != 0) {
                    log::warn!(
                        "コマンド 0x{opcode:04X} が失敗: 0x{status:02X} ({})",
                        hci::status_name(status)
                    );
                }
                self.flush_cmds();
            }
            evt::COMMAND_STATUS if p.len() >= 4 => {
                let status = p[0];
                self.cmd_credits = p[1];
                let opcode = le16(p, 2);
                if status != 0 {
                    self.on_command_failed(opcode, status);
                }
                self.flush_cmds();
            }
            evt::CONNECTION_REQUEST if p.len() >= 10 => {
                let peer = BdAddr::from_slice(p);
                let link_type = p[9];
                if link_type == 0x01 && self.conn.is_none() && self.connecting.is_none() {
                    log::info!("{peer} から接続要求");
                    let mut r = peer.0.to_vec();
                    r.push(0x01); // スレーブのまま (Switch がマスター)
                    self.cmd(op::ACCEPT_CONNECTION_REQUEST, &r);
                } else {
                    let mut r = peer.0.to_vec();
                    r.push(0x0D);
                    self.cmd(op::REJECT_CONNECTION_REQUEST, &r);
                }
            }
            evt::CONNECTION_COMPLETE if p.len() >= 11 => {
                let status = p[0];
                let handle = le16(p, 1) & 0x0FFF;
                let peer = BdAddr::from_slice(&p[3..]);
                let initiator = self.connecting == Some(peer);
                if initiator {
                    self.connecting = None;
                }
                if status != 0 {
                    if initiator {
                        self.events.push_back(HostEvent::ConnectFailed { status });
                    } else {
                        log::warn!("接続の確立に失敗: {}", hci::status_name(status));
                    }
                    return;
                }
                if p[9] != 0x01 || self.conn.is_some() {
                    return;
                }
                self.conn = Some(Conn {
                    handle,
                    peer,
                    initiator,
                    encrypted: false,
                    l2cap_started: false,
                    hid_reported: false,
                    channels: Vec::new(),
                    rx: Vec::new(),
                    outstanding: 0,
                    remote_auth_req: None,
                });
                self.set_scan(0);
                self.events.push_back(HostEvent::Connected {
                    peer,
                    incoming: !initiator,
                });
                if initiator {
                    // 再接続時はこちらから認証 → 暗号化 → L2CAP の順に進める
                    self.cmd(op::AUTHENTICATION_REQUESTED, &handle.to_le_bytes());
                }
            }
            evt::DISCONNECTION_COMPLETE if p.len() >= 4 => {
                let handle = le16(p, 1) & 0x0FFF;
                if p[0] == 0 && self.conn.as_ref().is_some_and(|c| c.handle == handle) {
                    let c = self.conn.take().unwrap();
                    // 未完了のパケット分のクレジットは切断で戻ってくる
                    self.acl_credits =
                        (self.acl_credits + c.outstanding).min(self.info.acl_pkts.max(1));
                    self.acl_queue.clear();
                    self.events
                        .push_back(HostEvent::Disconnected { reason: p[3] });
                }
            }
            evt::AUTHENTICATION_COMPLETE if p.len() >= 3 => {
                let status = p[0];
                let Some(c) = self.conn.as_ref() else { return };
                if !c.initiator {
                    return;
                }
                if status != 0 {
                    self.events.push_back(HostEvent::AuthFailed { status });
                    self.disconnect();
                } else if c.encrypted {
                    self.start_l2cap();
                } else {
                    let mut r = c.handle.to_le_bytes().to_vec();
                    r.push(0x01);
                    self.cmd(op::SET_CONNECTION_ENCRYPTION, &r);
                }
            }
            evt::ENCRYPTION_CHANGE if p.len() >= 4 => {
                let (status, enabled) = (p[0], p[3]);
                if let Some(c) = self.conn.as_mut() {
                    if status == 0 {
                        c.encrypted = enabled != 0;
                        log::debug!("暗号化: {}", if c.encrypted { "有効" } else { "無効" });
                    }
                    if c.initiator {
                        self.start_l2cap();
                    }
                }
            }
            evt::NUMBER_OF_COMPLETED_PACKETS if !p.is_empty() => {
                let n = p[0] as usize;
                for i in 0..n {
                    if p.len() < 1 + 4 * (i + 1) {
                        break;
                    }
                    let handle = le16(p, 1 + 4 * i) & 0x0FFF;
                    let count = le16(p, 3 + 4 * i) as usize;
                    if let Some(c) = self.conn.as_mut().filter(|c| c.handle == handle) {
                        let done = count.min(c.outstanding);
                        c.outstanding -= done;
                        self.acl_credits += done;
                    }
                }
                self.flush_acl();
            }
            evt::LINK_KEY_REQUEST if p.len() >= 6 => {
                let peer = BdAddr::from_slice(p);
                match self.link_keys.get(&peer).filter(|_| !self.pairing_mode) {
                    Some(key) => {
                        log::debug!("{peer} 用の保存済みリンクキーを返します");
                        let mut r = peer.0.to_vec();
                        r.extend_from_slice(key);
                        self.cmd(op::LINK_KEY_REQUEST_REPLY, &r);
                    }
                    None => {
                        log::debug!("{peer} 用のリンクキーなし → 新規ペアリング");
                        self.cmd(op::LINK_KEY_REQUEST_NEGATIVE_REPLY, &peer.0);
                    }
                }
            }
            evt::LINK_KEY_NOTIFICATION if p.len() >= 22 => {
                let peer = BdAddr::from_slice(p);
                let mut key = [0u8; 16];
                key.copy_from_slice(&p[6..22]);
                self.link_keys.insert(peer, key);
                self.events.push_back(HostEvent::LinkKey { peer, key });
            }
            evt::IO_CAPABILITY_RESPONSE if p.len() >= 9 => {
                if let Some(c) = self.conn.as_mut() {
                    c.remote_auth_req = Some(p[8]);
                }
            }
            evt::IO_CAPABILITY_REQUEST if p.len() >= 6 => {
                // NoInputNoOutput (Just Works)。認証要件は相手に合わせ、MITM 保護だけ外す。
                let auth = self
                    .conn
                    .as_ref()
                    .and_then(|c| c.remote_auth_req)
                    .map(|a| a & !1)
                    .unwrap_or(0x04);
                let mut r = p[..6].to_vec();
                r.extend_from_slice(&[0x03, 0x00, auth]);
                self.cmd(op::IO_CAPABILITY_REQUEST_REPLY, &r);
            }
            evt::USER_CONFIRMATION_REQUEST if p.len() >= 6 => {
                self.cmd(op::USER_CONFIRMATION_REQUEST_REPLY, &p[..6]);
            }
            evt::USER_PASSKEY_REQUEST if p.len() >= 6 => {
                self.cmd(op::USER_PASSKEY_REQUEST_NEGATIVE_REPLY, &p[..6]);
            }
            evt::PIN_CODE_REQUEST if p.len() >= 6 => {
                log::warn!("旧式の PIN ペアリングを要求されました (非対応のため拒否します)");
                self.cmd(op::PIN_CODE_REQUEST_NEGATIVE_REPLY, &p[..6]);
            }
            evt::SIMPLE_PAIRING_COMPLETE if !p.is_empty() => {
                if p[0] != 0 {
                    log::warn!(
                        "ペアリング失敗: 0x{:02X} ({})",
                        p[0],
                        hci::status_name(p[0])
                    );
                }
            }
            evt::ROLE_CHANGE if p.len() >= 8 => {
                let role = if p[7] == 0 {
                    "マスター"
                } else {
                    "スレーブ"
                };
                match p[0] {
                    0 => log::debug!("ロール変更: {role}"),
                    // 起きた直後の Switch 2 で見たことがある。Switch 2 が接続を切り、つなぎ直すと成功した
                    status => log::debug!(
                        "ロール変更に失敗: {} (0x{status:02X})。{role}のまま",
                        hci::status_name(status)
                    ),
                }
            }
            evt::MODE_CHANGE if p.len() >= 6 => {
                let mode = match p[3] {
                    0 => "アクティブ",
                    2 => "スニフ",
                    _ => "その他",
                };
                log::debug!("リンクモード変更: {mode} (間隔 {} スロット)", le16(p, 4));
            }
            evt::HARDWARE_ERROR => {
                log::error!(
                    "コントローラーがハードウェアエラーを報告しました: {:02X?}",
                    p
                );
            }
            _ => {}
        }
    }

    fn on_command_failed(&mut self, opcode: u16, status: u8) {
        log::warn!(
            "コマンド 0x{opcode:04X} が失敗: 0x{status:02X} ({})",
            hci::status_name(status)
        );
        match opcode {
            op::CREATE_CONNECTION => {
                if self.connecting.take().is_some() {
                    self.events.push_back(HostEvent::ConnectFailed { status });
                }
            }
            // 既に相手側が認証・暗号化を済ませている場合などは、そのまま L2CAP へ進む
            op::AUTHENTICATION_REQUESTED | op::SET_CONNECTION_ENCRYPTION
                if self.conn.as_ref().is_some_and(|c| c.initiator) =>
            {
                self.start_l2cap();
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- ACL / L2CAP

    fn flush_acl(&mut self) {
        while self.acl_credits > 0 {
            let Some(pkt) = self.acl_queue.pop_front() else {
                return;
            };
            self.acl_credits -= 1;
            if let Some(c) = self.conn.as_mut() {
                c.outstanding += 1;
            }
            if let Err(e) = self.t.send_acl(&pkt) {
                self.fatal = Some(e.to_string());
                return;
            }
        }
    }

    fn send_l2cap(&mut self, cid: u16, payload: &[u8]) {
        let Some(c) = self.conn.as_ref() else { return };
        let handle = c.handle;
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        frame.extend_from_slice(&cid.to_le_bytes());
        frame.extend_from_slice(payload);
        let mtu = self.info.acl_mtu.max(27);
        for (i, chunk) in frame.chunks(mtu).enumerate() {
            // PB フラグ: 最初の断片は 0b10、続きは 0b01
            let flags: u16 = if i == 0 { 0b10 } else { 0b01 };
            let mut pkt = Vec::with_capacity(4 + chunk.len());
            pkt.extend_from_slice(&(handle | (flags << 12)).to_le_bytes());
            pkt.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
            pkt.extend_from_slice(chunk);
            self.acl_queue.push_back(pkt);
        }
        self.flush_acl();
    }

    /// HID Interrupt チャンネルへ入力レポートを送る。
    /// `droppable` が真のときは、送信待ちが溜まっていれば捨てる (定期レポート用)。
    pub fn send_interrupt(&mut self, data: &[u8], droppable: bool) -> bool {
        let Some(cid) = self
            .channel_by_psm(PSM_HID_INTERRUPT)
            .filter(|c| c.open)
            .map(|c| c.remote_cid)
        else {
            return false;
        };
        if droppable {
            // 送信が詰まっているとき (スニフ間隔が長い等) に古いレポートを溜め込むと
            // 入力が遅れて届くので、未送信が 2 個以上あれば今回の分は捨てる
            let backlog = self.conn.as_ref().map_or(0, |c| c.outstanding);
            if self.acl_credits == 0 || !self.acl_queue.is_empty() || backlog >= 2 {
                return false;
            }
        } else {
            log::trace!("HID> {:02X?}", data);
        }
        self.send_l2cap(cid, data);
        true
    }

    fn channel_by_psm(&self, psm: u16) -> Option<&Channel> {
        self.conn.as_ref()?.channels.iter().find(|c| c.psm == psm)
    }

    fn channel_mut(&mut self, local_cid: u16) -> Option<&mut Channel> {
        self.conn
            .as_mut()?
            .channels
            .iter_mut()
            .find(|c| c.local_cid == local_cid)
    }

    pub fn on_acl(&mut self, pkt: &[u8]) {
        if pkt.len() < 4 {
            return;
        }
        let hf = le16(pkt, 0);
        let handle = hf & 0x0FFF;
        let pb = (hf >> 12) & 0x3;
        let len = le16(pkt, 2) as usize;
        let Some(data) = pkt.get(4..4 + len) else {
            return;
        };
        let Some(c) = self.conn.as_mut().filter(|c| c.handle == handle) else {
            return;
        };
        if pb == 0b01 {
            if c.rx.is_empty() {
                return; // 先頭を取りこぼした続きの断片
            }
            c.rx.extend_from_slice(data);
        } else {
            c.rx.clear();
            c.rx.extend_from_slice(data);
        }
        if c.rx.len() < 4 {
            return;
        }
        let l2len = le16(&c.rx, 0) as usize;
        if c.rx.len() < 4 + l2len {
            return;
        }
        let frame = std::mem::take(&mut c.rx);
        let cid = le16(&frame, 2);
        let payload = &frame[4..4 + l2len];
        if cid == CID_SIGNALING {
            log::trace!("L2CAP< SIG {:02X?}", payload);
            self.on_signaling(payload);
        } else {
            self.on_channel_data(cid, payload);
        }
    }

    fn on_channel_data(&mut self, cid: u16, payload: &[u8]) {
        let Some((psm, remote_cid, remote_mtu)) = self
            .channel_mut(cid)
            .map(|c| (c.psm, c.remote_cid, c.remote_mtu))
        else {
            log::debug!("未知の CID 0x{cid:04X} 宛てのデータを無視");
            return;
        };
        match psm {
            PSM_SDP => {
                log::trace!("SDP< {:02X?}", payload);
                if let Some(rsp) =
                    sdp::handle_request(payload, remote_mtu as usize, self.product_id)
                {
                    log::trace!("SDP> {:02X?}", rsp);
                    self.send_l2cap(remote_cid, &rsp);
                }
            }
            PSM_HID_INTERRUPT => {
                self.trace_hid_in(payload);
                self.events
                    .push_back(HostEvent::Interrupt(payload.to_vec()));
            }
            PSM_HID_CONTROL => {
                log::trace!("HIDCTL< {:02X?}", payload);
                self.events.push_back(HostEvent::Control(payload.to_vec()));
            }
            _ => {}
        }
    }

    fn send_sig(&mut self, code: u8, id: u8, data: &[u8]) {
        let mut p = Vec::with_capacity(4 + data.len());
        p.push(code);
        p.push(id);
        p.extend_from_slice(&(data.len() as u16).to_le_bytes());
        p.extend_from_slice(data);
        log::trace!("L2CAP> SIG {:02X?}", p);
        self.send_l2cap(CID_SIGNALING, &p);
    }

    fn new_sig_id(&mut self) -> u8 {
        let id = self.next_sig_id;
        self.next_sig_id = if id == 0xFF { 1 } else { id + 1 };
        id
    }

    fn alloc_cid(&mut self) -> u16 {
        let cid = self.next_cid;
        self.next_cid = if cid >= 0xFFF0 { 0x0040 } else { cid + 1 };
        cid
    }

    /// 発呼側として HID Control チャンネルから順に開く。
    fn start_l2cap(&mut self) {
        let Some(c) = self.conn.as_mut() else { return };
        if c.l2cap_started {
            return;
        }
        c.l2cap_started = true;
        self.l2cap_connect(PSM_HID_CONTROL);
    }

    fn l2cap_connect(&mut self, psm: u16) {
        let local_cid = self.alloc_cid();
        let Some(c) = self.conn.as_mut() else { return };
        c.channels.push(Channel {
            psm,
            local_cid,
            remote_cid: 0,
            remote_cfg_done: false,
            local_cfg_done: false,
            cfg_req_sent: false,
            open: false,
            remote_mtu: DEFAULT_MTU,
        });
        let id = self.new_sig_id();
        let mut d = psm.to_le_bytes().to_vec();
        d.extend_from_slice(&local_cid.to_le_bytes());
        self.send_sig(sig::CONNECTION_REQUEST, id, &d);
    }

    fn send_config_request(&mut self, local_cid: u16) {
        let Some(ch) = self.channel_mut(local_cid) else {
            return;
        };
        if ch.cfg_req_sent {
            return;
        }
        ch.cfg_req_sent = true;
        let remote_cid = ch.remote_cid;
        let id = self.new_sig_id();
        // オプションなし = 既定値 (MTU 672, Basic モード)
        let mut d = remote_cid.to_le_bytes().to_vec();
        d.extend_from_slice(&0u16.to_le_bytes());
        self.send_sig(sig::CONFIGURE_REQUEST, id, &d);
    }

    fn check_open(&mut self, local_cid: u16) {
        let Some(ch) = self.channel_mut(local_cid) else {
            return;
        };
        if ch.open || !(ch.local_cfg_done && ch.remote_cfg_done) {
            return;
        }
        ch.open = true;
        let psm = ch.psm;
        log::debug!("L2CAP チャンネル開通: PSM 0x{psm:04X}");
        let Some(c) = self.conn.as_mut() else { return };
        let is_open = |c: &Conn, psm: u16| c.channels.iter().any(|ch| ch.psm == psm && ch.open);
        let has = |c: &Conn, psm: u16| c.channels.iter().any(|ch| ch.psm == psm);
        if psm == PSM_HID_CONTROL && c.initiator && !has(c, PSM_HID_INTERRUPT) {
            self.l2cap_connect(PSM_HID_INTERRUPT);
            return;
        }
        if !c.hid_reported && is_open(c, PSM_HID_CONTROL) && is_open(c, PSM_HID_INTERRUPT) {
            c.hid_reported = true;
            let peer = c.peer;
            self.events.push_back(HostEvent::HidOpen { peer });
        }
    }

    fn on_signaling(&mut self, mut buf: &[u8]) {
        // 1 フレームに複数のコマンドが入っていることがある
        while buf.len() >= 4 {
            let (code, id) = (buf[0], buf[1]);
            let len = le16(buf, 2) as usize;
            let Some(d) = buf.get(4..4 + len) else { return };
            self.on_sig_command(code, id, d);
            buf = &buf[4 + len..];
        }
    }

    fn on_sig_command(&mut self, code: u8, id: u8, d: &[u8]) {
        match code {
            sig::CONNECTION_REQUEST if d.len() >= 4 => {
                let psm = le16(d, 0);
                let scid = le16(d, 2);
                let supported = matches!(psm, PSM_SDP | PSM_HID_CONTROL | PSM_HID_INTERRUPT);
                let duplicate = psm != PSM_SDP && self.channel_by_psm(psm).is_some();
                if !supported || duplicate {
                    // result 2: PSM 非対応, 4: リソース不足
                    let result: u16 = if supported { 4 } else { 2 };
                    let mut r = vec![0, 0];
                    r.extend_from_slice(&scid.to_le_bytes());
                    r.extend_from_slice(&result.to_le_bytes());
                    r.extend_from_slice(&0u16.to_le_bytes());
                    self.send_sig(sig::CONNECTION_RESPONSE, id, &r);
                    return;
                }
                log::debug!("L2CAP 接続要求: PSM 0x{psm:04X}");
                let local_cid = self.alloc_cid();
                let Some(c) = self.conn.as_mut() else { return };
                c.channels.push(Channel {
                    psm,
                    local_cid,
                    remote_cid: scid,
                    remote_cfg_done: false,
                    local_cfg_done: false,
                    cfg_req_sent: false,
                    open: false,
                    remote_mtu: DEFAULT_MTU,
                });
                let mut r = local_cid.to_le_bytes().to_vec();
                r.extend_from_slice(&scid.to_le_bytes());
                r.extend_from_slice(&[0, 0, 0, 0]); // 成功
                self.send_sig(sig::CONNECTION_RESPONSE, id, &r);
                self.send_config_request(local_cid);
            }
            sig::CONNECTION_RESPONSE if d.len() >= 8 => {
                let (dcid, scid, result) = (le16(d, 0), le16(d, 2), le16(d, 4));
                match result {
                    0 => {
                        if let Some(ch) = self.channel_mut(scid) {
                            ch.remote_cid = dcid;
                            self.send_config_request(scid);
                        }
                    }
                    1 => {} // 保留。続報を待つ
                    _ => {
                        log::warn!("L2CAP 接続が拒否されました (result {result})");
                        if let Some(c) = self.conn.as_mut() {
                            c.channels.retain(|ch| ch.local_cid != scid);
                        }
                        self.disconnect();
                    }
                }
            }
            sig::CONFIGURE_REQUEST if d.len() >= 4 => {
                let dcid = le16(d, 0);
                let mut mtu = DEFAULT_MTU;
                let mut opts = &d[4..];
                while opts.len() >= 2 {
                    let (ty, len) = (opts[0] & 0x7F, opts[1] as usize);
                    let Some(val) = opts.get(2..2 + len) else {
                        break;
                    };
                    if ty == 0x01 && len == 2 {
                        mtu = le16(val, 0);
                    }
                    opts = &opts[2 + len..];
                }
                let Some(ch) = self.channel_mut(dcid) else {
                    // 存在しない CID 宛て: Command Reject (invalid CID)
                    let mut r = 2u16.to_le_bytes().to_vec();
                    r.extend_from_slice(&dcid.to_le_bytes());
                    r.extend_from_slice(&0u16.to_le_bytes());
                    self.send_sig(sig::COMMAND_REJECT, id, &r);
                    return;
                };
                ch.remote_mtu = mtu.max(48);
                ch.remote_cfg_done = true;
                let remote_cid = ch.remote_cid;
                let mut r = remote_cid.to_le_bytes().to_vec();
                r.extend_from_slice(&0u16.to_le_bytes()); // flags
                r.extend_from_slice(&0u16.to_le_bytes()); // result: 成功
                r.extend_from_slice(&[0x01, 0x02]);
                r.extend_from_slice(&mtu.to_le_bytes());
                self.send_sig(sig::CONFIGURE_RESPONSE, id, &r);
                self.send_config_request(dcid);
                self.check_open(dcid);
            }
            sig::CONFIGURE_RESPONSE if d.len() >= 6 => {
                let (scid, result) = (le16(d, 0), le16(d, 4));
                if result != 0 {
                    log::warn!("L2CAP 設定要求が受け入れられませんでした (result {result})");
                }
                if let Some(ch) = self.channel_mut(scid) {
                    ch.local_cfg_done = true;
                }
                self.check_open(scid);
            }
            sig::DISCONNECTION_REQUEST if d.len() >= 4 => {
                let dcid = le16(d, 0);
                let psm = self.channel_mut(dcid).map(|ch| ch.psm);
                if let Some(c) = self.conn.as_mut() {
                    c.channels.retain(|ch| ch.local_cid != dcid);
                }
                self.send_sig(sig::DISCONNECTION_RESPONSE, id, &d[..4]);
                // HID チャンネルを閉じられたら、リンクごと切って最初からやり直す
                if matches!(psm, Some(PSM_HID_CONTROL | PSM_HID_INTERRUPT)) {
                    log::info!("Switch が HID チャンネルを閉じました");
                    self.disconnect();
                }
            }
            sig::ECHO_REQUEST => self.send_sig(sig::ECHO_RESPONSE, id, d),
            sig::INFORMATION_REQUEST if d.len() >= 2 => {
                let ty = le16(d, 0);
                let mut r = ty.to_le_bytes().to_vec();
                match ty {
                    // 拡張機能マスク: 固定チャンネルのみ
                    0x0002 => {
                        r.extend_from_slice(&0u16.to_le_bytes());
                        r.extend_from_slice(&0x0000_0080u32.to_le_bytes());
                    }
                    // 固定チャンネル: シグナリングのみ
                    0x0003 => {
                        r.extend_from_slice(&0u16.to_le_bytes());
                        r.extend_from_slice(&[0x02, 0, 0, 0, 0, 0, 0, 0]);
                    }
                    _ => r.extend_from_slice(&1u16.to_le_bytes()), // 非対応
                }
                self.send_sig(sig::INFORMATION_RESPONSE, id, &r);
            }
            sig::COMMAND_REJECT => log::warn!("L2CAP Command Reject を受信: {:02X?}", d),
            sig::DISCONNECTION_RESPONSE | sig::ECHO_RESPONSE | sig::INFORMATION_RESPONSE => {}
            _ => {
                // 理解できないコマンド
                self.send_sig(sig::COMMAND_REJECT, id, &0u16.to_le_bytes());
            }
        }
    }
}
