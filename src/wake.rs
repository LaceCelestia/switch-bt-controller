//! スリープ中の Switch 2 を起こす。
//!
//! Switch 2 は、登録済みのコントローラーが Bluetooth LE で送る「ボタンが押された」信号を受けると起きる。
//! このツールの普段の接続 (初代の Pro Controller としての Bluetooth Classic) では起こせないので、
//! つなぐ前に、登録済みのプロコン2 などの信号をドングルから送る。
//!
//! 本体は送り元のアドレスも見ているため、信号を送る間だけ、ドングルのアドレスもまねる。
//! RTL8761B 系のドングルでは、ファームウェアを書き込むときの設定でアドレスを変えられる。
//! 変わるのはチップのメモリの上だけで、ファームウェアを捨てると元に戻る。
//! まねたアドレスのままだと、普段の接続に使うペアリング情報と合わなくなるので、
//! 途中で失敗しても、終了を頼まれても、必ずファームウェアを捨ててから戻る。
//!
//! 手順と信号の中身は、TP-Link UB500 と Switch 2 の実機で確かめられたもの (2026-12-25)。

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::hci::{BdAddr, evt, op};
use crate::realtek;
use crate::setup::{self, Link, LocalVersion};
use crate::storage::WakeController;

/// 広告データの中の、任天堂の識別番号とベンダー ID
const COMPANY_NINTENDO: u16 = 0x0553;
const VENDOR_NINTENDO: u16 = 0x057E;
/// 「ボタンが押されたので起きて」の印
const FLAG_BUTTON_PRESSED: u8 = 0x81;

/// LE の広告の設定: 20 ミリ秒間隔、接続可能な通常の広告 (ADV_IND)、公開アドレス、3 チャンネルすべて
const ADVERTISING_PARAMETERS: [u8; 15] = [
    0x20, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0x07, 0x00,
];
/// 受け取るイベント: 既定のものと LE Meta (ビット 61)
const EVENT_MASK: u64 = 0x2000_1FFF_FFFF_FFFF;
/// LE のスキャンの設定: 受信だけ (相手に何も送らない)、30 ミリ秒ごとに 30 ミリ秒 (= 途切れなく)
const SCAN_PARAMETERS: [u8; 7] = [0x00, 0x30, 0x00, 0x30, 0x00, 0x00, 0x00];

/// 元に戻すのを試す回数
const RESTORE_ATTEMPTS: u32 = 3;

/// 待ち時間。テストでは短くする。
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// ファームウェアを捨ててから、チップが立ち直るまで
    pub drop_wait: Duration,
    /// 信号を送る長さの上限
    pub send_limit: Duration,
    /// 本体が接続してきてから、送るのをやめるまで
    pub after_answer: Duration,
    /// コントローラーを探す長さの上限
    pub find_limit: Duration,
    /// 起きた本体に認識されてから、ロック画面を閉じる A を押すまで
    pub unlock_delay: Duration,
    /// 切断されてから、つなぎ直すまで
    pub reconnect_delay: Duration,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            drop_wait: Duration::from_millis(600),
            send_limit: Duration::from_secs(5),
            after_answer: Duration::from_secs(1),
            find_limit: Duration::from_secs(60),
            unlock_delay: Duration::from_secs(2),
            reconnect_delay: Duration::from_secs(2),
        }
    }
}

/// 起こす本体と、信号をまねるコントローラー。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub controller: WakeController,
    pub switch: BdAddr,
}

/// 信号を送った結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 本体が接続してきた (起きた)
    Answered,
    /// 本体からの反応が無かった
    NoAnswer,
}

/// ドングルを元のアドレスに戻せたことを確かめられなかった。このまま使い続けてはいけない。
#[derive(Debug)]
pub struct NotRestored(String);

impl std::fmt::Display for NotRestored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ドングルを元のアドレスに戻せたことを確かめられません。ドングルを USB ポートから抜いて、挿し直してください (挿し直せば元に戻ります)。原因: {}",
            self.0
        )
    }
}

impl std::error::Error for NotRestored {}

