//! ホストスタックと Pro Controller 層を、模擬コントローラー + 模擬 Switch でつないで確かめるテスト。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use anyhow::Result;

use crate::hci::{self, BdAddr, evt, op};
use crate::host::{
    ControllerInfo, Host, HostEvent, PSM_HID_CONTROL, PSM_HID_INTERRUPT, PSM_SDP, Transport,
};
use crate::procon::{Kind, ProCon};

#[derive(Default)]
struct Wire {
    cmds: VecDeque<Vec<u8>>,
    acl: VecDeque<Vec<u8>>,
}

struct Mock(Rc<RefCell<Wire>>);

impl Transport for Mock {
    fn send_command(&self, pkt: &[u8]) -> Result<()> {
        self.0.borrow_mut().cmds.push_back(pkt.to_vec());
        Ok(())
    }
    fn send_acl(&self, pkt: &[u8]) -> Result<()> {
        self.0.borrow_mut().acl.push_back(pkt.to_vec());
        Ok(())
    }
}

const HANDLE: u16 = 0x002A;

fn switch_addr() -> BdAddr {
    BdAddr::parse("98:B6:E9:11:22:33").unwrap()
}

fn event(code: u8, params: &[u8]) -> Vec<u8> {
    let mut e = vec![code, params.len() as u8];
    e.extend_from_slice(params);
    e
}

/// 模擬の Bluetooth コントローラー兼 Switch。
struct Rig {
    host: Host,
    wire: Rc<RefCell<Wire>>,
    /// Switch 側が割り当てる CID
    next_cid: u16,
    sig_id: u8,
    /// 組み立て中の L2CAP フレーム
    rx: Vec<u8>,
}

impl Rig {
    fn new(acl_mtu: usize, acl_pkts: usize) -> Rig {
        let wire = Rc::new(RefCell::new(Wire::default()));
        let info = ControllerInfo {
            addr: BdAddr::parse("00:1A:7D:DA:71:13").unwrap(),
            acl_mtu,
            acl_pkts,
        };
        Rig {
            host: Host::new(Box::new(Mock(wire.clone())), info),
            wire,
            next_cid: 0x0080,
            sig_id: 0x10,
            rx: Vec::new(),
        }
    }

    /// ホストが出したコマンドを 1 個取り出し、Command Complete / Status を返してクレジットを戻す。
    fn take_cmd(&mut self) -> (u16, Vec<u8>) {
        let pkt = self
            .wire
            .borrow_mut()
            .cmds
            .pop_front()
            .expect("コマンドが出ていない");
        let opcode = u16::from_le_bytes([pkt[0], pkt[1]]);
        assert_eq!(pkt[2] as usize, pkt.len() - 3);
        let o = opcode.to_le_bytes();
        let async_cmd = matches!(
            opcode,
            op::CREATE_CONNECTION
                | op::ACCEPT_CONNECTION_REQUEST
                | op::AUTHENTICATION_REQUESTED
                | op::SET_CONNECTION_ENCRYPTION
                | op::DISCONNECT
        );
        if async_cmd {
            self.host
                .on_event(&event(evt::COMMAND_STATUS, &[0x00, 0x01, o[0], o[1]]));
        } else {
            self.host
                .on_event(&event(evt::COMMAND_COMPLETE, &[0x01, o[0], o[1], 0x00]));
        }
        (opcode, pkt[3..].to_vec())
    }

    fn expect_cmd(&mut self, opcode: u16) -> Vec<u8> {
        let (got, params) = self.take_cmd();
        assert_eq!(got, opcode, "期待と違うコマンド 0x{got:04X}");
        params
    }

    fn no_cmd(&self) {
        assert!(
            self.wire.borrow().cmds.is_empty(),
            "余計なコマンド: {:02X?}",
            self.wire.borrow().cmds
        );
    }

    fn expect_event(&mut self, want: HostEvent) {
        assert_eq!(self.host.poll(), Some(want));
    }

