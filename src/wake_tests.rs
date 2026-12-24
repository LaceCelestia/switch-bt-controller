//! 模擬の RTL8761B ドングルと Switch 2 を相手に、スリープから起こしてつなぐまでを確かめるテスト。
//!
//! アドレスもリンクキーも、すべて架空のもの。模擬のドングルは、受け取ったコマンドの順序がおかしいと
//! (ROM の状態でないのに書き込もうとした、など) その場でテストを失敗させる。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::engine::{self, Engine, Hints, Options, Phase, Start, Status, StatusSink};
use crate::hci::{BdAddr, evt, op};
use crate::host::{PSM_HID_CONTROL, PSM_HID_INTERRUPT, Transport};
use crate::msg::{ConsoleMsg, Incoming, Msg};
use crate::notify::Notifier;
use crate::procon::{Buttons, Kind};
use crate::storage::{Pairing, WakeController};
use crate::wake::{self, NotRestored, Outcome, Target, Timing};

const DONGLE: &str = "00:1A:7D:DA:71:13";
const CONTROLLER: &str = "11:22:33:44:55:66";
const SWITCH: &str = "98:B6:E9:12:34:56";
const KEY: [u8; 16] = [0x5A; 16];

/// リンクのハンドル (Classic の接続)
const HANDLE: u16 = 0x002A;
/// Switch 側の CID (Control と Interrupt)
const SWITCH_CIDS: [u16; 2] = [0x0080, 0x0081];

/// つながった Switch が順に送ってくるサブコマンド (最後がプレイヤーランプの設定)
const HANDSHAKE: [(u8, &[u8]); 6] = [
    (0x02, &[]),
    (0x08, &[0x00]),
    (0x03, &[0x30]),
    (0x40, &[0x01]),
    (0x48, &[0x01]),
    (0x30, &[0x01]),
];

fn addr(s: &str) -> BdAddr {
    BdAddr::parse(s).unwrap()
}

fn a_button() -> [u8; 3] {
    Buttons::lookup("a", Kind::Pro).unwrap().0
}

fn timing() -> Timing {
    Timing {
        drop_wait: Duration::from_millis(40),
        send_limit: Duration::from_millis(400),
        after_answer: Duration::from_millis(30),
        find_limit: Duration::from_millis(400),
        unlock_delay: Duration::from_millis(80),
        reconnect_delay: Duration::from_millis(50),
    }
}

/// 模擬のドングルと、その向こうにいる Switch 2 の状態。
struct State {
    tx: Sender<Msg>,
    /// 受け取ったコマンド (番号と中身)
    log: Vec<(u16, Vec<u8>)>,

    /// Realtek 製のチップか
    realtek: bool,
    /// 書き込まれているファームウェア (中身は、設定で変えられたアドレス)。None なら ROM の状態
    firmware: Option<Option<BdAddr>>,
    /// 書き込みの途中のデータ
    image: Vec<u8>,
    /// この時刻までは、ファームウェアを捨てたあとの立ち直り中で、返事をしない
    busy_until: Instant,
    event_mask: u64,
    adv_data: Vec<u8>,
    advertising: bool,
    scanning: bool,

    /// 設定でアドレスを変えられないチップのまね
    ignores_address: bool,
    /// ファームウェアを捨てるコマンドを、この回数だけ無視する
    ignored_drops: u32,
    refuses_advertising: bool,
    /// USB から抜かれた
    unplugged: bool,

    /// Switch がスリープしている
    asleep: bool,
    /// 起動信号に反応しない
    deaf: bool,
    /// 次の接続を、認証の途中で切る (起きた直後の実機で見た動き)
    drops_link: bool,
    /// HID のチャンネルが開いたところで切る (プロコン2 がつながっている間の実機で見た動き)
    refuses: bool,
    /// 周りの機器が出している広告 (LE Advertising Report の中身)
    around: Vec<Vec<u8>>,
    /// つながったあとのやり取りの進み具合
    handshake: usize,
    /// Switch に届いた入力レポートのボタンと、その時刻
    reports: Vec<(Instant, [u8; 3])>,
}

#[derive(Clone)]
struct Dongle(Arc<Mutex<State>>);