/// コントローラーが「HOME を押した」ときに出す、31 バイトの広告データ。
pub fn signal(target: &Target) -> [u8; 31] {
    let company = COMPANY_NINTENDO.to_le_bytes();
    let vendor = VENDOR_NINTENDO.to_le_bytes();
    let product = target.controller.product.to_le_bytes();
    let mut d = [0u8; 31];
    d[0..3].copy_from_slice(&[0x02, 0x01, 0x06]); // フラグ
    d[3..5].copy_from_slice(&[0x1B, 0xFF]); // 長さ 27、メーカー独自データ
    d[5..7].copy_from_slice(&company);
    d[7..10].copy_from_slice(&[0x01, 0x00, 0x03]); // 意味は分かっていない (実物と同じ値)
    d[10..12].copy_from_slice(&vendor);
    d[12..14].copy_from_slice(&product);
    d[14..16].copy_from_slice(&[0x00, 0x01]); // 意味は分かっていない (実物と同じ値)
    d[16] = FLAG_BUTTON_PRESSED;
    d[17..23].copy_from_slice(&target.switch.0); // 起こす本体のアドレス (逆順)
    d[23] = 0x0F; // 意味は分かっていない (実物と同じ値)
    d
}

/// 信号を送って本体を起こす。戻ったとき、ドングルは ROM の状態 (元のアドレス) になっている。
/// 続けて使うには、`setup::init` でいつもどおり初期化する。
pub fn wake(
    link: &Link,
    opts: &setup::Options,
    target: &Target,
    timing: &Timing,
) -> Result<Outcome> {
    link.cmd(op::RESET, &[])
        .context("HCI Reset に失敗しました")?;
    let v = link.read_local_version()?;
    if v.manufacturer != realtek::MANUFACTURER_REALTEK {
        bail!(
            "このドングルでは、スリープから起こせません (アドレスを一時的に変えられる RTL8761B 系のドングルが必要です。確かめてあるのは TP-Link UB500 です)"
        );
    }
    // ここから先は、どこで止まっても元に戻す
    let result = imitate(link, opts, target, timing, v);
    if let Err(e) = &result {
        log::debug!("起こす処理を中止して、ドングルを元に戻します: {e:#}");
    }
    let restored = restore(link, timing);
    match (result, restored) {
        (result, Ok(())) => {
            link.check_quit()?;
            result
        }
        (Ok(_), Err(e)) => Err(e),
        (Err(cause), Err(e)) => {
            log::warn!("起こす処理も途中で失敗しています: {cause:#}");
            Err(e)
        }
    }
}

/// ドングルのアドレスを変えて、本体が接続してくるまで信号を送る。
fn imitate(
    link: &Link,
    opts: &setup::Options,
    target: &Target,
    timing: &Timing,
    v: LocalVersion,
) -> Result<Outcome> {
    // 抜き差しした直後は、捨てるファームウェアがまだ無い
    let v = if v.rom_chip().is_some() {
        v
    } else {
        link.drop_firmware(timing.drop_wait)?
    };
    let config = realtek::address_config(target.controller.addr);
    setup::load_realtek_firmware(link, &v, opts, Some(config))?;
    link.cmd(op::RESET, &[])
        .context("ファームウェア書き込み後の HCI Reset に失敗しました")?;
    let addr = link.read_bd_addr()?;
    if addr != target.controller.addr {
        bail!("ドングルのアドレスを変えられませんでした。信号は送っていません");
    }
    link.cmd(op::SET_EVENT_MASK, &EVENT_MASK.to_le_bytes())?;
    link.cmd(op::LE_SET_ADVERTISING_PARAMETERS, &ADVERTISING_PARAMETERS)?;
    let data = signal(target);
    let mut params = vec![data.len() as u8];
    params.extend_from_slice(&data);
    link.cmd(op::LE_SET_ADVERTISING_DATA, &params)?;
    link.forget_le_events();
    link.cmd(op::LE_SET_ADVERTISING_ENABLE, &[0x01])?;
    log::info!(
        "{} の信号を送っています (最長 {} 秒)…",
        target.controller.product_name(),
        timing.send_limit.as_secs()
    );
    wait_for_answer(link, target.switch, timing)
}

