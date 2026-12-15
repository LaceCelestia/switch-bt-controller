//! USB HCI トランスポート (WinUSB / libusb 相当を nusb 経由で使う)。
//!
//! Bluetooth USB ドングルの HCI over USB:
//!   - HCI コマンド  : control 転送 (bmRequestType=0x20, bRequest=0)
//!   - HCI イベント  : interrupt IN エンドポイント
//!   - ACL データ    : bulk IN / bulk OUT エンドポイント
//!
//! (SCO 用の isochronous は interface 1 にあるが使わない)

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use nusb::descriptors::TransferType;
use nusb::transfer::{Bulk, ControlOut, ControlType, Direction, In, Interrupt, Out, Recipient};
use nusb::{DeviceInfo, MaybeFuture};

use crate::msg::{Incoming, Msg};

const BT_CLASS: (u8, u8, u8) = (0xE0, 0x01, 0x01);

pub fn is_bluetooth(info: &DeviceInfo) -> bool {
    (info.class(), info.subclass(), info.protocol()) == BT_CLASS
        || info
            .interfaces()
            .any(|i| (i.class(), i.subclass(), i.protocol()) == BT_CLASS)
}

pub fn describe(info: &DeviceInfo) -> String {
    let mut s = format!(
        "{:04X}:{:04X}  {} {}",
        info.vendor_id(),
        info.product_id(),
        info.manufacturer_string().unwrap_or(""),
        info.product_string().unwrap_or("")
    );
    #[cfg(windows)]
    {
        s.push_str(&format!("  [driver: {}]", info.driver().unwrap_or("?")));
    }
    #[cfg(target_os = "linux")]
    {
        s.push_str(&format!(
            "  [bus {} addr {}]",
            info.busnum(),
            info.device_address()
        ));
    }
    s = s.trim_end().to_string();
    s
}

/// このツールから開ける状態か。Windows ではドライバが WinUSB に置き換えられているもの。
/// PC 内蔵の Bluetooth などは Windows のドライバのままなので false になる。
pub fn is_usable(info: &DeviceInfo) -> bool {
    #[cfg(windows)]
    {
        info.driver()
            .is_some_and(|d| d.eq_ignore_ascii_case("winusb"))
    }
    #[cfg(not(windows))]
    {
        let _ = info;
        true
    }
}

/// ドングルの指定が無いときに使うものを選ぶ。usable は見つかった各デバイスが開ける状態か。
/// 開けるものがちょうど 1 個ならそれ、開けるものが無くてもデバイスが 1 個だけならそれ
/// (開くときに「WinUSB に置き換えてください」と案内する)。
pub fn auto_select(usable: &[bool]) -> Result<usize, String> {
    let ready: Vec<usize> = (0..usable.len()).filter(|i| usable[*i]).collect();
    match (usable.len(), ready.as_slice()) {
        (0, _) => Err("Bluetooth USB ドングルが見つかりません (`list` で確認してください)".into()),
        (_, [only]) => Ok(*only),
        (1, _) => Ok(0),
        (_, []) => Err(
            "Bluetooth USB デバイスが複数あり、WinUSB に置き換えたものがありません。専用にするドングルを Zadig で WinUSB に置き換えてください (`list` で一覧表示)"
                .into(),
        ),
        _ => Err(
            "使える Bluetooth USB ドングルが複数あります。--device VID:PID で指定してください (`list` で一覧表示)"
                .into(),
        ),
    }
}

pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    Ok(nusb::list_devices()
        .wait()
        .context("USB デバイスの列挙に失敗しました")?
        .filter(is_bluetooth)
        .collect())
}

/// `VID:PID` 形式の指定を解釈する。
pub fn parse_vid_pid(s: &str) -> Option<(u16, u16)> {
    let (v, p) = s.split_once(':')?;
    Some((
        u16::from_str_radix(v.trim(), 16).ok()?,
        u16::from_str_radix(p.trim(), 16).ok()?,
    ))
}

pub struct UsbTransport {
    iface: nusb::Interface,
    bulk_out: Mutex<nusb::Endpoint<Bulk, Out>>,
    /// 受信スレッドを止める合図
    stop: Arc<AtomicBool>,
    readers: Vec<thread::JoinHandle<()>>,
}