    /// Switch → ホストへ L2CAP フレームを送る (ACL 1 パケット)。
    fn send_l2cap(&mut self, cid: u16, payload: &[u8]) {
        let mut frame = (payload.len() as u16).to_le_bytes().to_vec();
        frame.extend_from_slice(&cid.to_le_bytes());
        frame.extend_from_slice(payload);
        let mut pkt = (HANDLE | (0b10 << 12)).to_le_bytes().to_vec();
        pkt.extend_from_slice(&(frame.len() as u16).to_le_bytes());
        pkt.extend_from_slice(&frame);
        self.host.on_acl(&pkt);
    }

    fn send_sig(&mut self, code: u8, id: u8, data: &[u8]) {
        let mut p = vec![code, id];
        p.extend_from_slice(&(data.len() as u16).to_le_bytes());
        p.extend_from_slice(data);
        self.send_l2cap(0x0001, &p);
    }

    /// ホスト → Switch の L2CAP フレームを 1 個受け取る。断片は組み立て、送った分の完了通知も返す。
    fn recv_l2cap(&mut self) -> Option<(u16, Vec<u8>)> {
        loop {
            let pkt = self.wire.borrow_mut().acl.pop_front()?;
            let hf = u16::from_le_bytes([pkt[0], pkt[1]]);
            assert_eq!(hf & 0x0FFF, HANDLE);
            let len = u16::from_le_bytes([pkt[2], pkt[3]]) as usize;
            assert_eq!(len, pkt.len() - 4);
            assert!(
                len <= self.host.info.acl_mtu,
                "ACL パケットがバッファより大きい"
            );
            match hf >> 12 {
                0b10 => {
                    assert!(self.rx.is_empty(), "前のフレームが未完");
                    self.rx = pkt[4..].to_vec();
                }
                0b01 => {
                    assert!(!self.rx.is_empty());
                    self.rx.extend_from_slice(&pkt[4..]);
                }
                f => panic!("想定外の PB フラグ {f}"),
            }
            self.complete_packets(1);
            let l2len = u16::from_le_bytes([self.rx[0], self.rx[1]]) as usize;
            assert!(self.rx.len() <= 4 + l2len);
            if self.rx.len() == 4 + l2len {
                let frame = std::mem::take(&mut self.rx);
                return Some((
                    u16::from_le_bytes([frame[2], frame[3]]),
                    frame[4..].to_vec(),
                ));
            }
        }
    }

    fn complete_packets(&mut self, n: u16) {
        let h = HANDLE.to_le_bytes();
        let c = n.to_le_bytes();
        self.host.on_event(&event(
            evt::NUMBER_OF_COMPLETED_PACKETS,
            &[1, h[0], h[1], c[0], c[1]],
        ));
    }

    /// シグナリングコマンドを 1 個受け取る: (code, id, data)
    fn recv_sig(&mut self) -> (u8, u8, Vec<u8>) {
        let (cid, p) = self.recv_l2cap().expect("L2CAP フレームが出ていない");
        assert_eq!(cid, 0x0001);
        let len = u16::from_le_bytes([p[2], p[3]]) as usize;
        assert_eq!(p.len(), 4 + len);
        (p[0], p[1], p[4..].to_vec())
    }