/// 本体が接続してくるのを待つ。接続してきたら、少しだけ待ってから戻る。
fn wait_for_answer(link: &Link, switch: BdAddr, timing: &Timing) -> Result<Outcome> {
    let started = Instant::now();
    let mut deadline = started + timing.send_limit;
    let mut outcome = Outcome::NoAnswer;
    while let Some(event) = link.next_le_event(deadline)? {
        let Some((status, peer)) = connection(&event) else {
            continue;
        };
        if status == 0 && peer == switch {
            log::info!(
                "Switch が反応しました ({:.1} 秒)",
                started.elapsed().as_secs_f32()
            );
            outcome = Outcome::Answered;
            deadline = Instant::now() + timing.after_answer;
        } else if outcome == Outcome::NoAnswer {
            // 相手が違う、または接続に失敗した。接続があると広告は止まるので、出し直して待ち続ける
            log::debug!("登録した Switch ではない接続か、失敗した接続です (0x{status:02X})");
            if let Err(e) = link.cmd(op::LE_SET_ADVERTISING_ENABLE, &[0x01]) {
                log::debug!("信号を出し直せません: {e:#}");
            }
        }
    }
    Ok(outcome)
}

/// ドングルを元のアドレスに戻す。ファームウェアを捨てさせて、ROM の状態になったことを確かめる。
/// 終了を頼まれていても最後まで進める。戻ったことを確かめられなければ `NotRestored`。
pub fn restore(link: &Link, timing: &Timing) -> Result<()> {
    link.clean_up(|| {
        let mut why = String::new();
        for attempt in 1..=RESTORE_ATTEMPTS {
            // 信号を止めてからリセットする。失敗しても、ファームウェアを捨てれば止まる
            // (本体が接続している間は、広告はもう止まっているので断られる)
            for (opcode, params) in [
                (op::LE_SET_ADVERTISING_ENABLE, &[0x00][..]),
                (op::RESET, &[]),
            ] {
                if let Err(e) = link.cmd(opcode, params) {
                    log::debug!("片付け: {e:#}");
                }
            }
            match link.drop_firmware(timing.drop_wait) {
                Ok(_) => {
                    log::debug!("ドングルを元のアドレスに戻しました");
                    return Ok(());
                }
                Err(e) => {
                    log::debug!("元に戻せません ({attempt} 回目): {e:#}");
                    why = format!("{e:#}");
                }
            }
        }
        Err(NotRestored(why).into())
    })
}

/// LE の接続ができた (または失敗した) ことを知らせるイベントなら、その結果と相手のアドレス。
/// Switch 2 が接続してくると、UB500 は標準の Connection Complete ではなく Enhanced の方を返す。
fn connection(event: &[u8]) -> Option<(u8, BdAddr)> {
    match event {
        // 種類、結果、ハンドル (2)、役割、アドレスの種類、アドレス (6)、…
        [
            evt::LE_CONNECTION_COMPLETE | evt::LE_ENHANCED_CONNECTION_COMPLETE,
            status,
            _,
            _,
            _,
            _,
            addr @ ..,
        ] if addr.len() >= 6 => Some((*status, BdAddr::from_slice(addr))),
        _ => None,
    }
}

/// 受け取った、任天堂のコントローラーの広告。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sighting {
    controller: WakeController,
    /// 公開アドレスで出しているか (まねられるのは公開アドレスだけ)
    public_addr: bool,
    /// 登録されている本体のアドレス。どこにも登録されていなければ None
    console: Option<BdAddr>,
}

/// 広告データから、メーカー独自データ (識別番号の後ろ) を取り出す。
fn manufacturer_data(mut adv: &[u8], company: u16) -> Option<&[u8]> {
    while let [len, rest @ ..] = adv {
        let len = *len as usize;
        if len == 0 || len > rest.len() {
            return None;
        }
        let (item, next) = rest.split_at(len);
        if let [0xFF, lo, hi, data @ ..] = item
            && u16::from_le_bytes([*lo, *hi]) == company
        {
            return Some(data);
        }
        adv = next;
    }
    None
}