impl Drop for UsbTransport {
    /// 受信スレッドが終わるのを待つ。エンドポイントを握ったままだとドングルが開いたままになり、
    /// 同じプロセスからつなぎ直せない (画面付き版の「切断」→「接続」)。
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

impl UsbTransport {
    pub fn open(select: Option<(u16, u16)>, tx: Sender<Msg>) -> Result<UsbTransport> {
        let devices = list_devices()?;
        let info = match select {
            Some((v, p)) => devices
                .into_iter()
                .find(|d| d.vendor_id() == v && d.product_id() == p)
                .ok_or_else(|| anyhow!("{v:04X}:{p:04X} の Bluetooth デバイスが見つかりません"))?,
            None => {
                let index = auto_select(&devices.iter().map(is_usable).collect::<Vec<_>>())
                    .map_err(|e| anyhow!(e))?;
                devices.into_iter().nth(index).expect("index is in range")
            }
        };
        log::info!("USB デバイス: {}", describe(&info));
        let (vid, pid) = (info.vendor_id(), info.product_id());

        let device = info.open().wait().with_context(|| {
            format!(
                "{vid:04X}:{pid:04X} を開けません。Windows では Zadig でこのドングルのドライバを WinUSB に置き換えてください"
            )
        })?;

        #[cfg(target_os = "linux")]
        let iface = device.detach_and_claim_interface(0).wait();
        #[cfg(not(target_os = "linux"))]
        let iface = device.claim_interface(0).wait();
        let iface = iface.with_context(|| {
            "interface 0 を確保できません。ドライバが WinUSB になっているか、他のプログラムが使用中でないか確認してください"
        })?;

        let desc = iface
            .descriptor()
            .ok_or_else(|| anyhow!("interface 0 のディスクリプタが取得できません"))?;
        let mut evt_ep = None;
        let mut acl_in = None;
        let mut acl_out = None;
        for ep in desc.endpoints() {
            match (ep.transfer_type(), ep.direction()) {
                (TransferType::Interrupt, Direction::In) => evt_ep = Some(ep.address()),
                (TransferType::Bulk, Direction::In) => acl_in = Some(ep.address()),
                (TransferType::Bulk, Direction::Out) => acl_out = Some(ep.address()),
                _ => {}
            }
        }
        let (evt_ep, acl_in, acl_out) = match (evt_ep, acl_in, acl_out) {
            (Some(a), Some(b), Some(c)) => (a, b, c),
            _ => bail!("HCI 用エンドポイント (interrupt IN / bulk IN / bulk OUT) が見つかりません"),
        };
        log::debug!("endpoints: evt={evt_ep:02x} acl_in={acl_in:02x} acl_out={acl_out:02x}");

        let ep_evt = iface.endpoint::<Interrupt, In>(evt_ep)?;
        let ep_acl_in = iface.endpoint::<Bulk, In>(acl_in)?;
        let bulk_out = iface.endpoint::<Bulk, Out>(acl_out)?;

        let stop = Arc::new(AtomicBool::new(false));
        let readers = vec![
            spawn_reader(ep_evt, tx.clone(), Kind::Event, stop.clone()),
            spawn_reader(ep_acl_in, tx, Kind::Acl, stop.clone()),
        ];

        Ok(UsbTransport {
            iface,
            bulk_out: Mutex::new(bulk_out),
            stop,
            readers,
        })
    }
}

impl crate::host::Transport for UsbTransport {
    fn send_command(&self, pkt: &[u8]) -> Result<()> {
        self.iface
            .control_out(
                ControlOut {
                    control_type: ControlType::Class,
                    recipient: Recipient::Device,
                    request: 0,
                    value: 0,
                    index: 0,
                    data: pkt,
                },
                Duration::from_secs(2),
            )
            .wait()
            .map_err(|e| anyhow!("HCI コマンド送信失敗: {e}"))
    }