    /// Switch から ACL 接続を張り、SSP ペアリングを済ませる。
    fn incoming_link_with_pairing(&mut self) -> [u8; 16] {
        let peer = switch_addr();
        let mut p = peer.0.to_vec();
        p.extend_from_slice(&[0x04, 0x04, 0x00, 0x01]); // CoD, ACL
        self.host.on_event(&event(evt::CONNECTION_REQUEST, &p));
        let r = self.expect_cmd(op::ACCEPT_CONNECTION_REQUEST);
        assert_eq!(r, [&peer.0[..], &[0x01]].concat());

        self.connection_complete();
        self.expect_event(HostEvent::Connected {
            peer,
            incoming: true,
        });
        assert_eq!(self.expect_cmd(op::WRITE_SCAN_ENABLE), [0]);

        // 保存済みキーがあっても、ペアリングモードでは使わない
        self.host.on_event(&event(evt::LINK_KEY_REQUEST, &peer.0));
        assert_eq!(self.expect_cmd(op::LINK_KEY_REQUEST_NEGATIVE_REPLY), peer.0);

        // 相手の IO Capability: DisplayYesNo, OOB なし, General Bonding + MITM
        self.host.on_event(&event(
            evt::IO_CAPABILITY_RESPONSE,
            &[&peer.0[..], &[0x01, 0x00, 0x05]].concat(),
        ));
        self.host
            .on_event(&event(evt::IO_CAPABILITY_REQUEST, &peer.0));
        let r = self.expect_cmd(op::IO_CAPABILITY_REQUEST_REPLY);
        assert_eq!(r, [&peer.0[..], &[0x03, 0x00, 0x04]].concat());

        self.host.on_event(&event(
            evt::USER_CONFIRMATION_REQUEST,
            &[&peer.0[..], &[1, 2, 3, 4]].concat(),
        ));
        assert_eq!(self.expect_cmd(op::USER_CONFIRMATION_REQUEST_REPLY), peer.0);
        self.host.on_event(&event(
            evt::SIMPLE_PAIRING_COMPLETE,
            &[&[0x00], &peer.0[..]].concat(),
        ));

        let key = [0x5A; 16];
        self.host.on_event(&event(
            evt::LINK_KEY_NOTIFICATION,
            &[&peer.0[..], &key[..], &[0x04]].concat(),
        ));
        self.expect_event(HostEvent::LinkKey { peer, key });
        let h = HANDLE.to_le_bytes();
        self.host
            .on_event(&event(evt::ENCRYPTION_CHANGE, &[0x00, h[0], h[1], 0x01]));
        self.no_cmd();
        key
    }

    fn connection_complete(&mut self) {
        let h = HANDLE.to_le_bytes();
        let mut p = vec![0x00, h[0], h[1]];
        p.extend_from_slice(&switch_addr().0);
        p.extend_from_slice(&[0x01, 0x00]);
        self.host.on_event(&event(evt::CONNECTION_COMPLETE, &p));
    }

    /// Switch 側から L2CAP チャンネルを開く。戻り値は (Switch 側 CID, ホスト側 CID)。
    fn open_channel_from_switch(&mut self, psm: u16, mtu: Option<u16>) -> (u16, u16) {
        let scid = self.next_cid;
        self.next_cid += 1;
        self.sig_id += 1;
        let id = self.sig_id;
        self.send_sig(
            0x02,
            id,
            &[&psm.to_le_bytes()[..], &scid.to_le_bytes()[..]].concat(),
        );

        let (code, rid, d) = self.recv_sig();
        assert_eq!((code, rid), (0x03, id));
        let dcid = u16::from_le_bytes([d[0], d[1]]);
        assert!(dcid >= 0x0040);
        assert_eq!(
            &d[2..],
            &[&scid.to_le_bytes()[..], &[0, 0, 0, 0]].concat()[..]
        );

        // ホストからの設定要求
        let (code, cfg_id, d) = self.recv_sig();
        assert_eq!(code, 0x04);
        assert_eq!(d, [&scid.to_le_bytes()[..], &[0, 0]].concat());
        // Switch 側の設定要求
        self.sig_id += 1;
        let id = self.sig_id;
        let mut req = dcid.to_le_bytes().to_vec();
        req.extend_from_slice(&[0, 0]);
        if let Some(m) = mtu {
            req.extend_from_slice(&[0x01, 0x02]);
            req.extend_from_slice(&m.to_le_bytes());
        }
        self.send_sig(0x04, id, &req);
        let (code, rid, d) = self.recv_sig();
        assert_eq!((code, rid), (0x05, id));
        assert_eq!(
            &d[..6],
            &[&scid.to_le_bytes()[..], &[0, 0, 0, 0]].concat()[..]
        );
        assert_eq!(
            &d[6..],
            &[&[0x01, 0x02], &mtu.unwrap_or(672).to_le_bytes()[..]].concat()[..]
        );
        // 設定応答 (成功)
        self.send_sig(
            0x05,
            cfg_id,
            &[&dcid.to_le_bytes()[..], &[0, 0, 0, 0]].concat(),
        );
        (scid, dcid)
    }
}