/// LE の広告の通知から、任天堂のコントローラーのものを取り出す。
fn sightings(event: &[u8]) -> Vec<Sighting> {
    let mut out = Vec::new();
    let [evt::LE_ADVERTISING_REPORT, count, reports @ ..] = event else {
        return out;
    };
    let mut rest = reports;
    for _ in 0..*count {
        // 広告の種類、アドレスの種類、アドレス (6)、データの長さ、データ、電波の強さ
        let Some((head, tail)) = rest.split_at_checked(9) else {
            break;
        };
        let Some((data, tail)) = tail.split_at_checked(head[8] as usize) else {
            break;
        };
        rest = tail.get(1..).unwrap_or_default();
        // 不明 (3)、ベンダー ID (2)、製品番号 (2)、不明 (2)、印、本体のアドレス (6)、…
        let Some(d) = manufacturer_data(data, COMPANY_NINTENDO).filter(|d| d.len() >= 7) else {
            continue;
        };
        if u16::from_le_bytes([d[3], d[4]]) != VENDOR_NINTENDO {
            continue;
        }
        out.push(Sighting {
            controller: WakeController {
                addr: BdAddr::from_slice(&head[2..8]),
                product: u16::from_le_bytes([d[5], d[6]]),
            },
            public_addr: head[1] == 0,
            console: d
                .get(10..16)
                .map(BdAddr::from_slice)
                .filter(|a| a.0 != [0; 6]),
        });
    }
    out
}

/// コントローラーの広告を受信して、`switch` に登録されているコントローラーを探す。
/// ドングルは、`setup::init` で初期化しておくこと。
pub fn find_controller(link: &Link, switch: BdAddr, timing: &Timing) -> Result<WakeController> {
    link.cmd(op::LE_SET_SCAN_PARAMETERS, &SCAN_PARAMETERS)?;
    link.forget_le_events();
    // 同じ広告も毎回受け取る (ボタンを押す前と後で中身が変わるため)
    link.cmd(op::LE_SET_SCAN_ENABLE, &[0x01, 0x00])?;
    let result = listen(link, switch, timing);
    link.clean_up(|| {
        if let Err(e) = link.cmd(op::LE_SET_SCAN_ENABLE, &[0x00, 0x00]) {
            log::debug!("受信を止められません: {e:#}");
        }
    });
    result
}