    fn send_acl(&self, pkt: &[u8]) -> Result<()> {
        let mut ep = self.bulk_out.lock().unwrap();
        let buf = nusb::transfer::Buffer::from(pkt.to_vec());
        let c = ep.transfer_blocking(buf, Duration::from_secs(2));
        c.status.map_err(|e| anyhow!("ACL 送信失敗: {e}"))
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Event,
    Acl,
}

/// USB の転送境界と HCI パケット境界は一致するとは限らないので、
/// ヘッダの長さフィールドで組み立て直す。
struct Reassembler {
    kind: Kind,
    buf: Vec<u8>,
}

impl Reassembler {
    fn push(&mut self, data: &[u8], mut out: impl FnMut(Vec<u8>)) {
        self.buf.extend_from_slice(data);
        loop {
            let (hdr, len) = match self.kind {
                Kind::Event => {
                    if self.buf.len() < 2 {
                        return;
                    }
                    (2, self.buf[1] as usize)
                }
                Kind::Acl => {
                    if self.buf.len() < 4 {
                        return;
                    }
                    (4, u16::from_le_bytes([self.buf[2], self.buf[3]]) as usize)
                }
            };
            if self.buf.len() < hdr + len {
                return;
            }
            let rest = self.buf.split_off(hdr + len);
            let pkt = std::mem::replace(&mut self.buf, rest);
            out(pkt);
        }
    }
}

fn spawn_reader<T: nusb::transfer::BulkOrInterrupt + Send + 'static>(
    mut ep: nusb::Endpoint<T, In>,
    tx: Sender<Msg>,
    kind: Kind,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()>
where
    nusb::Endpoint<T, In>: Send,
{
    thread::Builder::new()
        .name(match kind {
            Kind::Event => "hci-evt".into(),
            Kind::Acl => "hci-acl".into(),
        })
        .spawn(move || {
            let mps = ep.max_packet_size().max(1);
            let len = (1024 / mps).max(1) * mps;
            for _ in 0..4 {
                let buf = ep.allocate(len);
                ep.submit(buf);
            }
            let mut re = Reassembler {
                kind,
                buf: Vec::new(),
            };
            loop {
                // 止める合図を見られるよう、短い間隔で待ち直す
                let Some(c) = ep.wait_next_complete(Duration::from_millis(100)) else {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    continue;
                };
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Err(e) = c.status {
                    let _ = tx.send(Msg::Hci(Incoming::Error(format!("USB 受信エラー: {e}"))));
                    return;
                }
                let data = &c.buffer[..c.actual_len];
                let mut closed = false;
                re.push(data, |pkt| {
                    let m = match kind {
                        Kind::Event => Incoming::Event(pkt),
                        Kind::Acl => Incoming::Acl(pkt),
                    };
                    if tx.send(Msg::Hci(m)).is_err() {
                        closed = true;
                    }
                });
                if closed {
                    return;
                }
                let mut buf = c.buffer;
                buf.clear();
                buf.set_requested_len(len);
                ep.submit(buf);
            }
        })
        .expect("thread spawn")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_only_usable_dongle() {
        // 内蔵 Bluetooth (Windows のドライバのまま) と専用ドングル (WinUSB)
        assert_eq!(auto_select(&[false, true]), Ok(1));
        assert_eq!(auto_select(&[true]), Ok(0));
        // 1 個だけなら、まだ置き換えていなくても選ぶ (開くときに案内が出る)
        assert_eq!(auto_select(&[false]), Ok(0));
        assert!(auto_select(&[]).unwrap_err().contains("見つかりません"));
        assert!(auto_select(&[false, false]).unwrap_err().contains("Zadig"));
        assert!(
            auto_select(&[true, false, true])
                .unwrap_err()
                .contains("--device")
        );
    }

    #[test]
    fn reassemble_split_event() {
        let mut r = Reassembler {
            kind: Kind::Event,
            buf: Vec::new(),
        };
        let mut got = Vec::new();
        r.push(&[0x0E, 0x04, 0x01], |p| got.push(p));
        assert!(got.is_empty());
        r.push(&[0x03, 0x0C, 0x00, 0x13, 0x05], |p| got.push(p));
        assert_eq!(got, vec![vec![0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00]]);
        r.push(&[0x01, 0x01, 0x00, 0x00, 0x00], |p| got.push(p));
        assert_eq!(got.len(), 2);
        assert_eq!(got[1], vec![0x13, 0x05, 0x01, 0x01, 0x00, 0x00, 0x00]);
    }

    #[test]
    fn reassemble_acl() {
        let mut r = Reassembler {
            kind: Kind::Acl,
            buf: Vec::new(),
        };
        let mut got = Vec::new();
        r.push(&[0x01, 0x20, 0x02, 0x00, 0xAA, 0xBB, 0x01, 0x20], |p| {
            got.push(p)
        });
        assert_eq!(got, vec![vec![0x01, 0x20, 0x02, 0x00, 0xAA, 0xBB]]);
        r.push(&[0x00, 0x00], |p| got.push(p));
        assert_eq!(got.len(), 2);
    }
}