fn subcommand(sub: u8, args: &[u8]) -> Vec<u8> {
    let mut d = vec![
        0xA2, 0x01, 0x05, 0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40, sub,
    ];
    d.extend_from_slice(args);
    d.resize(49, 0);
    d
}

#[test]
fn pairing_sdp_and_handshake() {
    let mut rig = Rig::new(310, 10);
    rig.host.pairing_mode = true;
    // 以前のキーが残っていても新規ペアリングになること
    rig.host.set_link_key(switch_addr(), [0x11; 16]);
    rig.host.set_scan(3);
    assert_eq!(rig.expect_cmd(op::WRITE_SCAN_ENABLE), [3]);

    rig.incoming_link_with_pairing();

    // --- SDP: Switch が HID レコードを問い合わせる ---
    let (sdp_scid, sdp_dcid) = rig.open_channel_from_switch(PSM_SDP, Some(256));
    let req = [
        0x06, 0x00, 0x01, 0x00, 0x0F, // ServiceSearchAttributeRequest, tid 1, len 15
        0x35, 0x03, 0x19, 0x11, 0x24, // HID
        0x04, 0x00, // 最大 1024 バイト
        0x35, 0x05, 0x0A, 0x00, 0x00, 0xFF, 0xFF, // 全属性
        0x00,
    ];
    rig.send_l2cap(sdp_dcid, &req);
    let (cid, rsp) = rig.recv_l2cap().unwrap();
    assert_eq!(cid, sdp_scid);
    assert_eq!(rsp[0], 0x07);
    // 相手の MTU (256) に収まり、続きがあること
    assert!(rsp.len() <= 256);
    assert_eq!(rsp[rsp.len() - 3], 2);
    assert!(rig.host.poll().is_none());
    // Switch が SDP チャンネルを閉じる
    rig.send_sig(
        0x06,
        0x30,
        &[&sdp_dcid.to_le_bytes()[..], &sdp_scid.to_le_bytes()[..]].concat(),
    );
    let (code, id, d) = rig.recv_sig();
    assert_eq!((code, id), (0x07, 0x30));
    assert_eq!(
        d,
        [&sdp_dcid.to_le_bytes()[..], &sdp_scid.to_le_bytes()[..]].concat()
    );
    rig.no_cmd();

    // --- HID チャンネル ---
    rig.open_channel_from_switch(PSM_HID_CONTROL, None);
    assert!(rig.host.poll().is_none());
    assert!(!rig.host.hid_open());
    let (itr_scid, itr_dcid) = rig.open_channel_from_switch(PSM_HID_INTERRUPT, None);
    rig.expect_event(HostEvent::HidOpen {
        peer: switch_addr(),
    });
    assert!(rig.host.hid_open());

    // --- Pro Controller のやり取り ---
    let mut pc = ProCon::new(Kind::Pro, rig.host.info.addr.to_be_bytes());
    assert!(rig.host.send_interrupt(&pc.input_report(), true));
    let (cid, data) = rig.recv_l2cap().unwrap();
    assert_eq!(cid, itr_scid);
    assert_eq!(&data[..2], &[0xA1, 0x30]);

    for (sub, args, ack) in [
        (0x02u8, &[][..], 0x82u8),
        (0x08, &[0x00][..], 0x80),
        (0x10, &[0x00, 0x60, 0x00, 0x00, 0x10][..], 0x90),
        (0x03, &[0x30][..], 0x80),
        (0x04, &[][..], 0x83),
        (0x40, &[0x01][..], 0x80),
        (0x48, &[0x01][..], 0x80),
        (0x30, &[0x01][..], 0x80),
    ] {
        rig.send_l2cap(itr_dcid, &subcommand(sub, args));
        let Some(HostEvent::Interrupt(out)) = rig.host.poll() else {
            panic!("出力レポートが届いていない");
        };
        let reply = pc.handle_output(&out).expect("サブコマンド応答");
        assert!(rig.host.send_interrupt(&reply, false));
        let (cid, data) = rig.recv_l2cap().unwrap();
        assert_eq!(cid, itr_scid);
        assert_eq!(&data[..2], &[0xA1, 0x21]);
        assert_eq!((data[14], data[15]), (ack, sub));
        if sub == 0x02 {
            assert_eq!(&data[20..26], &[0x00, 0x1A, 0x7D, 0xDA, 0x71, 0x13]);
        }
    }
    assert!(pc.is_ready());

    // --- 切断 ---
    let h = HANDLE.to_le_bytes();
    rig.host.on_event(&event(
        evt::DISCONNECTION_COMPLETE,
        &[0x00, h[0], h[1], 0x13],
    ));
    rig.expect_event(HostEvent::Disconnected { reason: 0x13 });
    assert!(!rig.host.is_connected());
    assert!(!rig.host.send_interrupt(&pc.input_report(), true));
}