impl Dongle {
    fn new(tx: Sender<Msg>) -> Dongle {
        Dongle(Arc::new(Mutex::new(State {
            tx,
            log: Vec::new(),
            realtek: true,
            // 普段の接続に使ったあとの、ファームウェアが入っている状態から始める
            firmware: Some(None),
            image: Vec::new(),
            busy_until: Instant::now(),
            event_mask: 0,
            adv_data: Vec::new(),
            advertising: false,
            scanning: false,
            ignores_address: false,
            ignored_drops: 0,
            refuses_advertising: false,
            unplugged: false,
            asleep: true,
            deaf: false,
            drops_link: false,
            refuses: false,
            around: Vec::new(),
            handshake: 0,
            reports: Vec::new(),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 少しあとで状態を変える (Switch 側の反応など)。
    fn later(&self, ms: u64, change: impl FnOnce(&mut State) + Send + 'static) {
        let this = self.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(ms));
            change(&mut this.lock());
        });
    }

    /// 受け取ったコマンドのうち、この番号のもの。
    fn sent(&self, opcode: u16) -> Vec<Vec<u8>> {
        let state = self.lock();
        state
            .log
            .iter()
            .filter(|(o, _)| *o == opcode)
            .map(|(_, p)| p.clone())
            .collect()
    }

    fn wait(&self, what: &str, until: impl Fn(&State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !until(&self.lock()) {
            assert!(Instant::now() < deadline, "待っても起きない: {what}");
            thread::sleep(Duration::from_millis(2));
        }
    }
}

impl State {
    /// このコマンドを受け取った回数。
    fn count(&self, opcode: u16) -> usize {
        self.log.iter().filter(|(o, _)| *o == opcode).count()
    }

    /// 今名乗っているアドレス。
    fn address(&self) -> BdAddr {
        self.firmware.flatten().unwrap_or(addr(DONGLE))
    }

    fn event(&self, code: u8, params: &[u8]) {
        let mut e = vec![code, params.len() as u8];
        e.extend_from_slice(params);
        let _ = self.tx.send(Msg::Hci(Incoming::Event(e)));
    }

    fn complete(&self, opcode: u16, status: u8, ret: &[u8]) {
        let o = opcode.to_le_bytes();
        let head = [0x01, o[0], o[1], status];
        self.event(evt::COMMAND_COMPLETE, &[&head[..], ret].concat());
    }

    fn accepted(&self, opcode: u16) {
        let o = opcode.to_le_bytes();
        self.event(evt::COMMAND_STATUS, &[0x00, 0x01, o[0], o[1]]);
    }

    /// 書き込まれたデータを、パッチと設定に分けて反映する。
    fn boot_firmware(&mut self) {
        let image = std::mem::take(&mut self.image);
        let config = image
            .strip_prefix(&[9, 8, 0x11, 0x22, 0x33, 0x44])
            .expect("ROM バージョン 1 用のパッチではない");
        assert_eq!(config[..4], [0x55, 0xAB, 0x23, 0x87], "設定の目印");
        assert_eq!(
            u16::from_le_bytes([config[4], config[5]]) as usize,
            config.len() - 6,
            "設定の長さ"
        );
        let own = match &config[6..] {
            [] => None,
            [0x30, 0x00, 0x06, a @ ..] if a.len() == 6 => Some(BdAddr::from_slice(a)),
            other => panic!("知らない設定: {other:02X?}"),
        };
        self.firmware = Some(own.filter(|_| !self.ignores_address));
    }

    fn command(&mut self, dongle: &Dongle, opcode: u16, p: &[u8]) {
        let peer = addr(SWITCH);
        let h = HANDLE.to_le_bytes();
        match opcode {
            op::RESET => {
                self.advertising = false;
                self.scanning = false;
                self.event_mask = 0x0000_1FFF_FFFF_FFFF;
                self.complete(opcode, 0, &[]);
            }
            op::READ_LOCAL_VERSION_INFORMATION => {
                let (rev, subver) = match self.firmware {
                    None => (0x000B_u16, 0x8761_u16),
                    Some(_) => (0xDFC6, 0xD922),
                };
                let maker: u16 = if self.realtek { 0x005D } else { 0x000A };
                let mut r = vec![0x0A];
                r.extend_from_slice(&rev.to_le_bytes());
                r.push(0x0A);
                r.extend_from_slice(&maker.to_le_bytes());
                r.extend_from_slice(&subver.to_le_bytes());
                self.complete(opcode, 0, &r);
            }
            op::RTL_READ_ROM_VERSION => self.complete(opcode, 0, &[0x01]),
            op::RTL_DOWNLOAD => {
                assert!(
                    self.firmware.is_none(),
                    "ROM の状態でないのに書き込もうとした"
                );
                self.image.extend_from_slice(&p[1..]);
                self.complete(opcode, 0, &[p[0]]);
                if p[0] & 0x80 != 0 {
                    self.boot_firmware();
                }
            }
            op::RTL_DROP_FIRMWARE => {
                assert!(self.realtek, "Realtek 以外のチップに独自のコマンドを送った");
                // 応答は返さない
                if self.ignored_drops > 0 {
                    self.ignored_drops -= 1;
                    return;
                }
                self.firmware = None;
                self.image.clear();
                self.advertising = false;
                self.scanning = false;
                self.busy_until = Instant::now() + Duration::from_millis(20);
            }
            op::READ_BD_ADDR => self.complete(opcode, 0, &self.address().0),
            op::READ_BUFFER_SIZE => {
                // ACL 1021 バイト x 8 個、SCO 64 バイト x 8 個
                self.complete(opcode, 0, &[0xFD, 0x03, 0x40, 0x08, 0x00, 0x08, 0x00]);
            }
            op::SET_EVENT_MASK => {
                self.event_mask = u64::from_le_bytes(p.try_into().expect("8 バイト"));
                self.complete(opcode, 0, &[]);
            }
            op::LE_SET_ADVERTISING_PARAMETERS => {
                assert_eq!(p.len(), 15);
                assert_eq!((p[4], p[5]), (0, 0), "接続可能な広告を、公開アドレスで");
                self.complete(opcode, 0, &[]);
            }
            op::LE_SET_ADVERTISING_DATA => {
                assert_eq!(p.len(), 32);
                self.adv_data = p[1..1 + p[0] as usize].to_vec();
                self.complete(opcode, 0, &[]);
            }
            op::LE_SET_ADVERTISING_ENABLE if p == [0x01] => {
                if self.refuses_advertising {
                    return self.complete(opcode, 0x0C, &[]);
                }
                assert!(
                    self.firmware.is_some(),
                    "ファームウェア無しで信号を出そうとした"
                );
                self.advertising = true;
                self.complete(opcode, 0, &[]);
                self.signal_reaches_console(dongle);
            }
            op::LE_SET_ADVERTISING_ENABLE => {
                // 接続されると広告は止まっているので、止めるコマンドは断られる
                let status = if self.advertising { 0x00 } else { 0x0C };
                self.advertising = false;
                self.complete(opcode, status, &[]);
            }
            op::LE_SET_SCAN_PARAMETERS => {
                assert_eq!(p.len(), 7);
                assert_eq!(p[0], 0x00, "周りの機器に何も送らない受信だけのスキャン");
                self.complete(opcode, 0, &[]);
            }
            op::LE_SET_SCAN_ENABLE => {
                self.scanning = p[0] == 1;
                self.complete(opcode, 0, &[]);
                if self.scanning {
                    for (i, report) in self.around.clone().into_iter().enumerate() {
                        dongle.later(10 + 10 * i as u64, move |s| {
                            if s.scanning {
                                assert!(s.event_mask & (1 << 61) != 0, "LE のイベントを受け取る");
                                let e = [&[evt::LE_ADVERTISING_REPORT, 1], &report[..]].concat();
                                s.event(evt::LE_META, &e);
                            }
                        });
                    }
                }
            }
            op::CREATE_CONNECTION => {
                self.accepted(opcode);
                assert_eq!(p[..6], peer.0);
                // ペアリング済みの相手 (= 元のアドレスのドングル) からの接続だけを受ける
                let known = !self.asleep && self.address() == addr(DONGLE);
                self.handshake = 0;
                dongle.later(15, move |s| {
                    if s.drops_link {
                        // 主導権を Switch 側に移すのに失敗して、こちらがマスターのままになる
                        s.event(evt::ROLE_CHANGE, &[&[0x35], &peer.0[..], &[0x00]].concat());
                    }
                    let status = if known { 0x00 } else { 0x04 };
                    let mut r = vec![status, h[0], h[1]];
                    r.extend_from_slice(&peer.0);
                    r.extend_from_slice(&[0x01, 0x00]);
                    s.event(evt::CONNECTION_COMPLETE, &r);
                });
            }
            op::AUTHENTICATION_REQUESTED => {
                self.accepted(opcode);
                self.event(evt::LINK_KEY_REQUEST, &peer.0);
            }
            op::LINK_KEY_REQUEST_REPLY => {
                assert_eq!(p[6..], KEY);
                self.complete(opcode, 0, &peer.0);
                if std::mem::take(&mut self.drops_link) {
                    return self.event(evt::DISCONNECTION_COMPLETE, &[0x00, h[0], h[1], 0x13]);
                }
                self.event(evt::AUTHENTICATION_COMPLETE, &[0x00, h[0], h[1]]);
            }
            op::SET_CONNECTION_ENCRYPTION => {
                self.accepted(opcode);
                self.event(evt::ENCRYPTION_CHANGE, &[0x00, h[0], h[1], 0x01]);
            }
            op::DISCONNECT => {
                self.accepted(opcode);
                self.event(evt::DISCONNECTION_COMPLETE, &[0x00, h[0], h[1], 0x16]);
            }
            _ => self.complete(opcode, 0, &[]),
        }
    }

    /// 出している信号が、スリープ中の Switch 2 に届いたときの反応。
    fn signal_reaches_console(&mut self, dongle: &Dongle) {
        let target = Target {
            controller: WakeController::from_address(CONTROLLER).unwrap(),
            switch: addr(SWITCH),
        };
        // 登録したコントローラーのアドレスから、正しい中身で送られたときだけ起きる
        if !self.asleep
            || self.deaf
            || self.address() != target.controller.addr
            || self.adv_data != wake::signal(&target)
        {
            return;
        }
        dongle.later(30, move |s| {
            if !s.advertising {
                return;
            }
            assert!(s.event_mask & (1 << 61) != 0, "LE のイベントを受け取る");
            s.asleep = false;
            s.advertising = false;
            let mut e = vec![
                evt::LE_ENHANCED_CONNECTION_COMPLETE,
                0x00,
                0x40,
                0x00,
                0x01,
                0x00,
            ];
            e.extend_from_slice(&target.switch.0);
            e.extend_from_slice(&[0; 12]);
            e.extend_from_slice(&[0x04, 0x00, 0x00, 0x00, 0xC8, 0x00, 0x00]);
            s.event(evt::LE_META, &e);
        });
    }

    fn acl(&self, cid: u16, payload: &[u8]) {
        let mut pkt = (HANDLE | (0b10 << 12)).to_le_bytes().to_vec();
        pkt.extend_from_slice(&(payload.len() as u16 + 4).to_le_bytes());
        pkt.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        pkt.extend_from_slice(&cid.to_le_bytes());
        pkt.extend_from_slice(payload);
        let _ = self.tx.send(Msg::Hci(Incoming::Acl(pkt)));
    }

    fn signalling(&self, code: u8, id: u8, words: &[u16]) {
        let data: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut p = vec![code, id];
        p.extend_from_slice(&(data.len() as u16).to_le_bytes());
        p.extend_from_slice(&data);
        self.acl(0x0001, &p);
    }

    /// ホストから届いた L2CAP のフレームに、Switch として応える。
    fn l2cap(&mut self, cid: u16, p: &[u8], host_cids: &mut [u16; 2]) {
        let word = |i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
        if cid == 0x0001 {
            match p[0] {
                // チャンネルの接続要求: 受け入れて、設定の要求も送る
                0x02 => {
                    let i = match word(4) {
                        PSM_HID_CONTROL => 0,
                        PSM_HID_INTERRUPT => 1,
                        other => panic!("知らない PSM: {other:04X}"),
                    };
                    host_cids[i] = word(6);
                    self.signalling(0x03, p[1], &[SWITCH_CIDS[i], word(6), 0, 0]);
                    self.signalling(0x04, 0x20 + i as u8, &[word(6), 0]);
                }
                // 設定の要求: 受け入れる
                0x04 => {
                    let i = SWITCH_CIDS.iter().position(|c| *c == word(4)).unwrap();
                    self.signalling(0x05, p[1], &[host_cids[i], 0, 0]);
                }
                // 設定の応答: Interrupt チャンネルまで済んだら、初期化のやり取りを始める
                0x05 if p[1] == 0x21 && self.refuses => {
                    let h = HANDLE.to_le_bytes();
                    self.event(evt::DISCONNECTION_COMPLETE, &[0x00, h[0], h[1], 0x13]);
                }
                0x05 if p[1] == 0x21 => self.next_subcommand(host_cids[1]),
                _ => {}
            }
        } else if cid == SWITCH_CIDS[1] {
            match p[1] {
                0x21 => {
                    self.handshake += 1;
                    self.next_subcommand(host_cids[1]);
                }
                0x30 => self
                    .reports
                    .push((Instant::now(), p[4..7].try_into().unwrap())),
                other => panic!("知らないレポート: {other:02X}"),
            }
        }
    }

    fn next_subcommand(&self, host_cid: u16) {
        let Some((sub, args)) = HANDSHAKE.get(self.handshake) else {
            return;
        };
        let mut d = vec![0xA2, 0x01, 0x05];
        d.extend_from_slice(&[0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40]);
        d.push(*sub);
        d.extend_from_slice(args);
        d.resize(49, 0);
        self.acl(host_cid, &d);
    }
}

/// エンジンに渡す、模擬のドングルの口。
struct Plug {
    dongle: Dongle,
    host_cids: Mutex<[u16; 2]>,
}

impl Transport for Plug {
    fn send_command(&self, pkt: &[u8]) -> Result<()> {
        let opcode = u16::from_le_bytes([pkt[0], pkt[1]]);
        assert_eq!(pkt[2] as usize, pkt.len() - 3);
        let mut state = self.dongle.lock();
        if state.unplugged {
            bail!("USB への送信に失敗しました");
        }
        state.log.push((opcode, pkt[3..].to_vec()));
        if Instant::now() >= state.busy_until {
            state.command(&self.dongle, opcode, &pkt[3..]);
        }
        Ok(())
    }

    fn send_acl(&self, pkt: &[u8]) -> Result<()> {
        let h = HANDLE.to_le_bytes();
        let mut state = self.dongle.lock();
        state.event(evt::NUMBER_OF_COMPLETED_PACKETS, &[1, h[0], h[1], 1, 0]);
        // ACL の上限 (1021 バイト) に収まるものしか送られてこないので、1 パケットが 1 フレーム
        let cid = u16::from_le_bytes([pkt[6], pkt[7]]);
        state.l2cap(cid, &pkt[8..], &mut self.host_cids.lock().unwrap());
        Ok(())
    }
}

/// テスト 1 回分の道具立て。Switch 2 はスリープ中で、ペアリングとコントローラーの登録は済んでいる。
struct Bench {
    dongle: Dongle,
    opts: Options,
    tx: Sender<Msg>,
    rx: Option<Receiver<Msg>>,
    sink: StatusSink,
    /// 状態の移り変わり
    history: Arc<Mutex<Vec<Status>>>,
    running: Option<thread::JoinHandle<Result<()>>>,
    dir: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let dir = std::env::temp_dir().join(format!("sbc-wake-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fw = dir.join("fw.bin");
        std::fs::write(&fw, crate::realtek::tests::sample_fw()).unwrap();
        // 項目の無い設定ファイル
        let fw_config = dir.join("config.bin");
        std::fs::write(&fw_config, [0x55, 0xAB, 0x23, 0x87, 0x00, 0x00]).unwrap();
        let pairing_file = dir.join("pairing.txt");
        Pairing {
            adapter: addr(DONGLE),
            switch: addr(SWITCH),
            link_key: KEY,
        }
        .save(&pairing_file)
        .unwrap();
        let wake_file = dir.join("wake-controller.txt");
        WakeController::from_address(CONTROLLER)
            .unwrap()
            .save(&wake_file)
            .unwrap();

        let (tx, rx) = mpsc::channel();
        let sink = StatusSink {
            status: Arc::default(),
            changed: Notifier::default(),
        };
        let history: Arc<Mutex<Vec<Status>>> = Arc::default();
        let (status, seen) = (sink.status.clone(), history.clone());
        sink.changed.set(move || {
            let now = status.lock().unwrap().clone();
            seen.lock().unwrap().push(now);
        });
        Bench {
            dongle: Dongle::new(tx.clone()),
            opts: Options {
                kind: Kind::Pro,
                device: None,
                fw: Some(fw),
                fw_config: Some(fw_config),
                pairing_file,
                wake_file,
                start: Start::Wake { unlock: false },
                hints: Hints::Gui,
            },
            tx,
            rx: Some(rx),
            sink,
            history,
            running: None,
            dir,
        }
    }

    fn plug(&self) -> Plug {
        Plug {
            dongle: self.dongle.clone(),
            host_cids: Mutex::default(),
        }
    }

    /// 別スレッドでエンジンを動かし始める。
    fn start(&mut self, start: Start) {
        let opts = Options {
            start,
            ..self.opts.clone()
        };
        let plug = self.plug();
        let sink = self.sink.clone();
        let rx = self.rx.take().expect("1 回だけ");
        self.running = Some(thread::spawn(move || {
            Engine::prepare(Box::new(plug), opts, &rx, Some(sink), timing())?.run(&rx)
        }));
    }

    fn send(&self, m: ConsoleMsg) {
        self.tx.send(Msg::Console(m)).unwrap();
    }

    /// エンジンが止まるのを待って、結果を返す。
    fn join(&mut self) -> Result<()> {
        self.running.take().unwrap().join().unwrap()
    }

    fn quit(&mut self) {
        self.send(ConsoleMsg::Quit);
        self.join().unwrap();
    }

    fn wait_phase(&self, what: &str, until: impl Fn(&Phase) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !until(&self.sink.status.lock().unwrap().phase) {
            if self.running.as_ref().is_some_and(|r| r.is_finished()) {
                panic!("{what} になる前に止まった");
            }
            assert!(
                Instant::now() < deadline,
                "{what} にならない: {:?}",
                self.history.lock().unwrap()
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_ready(&self) {
        self.wait_phase("ready", |p| matches!(p, Phase::Ready { .. }));
    }

    /// 通った段階を、続けて同じものをまとめて並べる。
    fn phases(&self) -> Vec<Phase> {
        let mut out: Vec<Phase> = Vec::new();
        for s in self.history.lock().unwrap().iter() {
            if out.last() != Some(&s.phase) {
                out.push(s.phase.clone());
            }
        }
        out
    }

    /// 失敗したあとでも、ドングルが元のアドレスに戻っていて、信号も止まっている。
    fn assert_restored(&self) {
        let state = self.dongle.lock();
        assert_eq!(state.address(), addr(DONGLE), "元のアドレスに戻っていない");
        assert_eq!(state.firmware, None, "ファームウェアを捨てていない");
        assert!(!state.advertising, "信号が出たまま");
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Console(ConsoleMsg::Quit));
        if let Some(running) = self.running.take() {
            let _ = running.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn wakes_the_console_then_connects_as_usual() {
    let mut b = Bench::new("happy");
    b.start(Start::Wake { unlock: false });
    b.wait_ready();
    assert_eq!(
        b.phases(),
        [
            Phase::Waking,
            Phase::Starting,
            Phase::Connecting,
            Phase::Handshake,
            Phase::Ready { player: Some(1) }
        ]
    );
    {
        let status = b.sink.status.lock().unwrap().clone();
        assert_eq!(status.wake, Some(Outcome::Answered));
        assert_eq!(status.adapter, Some(addr(DONGLE)));
        assert_eq!(status.switch, Some(addr(SWITCH)));
    }
    // 書き込みは 2 回 (まねるアドレス、普段の設定)。捨てるのも 2 回 (始める前、信号を送ったあと)
    assert_eq!(b.dongle.sent(op::RTL_DOWNLOAD).len(), 2);
    assert_eq!(b.dongle.sent(op::RTL_DROP_FIRMWARE).len(), 2);
    assert_eq!(b.dongle.lock().firmware, Some(None));
    // ロック画面を閉じる A は、頼まれていなければ押さない
    thread::sleep(timing().unlock_delay * 3);
    let state = b.dongle.lock();
    assert!(state.reports.iter().all(|(_, buttons)| *buttons == [0; 3]));
    drop(state);
    b.quit();
}

#[test]
fn a_is_pressed_once_to_leave_the_lock_screen() {
    let mut b = Bench::new("unlock");
    b.start(Start::Wake { unlock: true });
    b.wait_ready();
    let ready = Instant::now();
    // 手元で押しているボタンは、そのまま残る
    let zl = Buttons::lookup("zl", Kind::Pro).unwrap();
    b.send(ConsoleMsg::Press(zl));
    b.dongle.wait("A が押される", |s| {
        s.reports.iter().any(|(_, r)| r[0] == a_button()[0])
    });
    b.dongle.wait("A が離される", |s| {
        s.reports.last().is_some_and(|(_, r)| *r == zl.0)
    });
    thread::sleep(Duration::from_millis(150));
    let reports = b.dongle.lock().reports.clone();
    let mut presses = 0;
    let mut before = false;
    for (at, buttons) in &reports {
        let now = buttons[0] & a_button()[0] != 0;
        if now && !before {
            presses += 1;
            assert!(
                *at + Duration::from_millis(5) >= ready + timing().unlock_delay,
                "認識されてから少し待って押す"
            );
        }
        before = now;
    }
    assert_eq!(presses, 1);
    b.quit();
}

#[test]
fn a_link_dropped_right_after_waking_is_made_again() {
    let mut b = Bench::new("dropped");
    b.dongle.lock().drops_link = true;
    b.start(Start::Wake { unlock: true });
    b.wait_ready();
    assert_eq!(b.dongle.sent(op::CREATE_CONNECTION).len(), 2);
    // つなぎ直すだけで、起こすところからはやり直さない
    assert_eq!(b.dongle.sent(op::LE_SET_ADVERTISING_DATA).len(), 1);
    assert_eq!(
        b.sink.status.lock().unwrap().wake,
        Some(Outcome::Answered),
        "起こした結果は、つなぎ直しても残る"
    );
    b.dongle.wait("ロック画面を閉じる A が押される", |s| {
        s.reports.iter().any(|(_, r)| *r == a_button())
    });
    b.quit();
}

#[test]
fn being_turned_away_is_reported_until_it_connects() {
    let mut b = Bench::new("refused");
    {
        let mut state = b.dongle.lock();
        state.asleep = false;
        state.refuses = true;
    }
    let refused = |b: &Bench| b.sink.status.lock().unwrap().refused;
    b.start(Start::Auto);
    b.dongle
        .wait("1 回目の接続", |s| s.count(op::CREATE_CONNECTION) == 1);
    assert!(!refused(&b), "まだ一度も切られていない");
    b.dongle.wait("切られても、つなぎ直しを続ける", |s| {
        s.count(op::CREATE_CONNECTION) >= 4
    });
    assert!(refused(&b));
    b.dongle.lock().refuses = false;
    b.wait_ready();
    assert!(!refused(&b), "つながったら、断られていたことは忘れる");
    b.quit();
}

#[test]
fn works_right_after_plugging_in() {
    let mut b = Bench::new("rom");
    b.dongle.lock().firmware = None;
    b.start(Start::Wake { unlock: false });
    b.wait_ready();
    // 捨てるファームウェアがまだ無いので、捨てるのは信号を送ったあとの 1 回だけ
    assert_eq!(b.dongle.sent(op::RTL_DROP_FIRMWARE).len(), 1);
    b.quit();
}

#[test]
fn an_awake_console_is_connected_without_pressing_anything() {
    let mut b = Bench::new("awake");
    b.dongle.lock().asleep = false;
    b.start(Start::Wake { unlock: true });
    b.wait_ready();
    assert_eq!(
        b.sink.status.lock().unwrap().wake,
        Some(Outcome::NoAnswer),
        "起きている本体は起動信号に反応しない"
    );
    // ゲームに A が届かないように、頼まれていても押さない
    thread::sleep(timing().unlock_delay * 3);
    let state = b.dongle.lock();
    assert!(state.reports.iter().all(|(_, buttons)| *buttons == [0; 3]));
    drop(state);
    b.quit();
}

#[test]
fn failures_put_the_address_back() {
    type Fault = fn(&mut State);
    let faults: [(&str, Fault, &str); 2] = [
        (
            "address",
            |s| s.ignores_address = true,
            "アドレスを変えられません",
        ),
        ("adv", |s| s.refuses_advertising = true, "0x200A"),
    ];
    for (name, fault, message) in faults {
        let mut b = Bench::new(name);
        fault(&mut b.dongle.lock());
        b.start(Start::Wake { unlock: false });
        let e = b.join().unwrap_err();
        assert!(format!("{e:#}").contains(message), "{name}: {e:#}");
        assert!(!e.is::<NotRestored>());
        b.assert_restored();
        // 起こせなかったときは、つなぎにも行かない
        assert!(b.dongle.sent(op::CREATE_CONNECTION).is_empty(), "{name}");
    }
}

#[test]
fn quitting_while_waking_puts_the_address_back() {
    let mut b = Bench::new("quit");
    b.dongle.lock().deaf = true;
    b.start(Start::Wake { unlock: false });
    b.dongle.wait("信号を出し始める", |s| s.advertising);
    assert_eq!(b.dongle.lock().address(), addr(CONTROLLER));
    b.send(ConsoleMsg::Quit);
    let e = b.join().unwrap_err();
    assert!(format!("{e:#}").contains("中断"), "{e:#}");
    // 終了を頼まれていても、元に戻ったことを確かめるところまで済ませる
    assert!(!e.is::<NotRestored>(), "{e:#}");
    b.assert_restored();
}

#[test]
fn a_dropped_restore_command_is_retried() {
    let mut b = Bench::new("retry");
    // 初めから ROM の状態なので、捨てるのは信号を送ったあとだけ
    {
        let mut s = b.dongle.lock();
        s.firmware = None;
        s.ignored_drops = 2;
    }
    b.start(Start::Wake { unlock: false });
    b.wait_ready();
    assert_eq!(b.dongle.sent(op::RTL_DROP_FIRMWARE).len(), 3);
    b.quit();
}

#[test]
fn a_dongle_that_cannot_be_restored_is_reported() {
    let mut b = Bench::new("stuck");
    {
        let mut s = b.dongle.lock();
        s.firmware = None;
        s.ignored_drops = u32::MAX;
    }
    b.start(Start::Wake { unlock: false });
    let e = b.join().unwrap_err();
    assert!(e.is::<NotRestored>(), "{e:#}");
    assert!(format!("{e:#}").contains("挿し直してください"), "{e:#}");
    // まねたアドレスのまま、つなぎに行かない
    assert!(b.dongle.sent(op::CREATE_CONNECTION).is_empty());

    // 送っている途中で抜かれたときも、挿し直すよう案内する
    let mut b = Bench::new("unplugged");
    b.dongle.lock().deaf = true;
    b.start(Start::Wake { unlock: false });
    b.dongle.wait("信号を出し始める", |s| s.advertising);
    b.dongle.lock().unplugged = true;
    let _ =
        b.tx.send(Msg::Hci(Incoming::Error("USB が切れました".to_string())));
    let e = b.join().unwrap_err();
    assert!(e.is::<NotRestored>(), "{e:#}");
}

#[test]
fn other_dongles_are_refused_before_anything_is_changed() {
    let mut b = Bench::new("csr");
    b.dongle.lock().realtek = false;
    b.start(Start::Wake { unlock: false });
    let e = b.join().unwrap_err();
    assert!(format!("{e:#}").contains("RTL8761B"), "{e:#}");
    let vendor = |(opcode, _): &(u16, Vec<u8>)| opcode >> 10 == 0x3F;
    assert!(!b.dongle.lock().log.iter().any(vendor));
}

#[test]
fn an_address_left_behind_is_put_back_at_the_next_start() {
    let mut b = Bench::new("leftover");
    {
        // 前に起こしている途中で、強制終了された
        let mut s = b.dongle.lock();
        s.firmware = Some(Some(addr(CONTROLLER)));
        s.asleep = false;
    }
    b.start(Start::Auto);
    b.wait_ready();
    // ペアリングし直しにはならない
    assert!(!b.phases().contains(&Phase::Pairing));
    assert_eq!(b.dongle.sent(op::RTL_DROP_FIRMWARE).len(), 1);
    b.quit();
}

#[test]
fn waking_can_be_asked_while_connecting() {
    let mut b = Bench::new("later");
    b.start(Start::Auto);
    b.wait_phase("connecting", |p| *p == Phase::Connecting);
    b.dongle
        .wait("呼び出し", |s| s.log.iter().any(|(o, _)| *o == 0x0405));
    // スティックの位置は、起こし直しても引き継ぐ
    let zr = Buttons::lookup("zr", Kind::Pro).unwrap();
    b.send(ConsoleMsg::Press(zr));
    b.send(ConsoleMsg::Wake { unlock: false });
    // 起こしている間に重ねて頼まれても、起こすのは 1 回だけ
    b.dongle.wait("信号", |s| s.advertising || !s.asleep);
    b.send(ConsoleMsg::Wake { unlock: false });
    b.wait_ready();
    b.dongle.wait("押したままのボタンが届く", |s| {
        s.reports.last().is_some_and(|(_, r)| *r == zr.0)
    });
    assert_eq!(b.dongle.sent(op::RTL_DOWNLOAD).len(), 2);
    // つながっている間は、起こすように頼まれても何もしない
    b.send(ConsoleMsg::Wake { unlock: false });
    thread::sleep(Duration::from_millis(80));
    assert_eq!(b.dongle.sent(op::RTL_DOWNLOAD).len(), 2);
    b.wait_ready();
    b.quit();
}

#[test]
fn missing_information_is_explained() {
    let mut b = Bench::new("missing");
    std::fs::remove_file(&b.opts.wake_file).unwrap();
    b.start(Start::Wake { unlock: false });
    let e = b.join().unwrap_err();
    assert!(format!("{e:#}").contains("wake-setup"), "{e:#}");
    // ドングルには何も送っていない
    assert!(b.dongle.lock().log.is_empty());

    // 別のドングルでペアリングした情報しか無いとき
    let mut b = Bench::new("other-dongle");
    Pairing {
        adapter: addr("00:1A:7D:00:00:01"),
        switch: addr(SWITCH),
        link_key: KEY,
    }
    .save(&b.opts.pairing_file)
    .unwrap();
    b.start(Start::Wake { unlock: false });
    let e = b.join().unwrap_err();
    assert!(format!("{e:#}").contains("別のドングル"), "{e:#}");
}

/// 周りの機器の広告を並べて、コントローラーを探す。
fn search(b: &mut Bench, around: Vec<Vec<u8>>) -> Result<WakeController> {
    std::fs::remove_file(&b.opts.wake_file).unwrap();
    b.dongle.lock().around = around;
    let rx = b.rx.take().expect("1 回だけ");
    engine::search_controller(&b.plug(), &b.opts, &rx, Some(&b.sink), &timing())
}

fn controller_report(controller: &str, console: &str) -> Vec<u8> {
    let c = WakeController::from_address(controller).unwrap();
    let target = Target {
        controller: c,
        switch: addr(console),
    };
    wake::tests::report(c.addr, 0, &wake::signal(&target))
}

#[test]
fn the_registered_controller_is_found_by_its_signal() {
    let mut b = Bench::new("find");
    let other = "00:00:00:00:00:01";
    let around = vec![
        // 任天堂以外の機器、別の本体に登録してあるプロコン2、この本体のプロコン2
        wake::tests::report(addr("AA:BB:CC:00:00:01"), 1, &[2, 1, 6]),
        controller_report("11:22:33:00:00:01", other),
        controller_report(CONTROLLER, SWITCH),
    ];
    let found = search(&mut b, around).unwrap();
    assert_eq!(found, WakeController::from_address(CONTROLLER).unwrap());
    assert_eq!(WakeController::load(&b.opts.wake_file), Some(found));
    assert!(b.phases().contains(&Phase::Searching));
    // 探すだけなので、アドレスは変えず、何も送信しない
    assert!(b.dongle.sent(op::LE_SET_ADVERTISING_ENABLE).is_empty());
    assert!(b.dongle.sent(op::RTL_DROP_FIRMWARE).is_empty());
    let state = b.dongle.lock();
    assert!(!state.scanning, "受信を止めていない");
}

#[test]
fn an_unsuccessful_search_says_why() {
    let mut b = Bench::new("find-other");
    let around = vec![controller_report(CONTROLLER, "00:00:00:00:00:01")];
    let e = search(&mut b, around).unwrap_err();
    assert!(e.to_string().contains("別の本体"), "{e}");
    assert!(!b.opts.wake_file.exists());

    let mut b = Bench::new("find-none");
    let e = search(&mut b, Vec::new()).unwrap_err();
    assert!(e.to_string().contains("受信できませんでした"), "{e}");
    assert!(!b.dongle.lock().scanning);
}