fn listen(link: &Link, switch: BdAddr, timing: &Timing) -> Result<WakeController> {
    let deadline = Instant::now() + timing.find_limit;
    // 見つかったが使えないものがあれば、その理由
    let mut problem = None;
    while let Some(event) = link.next_le_event(deadline)? {
        for seen in sightings(&event) {
            let name = seen.controller.product_name();
            match seen.console {
                Some(console) if console == switch && seen.public_addr => {
                    return Ok(seen.controller);
                }
                Some(console) if console == switch => {
                    problem = Some(format!(
                        "{name} が見つかりましたが、まねられない種類のアドレスを使っています"
                    ));
                }
                Some(_) => {
                    problem.get_or_insert_with(|| {
                        format!(
                            "{name} が見つかりましたが、別の本体に登録されています。このツールでペアリングした Switch に登録してあるコントローラーを使ってください"
                        )
                    });
                }
                None => {
                    problem.get_or_insert_with(|| {
                        format!(
                            "{name} が見つかりましたが、どの本体にも登録されていません。先に Switch に登録してください"
                        )
                    });
                }
            }
        }
    }
    bail!(problem.unwrap_or_else(|| {
        "コントローラーの信号を受信できませんでした。プロコン2 は、Switch 2 とつながっている間は見つかりません。Switch 2 をスリープにしてからもう一度探し、ドングルの近くで HOME ボタンを押してください".to_string()
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn addr(s: &str) -> BdAddr {
        BdAddr::parse(s).unwrap()
    }

    /// 架空のアドレスを使う (実在する機器のアドレスは入れない)。
    fn target() -> Target {
        Target {
            controller: WakeController::from_address("11:22:33:44:55:66").unwrap(),
            switch: addr("98:B6:E9:12:34:56"),
        }
    }

    #[test]
    fn signal_matches_the_captured_format() {
        assert_eq!(
            signal(&target()),
            [
                0x02, 0x01, 0x06, 0x1B, 0xFF, 0x53, 0x05, 0x01, 0x00, 0x03, 0x7E, 0x05, 0x69, 0x20,
                0x00, 0x01, 0x81, 0x56, 0x34, 0x12, 0xE9, 0xB6, 0x98, 0x0F, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00
            ]
        );
        // 製品番号は、登録したコントローラーに合わせる
        let mut joycon = target();
        joycon.controller.product = 0x2066;
        assert_eq!(signal(&joycon)[12..14], [0x66, 0x20]);
    }

    #[test]
    fn both_kinds_of_connection_events_are_understood() {
        let mut head = vec![0x00, 0x40, 0x00, 0x01, 0x00];
        head.extend_from_slice(&addr("98:B6:E9:12:34:56").0);
        for (kind, tail) in [
            // 接続間隔 (4 = 5 ミリ秒)、遅延、監視時間、時計の精度
            (0x01, vec![0x04, 0x00, 0x00, 0x00, 0xC8, 0x00, 0x00]),
            // Enhanced では、その前に解決済みの私的アドレスが 2 つ入る
            (
                0x0A,
                [vec![0; 12], vec![0x04, 0, 0, 0, 0xC8, 0, 0]].concat(),
            ),
        ] {
            let event = [vec![kind], head.clone(), tail].concat();
            assert_eq!(
                connection(&event),
                Some((0x00, addr("98:B6:E9:12:34:56"))),
                "{kind:02X}"
            );
        }
        assert_eq!(connection(&[0x02, 0x00]), None);
        assert_eq!(connection(&[0x0A, 0x00, 0x40]), None);
    }

    /// LE の広告の通知を作る。
    pub fn report(sender: BdAddr, addr_type: u8, data: &[u8]) -> Vec<u8> {
        let mut e = vec![0x00, addr_type];
        e.extend_from_slice(&sender.0);
        e.push(data.len() as u8);
        e.extend_from_slice(data);
        e.push(0xC4); // -60 dBm
        e
    }

    #[test]
    fn controllers_are_recognised_in_advertisements() {
        let t = target();
        let mine = report(t.controller.addr, 0, &signal(&t));
        // 任天堂以外の機器の広告 (フラグと名前)、途中で切れた広告
        let other = report(addr("AA:BB:CC:00:00:01"), 1, &[2, 1, 6, 3, 9, b'T', b'V']);
        let event = [vec![0x02, 2], other.clone(), mine.clone()].concat();
        assert_eq!(
            sightings(&event),
            [Sighting {
                controller: t.controller,
                public_addr: true,
                console: Some(t.switch),
            }]
        );
        assert!(sightings(&[vec![0x02, 1], other].concat()).is_empty());
        let cut = [vec![0x02, 1], mine[..20].to_vec()].concat();
        assert!(sightings(&cut).is_empty());
        assert!(sightings(&[0x02]).is_empty());
        assert!(sightings(&[0x0A, 0x00]).is_empty());

        // どの本体にも登録されていないコントローラーは、本体のアドレスが 0
        let mut unpaired = signal(&t);
        unpaired[16..24].fill(0);
        let event = [vec![0x02, 1], report(t.controller.addr, 0, &unpaired)].concat();
        assert_eq!(sightings(&event)[0].console, None);

        // 長さの合わない項目があっても落ちない
        assert_eq!(manufacturer_data(&[5, 0xFF, 0x53], COMPANY_NINTENDO), None);
        assert_eq!(manufacturer_data(&[0, 0, 0], COMPANY_NINTENDO), None);
        assert_eq!(
            manufacturer_data(&[2, 1, 6, 4, 0xFF, 0x53, 0x05, 0x07], COMPANY_NINTENDO),
            Some(&[0x07][..])
        );
    }
}