#[test]
fn reconnect_as_initiator() {
    let mut rig = Rig::new(1021, 8);
    let peer = switch_addr();
    let key = [0x77; 16];
    rig.host.set_link_key(peer, key);

    rig.host.connect(peer);
    let p = rig.expect_cmd(op::CREATE_CONNECTION);
    assert_eq!(&p[..6], &peer.0);
    assert_eq!(p.len(), 13);
    assert!(rig.host.is_connecting());
    // 接続中に重ねて呼んでも何も起きない
    rig.host.connect(peer);
    rig.no_cmd();

    rig.connection_complete();
    rig.expect_event(HostEvent::Connected {
        peer,
        incoming: false,
    });
    assert_eq!(rig.expect_cmd(op::WRITE_SCAN_ENABLE), [0]);
    assert_eq!(
        rig.expect_cmd(op::AUTHENTICATION_REQUESTED),
        HANDLE.to_le_bytes()
    );

    rig.host.on_event(&event(evt::LINK_KEY_REQUEST, &peer.0));
    assert_eq!(
        rig.expect_cmd(op::LINK_KEY_REQUEST_REPLY),
        [&peer.0[..], &key[..]].concat()
    );

    let h = HANDLE.to_le_bytes();
    rig.host
        .on_event(&event(evt::AUTHENTICATION_COMPLETE, &[0x00, h[0], h[1]]));
    assert_eq!(
        rig.expect_cmd(op::SET_CONNECTION_ENCRYPTION),
        [h[0], h[1], 0x01]
    );
    // 暗号化が有効になるまで L2CAP は始めない
    assert!(rig.recv_l2cap().is_none());
    rig.host
        .on_event(&event(evt::ENCRYPTION_CHANGE, &[0x00, h[0], h[1], 0x01]));

    // Control → Interrupt の順にホスト側から開く
    for (i, psm) in [PSM_HID_CONTROL, PSM_HID_INTERRUPT].into_iter().enumerate() {
        let (code, id, d) = rig.recv_sig();
        assert_eq!(code, 0x02);
        assert_eq!(u16::from_le_bytes([d[0], d[1]]), psm);
        let host_cid = u16::from_le_bytes([d[2], d[3]]);
        let sw_cid = 0x0090 + i as u16;
        // いったん保留を返してから成功を返す
        let mut rsp = sw_cid.to_le_bytes().to_vec();
        rsp.extend_from_slice(&host_cid.to_le_bytes());
        rig.send_sig(0x03, id, &[&rsp[..], &[1, 0, 2, 0]].concat());
        assert!(rig.recv_l2cap().is_none());
        rig.send_sig(0x03, id, &[&rsp[..], &[0, 0, 0, 0]].concat());

        let (code, cfg_id, d) = rig.recv_sig();
        assert_eq!(code, 0x04);
        assert_eq!(d, [&sw_cid.to_le_bytes()[..], &[0, 0]].concat());
        rig.send_sig(
            0x05,
            cfg_id,
            &[&host_cid.to_le_bytes()[..], &[0, 0, 0, 0]].concat(),
        );
        assert!(rig.host.poll().is_none());
        rig.send_sig(0x04, 0x55, &[&host_cid.to_le_bytes()[..], &[0, 0]].concat());
        let (code, id, _) = rig.recv_sig();
        assert_eq!((code, id), (0x05, 0x55));
    }
    rig.expect_event(HostEvent::HidOpen { peer });
    assert!(rig.recv_l2cap().is_none());
    rig.no_cmd();
}

#[test]
fn connect_failure_and_auth_failure() {
    let mut rig = Rig::new(310, 4);
    let peer = switch_addr();
    rig.host.set_link_key(peer, [1; 16]);

    // Page Timeout
    rig.host.connect(peer);
    rig.expect_cmd(op::CREATE_CONNECTION);
    let mut p = vec![0x04, 0x00, 0x00];
    p.extend_from_slice(&peer.0);
    p.extend_from_slice(&[0x01, 0x00]);
    rig.host.on_event(&event(evt::CONNECTION_COMPLETE, &p));
    rig.expect_event(HostEvent::ConnectFailed { status: 0x04 });
    assert!(!rig.host.is_connecting() && !rig.host.is_connected());

    // つながったが、Switch 側の登録が消えていて認証に失敗
    rig.host.connect(peer);
    rig.expect_cmd(op::CREATE_CONNECTION);
    rig.connection_complete();
    rig.expect_event(HostEvent::Connected {
        peer,
        incoming: false,
    });
    rig.expect_cmd(op::WRITE_SCAN_ENABLE);
    rig.expect_cmd(op::AUTHENTICATION_REQUESTED);
    let h = HANDLE.to_le_bytes();
    rig.host
        .on_event(&event(evt::AUTHENTICATION_COMPLETE, &[0x06, h[0], h[1]]));
    rig.expect_event(HostEvent::AuthFailed { status: 0x06 });
    assert_eq!(rig.expect_cmd(op::DISCONNECT), [h[0], h[1], 0x13]);
}

#[test]
fn acl_credits_and_fragmentation() {
    // バッファが小さいドングル: 27 バイト x 2 個
    let mut rig = Rig::new(27, 2);
    rig.host.pairing_mode = true;
    rig.incoming_link_with_pairing();
    rig.open_channel_from_switch(PSM_HID_CONTROL, None);
    let (itr_scid, itr_dcid) = rig.open_channel_from_switch(PSM_HID_INTERRUPT, None);
    rig.expect_event(HostEvent::HidOpen {
        peer: switch_addr(),
    });

    let mut pc = ProCon::new(Kind::Pro, [0; 6]);
    // 54 バイトのフレーム = 27 バイト x 2 断片で、クレジットを使い切る
    let report = pc.input_report();
    assert!(rig.host.send_interrupt(&report, true));
    assert_eq!(rig.wire.borrow().acl.len(), 2);
    // 完了通知が来るまで、定期レポートは捨てられる
    assert!(!rig.host.send_interrupt(&report, true));
    assert_eq!(rig.wire.borrow().acl.len(), 2);
    // 捨てられない応答はキューに積まれ、完了通知のあとに出ていく
    assert!(rig.host.send_interrupt(&[0xA1, 0x21, 0xEE], false));
    assert_eq!(rig.wire.borrow().acl.len(), 2);
    let (cid, data) = rig.recv_l2cap().unwrap();
    assert_eq!((cid, data), (itr_scid, report.clone()));
    let (cid, data) = rig.recv_l2cap().unwrap();
    assert_eq!((cid, data), (itr_scid, vec![0xA1, 0x21, 0xEE]));

    // 受信側: 断片化された出力レポートを組み立てる
    let payload = subcommand(0x02, &[]);
    let mut frame = (payload.len() as u16).to_le_bytes().to_vec();
    frame.extend_from_slice(&itr_dcid.to_le_bytes());
    frame.extend_from_slice(&payload);
    for (i, chunk) in frame.chunks(20).enumerate() {
        let pb: u16 = if i == 0 { 0b10 } else { 0b01 };
        let mut pkt = (HANDLE | (pb << 12)).to_le_bytes().to_vec();
        pkt.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
        pkt.extend_from_slice(chunk);
        rig.host.on_acl(&pkt);
    }
    rig.expect_event(HostEvent::Interrupt(payload));
    assert!(rig.host.poll().is_none());
}

#[test]
fn l2cap_misc_requests() {
    let mut rig = Rig::new(310, 4);
    rig.host.pairing_mode = true;
    rig.incoming_link_with_pairing();

    // 情報要求: 拡張機能マスク
    rig.send_sig(0x0A, 1, &[0x02, 0x00]);
    assert_eq!(
        rig.recv_sig(),
        (
            0x0B,
            1,
            vec![0x02, 0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00]
        )
    );
    // 情報要求: 固定チャンネル
    rig.send_sig(0x0A, 2, &[0x03, 0x00]);
    assert_eq!(
        rig.recv_sig(),
        (
            0x0B,
            2,
            vec![0x03, 0x00, 0x00, 0x00, 0x02, 0, 0, 0, 0, 0, 0, 0]
        )
    );
    // エコー
    rig.send_sig(0x08, 3, &[0xDE, 0xAD]);
    assert_eq!(rig.recv_sig(), (0x09, 3, vec![0xDE, 0xAD]));
    // 非対応の PSM (RFCOMM) は拒否
    rig.send_sig(0x02, 4, &[0x03, 0x00, 0x99, 0x00]);
    assert_eq!(
        rig.recv_sig(),
        (
            0x03,
            4,
            vec![0x00, 0x00, 0x99, 0x00, 0x02, 0x00, 0x00, 0x00]
        )
    );
    // 存在しない CID への設定要求は Command Reject
    rig.send_sig(0x04, 5, &[0x77, 0x00, 0x00, 0x00]);
    assert_eq!(rig.recv_sig().0, 0x01);
    // 2 本目の ACL 接続要求は拒否
    let other = BdAddr::parse("11:22:33:44:55:66").unwrap();
    rig.host.on_event(&event(
        evt::CONNECTION_REQUEST,
        &[&other.0[..], &[0, 0, 0, 1]].concat(),
    ));
    assert_eq!(
        rig.expect_cmd(op::REJECT_CONNECTION_REQUEST),
        [&other.0[..], &[0x0D]].concat()
    );

    // Switch が HID チャンネルを閉じたらリンクごと切る
    let (scid, dcid) = rig.open_channel_from_switch(PSM_HID_CONTROL, None);
    rig.send_sig(
        0x06,
        9,
        &[&dcid.to_le_bytes()[..], &scid.to_le_bytes()[..]].concat(),
    );
    assert_eq!(rig.recv_sig().0, 0x07);
    let h = HANDLE.to_le_bytes();
    assert_eq!(rig.expect_cmd(op::DISCONNECT), [h[0], h[1], 0x13]);
    let _ = hci::status_name(0);
}
