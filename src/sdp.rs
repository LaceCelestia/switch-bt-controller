//! 最小限の SDP サーバー。Pro Controller の HID レコードと PnP 情報レコードを返す。

/// Pro Controller の HID レポートディスクリプタ。
const HID_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x15, 0x00, 0x09, 0x04, 0xa1, 0x01, 0x85, 0x30, 0x05, 0x01, 0x05, 0x09, 0x19, 0x01,
    0x29, 0x0a, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x0a, 0x55, 0x00, 0x65, 0x00, 0x81, 0x02,
    0x05, 0x09, 0x19, 0x0b, 0x29, 0x0e, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x04, 0x81, 0x02,
    0x75, 0x01, 0x95, 0x02, 0x81, 0x03, 0x0b, 0x01, 0x00, 0x01, 0x00, 0xa1, 0x00, 0x0b, 0x30, 0x00,
    0x01, 0x00, 0x0b, 0x31, 0x00, 0x01, 0x00, 0x0b, 0x32, 0x00, 0x01, 0x00, 0x0b, 0x35, 0x00, 0x01,
    0x00, 0x15, 0x00, 0x27, 0xff, 0xff, 0x00, 0x00, 0x75, 0x10, 0x95, 0x04, 0x81, 0x02, 0xc0, 0x0b,
    0x39, 0x00, 0x01, 0x00, 0x15, 0x00, 0x25, 0x07, 0x35, 0x00, 0x46, 0x3b, 0x01, 0x65, 0x14, 0x75,
    0x04, 0x95, 0x01, 0x81, 0x02, 0x05, 0x09, 0x19, 0x0f, 0x29, 0x12, 0x15, 0x00, 0x25, 0x01, 0x75,
    0x01, 0x95, 0x04, 0x81, 0x02, 0x75, 0x08, 0x95, 0x34, 0x81, 0x03, 0x06, 0x00, 0xff, 0x85, 0x21,
    0x09, 0x01, 0x75, 0x08, 0x95, 0x3f, 0x81, 0x03, 0x85, 0x81, 0x09, 0x02, 0x75, 0x08, 0x95, 0x3f,
    0x81, 0x03, 0x85, 0x01, 0x09, 0x03, 0x75, 0x08, 0x95, 0x3f, 0x91, 0x83, 0x85, 0x10, 0x09, 0x04,
    0x75, 0x08, 0x95, 0x3f, 0x91, 0x83, 0x85, 0x80, 0x09, 0x05, 0x75, 0x08, 0x95, 0x3f, 0x91, 0x83,
    0x85, 0x82, 0x09, 0x06, 0x75, 0x08, 0x95, 0x3f, 0x91, 0x83, 0xc0,
];

// ---- データエレメントのエンコード ----

fn u8e(v: u8) -> Vec<u8> {
    vec![0x08, v]
}
fn u16e(v: u16) -> Vec<u8> {
    let b = v.to_be_bytes();
    vec![0x09, b[0], b[1]]
}
fn u32e(v: u32) -> Vec<u8> {
    let b = v.to_be_bytes();
    vec![0x0A, b[0], b[1], b[2], b[3]]
}
fn uuid(v: u16) -> Vec<u8> {
    let b = v.to_be_bytes();
    vec![0x19, b[0], b[1]]
}
fn boolean(v: bool) -> Vec<u8> {
    vec![0x28, v as u8]
}
fn with_len(short: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 3);
    if data.len() < 256 {
        out.push(short);
        out.push(data.len() as u8);
    } else {
        out.push(short + 1);
        out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(data);
    out
}
fn text(s: &[u8]) -> Vec<u8> {
    with_len(0x25, s)
}
fn seq(items: &[Vec<u8>]) -> Vec<u8> {
    with_len(0x35, &items.concat())
}

struct Record {
    handle: u32,
    /// レコードに含まれる 16bit UUID (検索パターンとの照合用)
    uuids: Vec<u16>,
    /// (属性 ID, エンコード済みの値)。属性 ID の昇順。
    attrs: Vec<(u16, Vec<u8>)>,
}

fn records(product_id: u16) -> Vec<Record> {
    let hid = Record {
        handle: 0x0001_0000,
        uuids: vec![0x1124, 0x0100, 0x0011, 0x1002],
        attrs: vec![
            (0x0000, u32e(0x0001_0000)),
            (0x0001, seq(&[uuid(0x1124)])),
            (
                0x0004,
                seq(&[seq(&[uuid(0x0100), u16e(0x0011)]), seq(&[uuid(0x0011)])]),
            ),
            (0x0005, seq(&[uuid(0x1002)])),
            (0x0006, seq(&[u16e(0x656e), u16e(0x006a), u16e(0x0100)])),
            (0x0009, seq(&[seq(&[uuid(0x1124), u16e(0x0100)])])),
            (
                0x000d,
                seq(&[seq(&[
                    seq(&[uuid(0x0100), u16e(0x0013)]),
                    seq(&[uuid(0x0011)]),
                ])]),
            ),
            (0x0100, text(b"Wireless Gamepad")),
            (0x0101, text(b"Gamepad")),
            (0x0102, text(b"Nintendo")),
            (0x0200, u16e(0x0100)),
            (0x0201, u16e(0x0111)),
            (0x0202, u8e(0x08)),
            (0x0203, u8e(0x00)),
            (0x0204, boolean(true)),
            (0x0205, boolean(true)),
            (0x0206, seq(&[seq(&[u8e(0x22), text(HID_DESCRIPTOR)])])),
            (0x0207, seq(&[seq(&[u16e(0x0409), u16e(0x0100)])])),
            (0x020b, u16e(0x0100)),
            (0x020c, u16e(0x0c80)),
            (0x020d, boolean(false)),
            (0x020e, boolean(true)),
            (0x020f, u16e(0x0640)),
            (0x0210, u16e(0x0320)),
        ],
    };
    let pnp = Record {
        handle: 0x0001_0001,
        uuids: vec![0x1200, 0x1002],
        attrs: vec![
            (0x0000, u32e(0x0001_0001)),
            (0x0001, seq(&[uuid(0x1200)])),
            (0x0005, seq(&[uuid(0x1002)])),
            (0x0200, u16e(0x0103)),     // DI 仕様バージョン
            (0x0201, u16e(0x057E)),     // Vendor ID: Nintendo
            (0x0202, u16e(product_id)), // Product ID
            (0x0203, u16e(0x0001)),     // Version
            (0x0204, boolean(true)),
            (0x0205, u16e(0x0002)), // Vendor ID Source: USB-IF
        ],
    };
    vec![hid, pnp]
}

// ---- データエレメントのデコード ----

/// (種別, データ部, エレメント全体の長さ)
fn parse_de(buf: &[u8]) -> Option<(u8, &[u8], usize)> {
    let hdr = *buf.first()?;
    let ty = hdr >> 3;
    let (hlen, dlen): (usize, usize) = match hdr & 7 {
        0 => (1, if ty == 0 { 0 } else { 1 }),
        1 => (1, 2),
        2 => (1, 4),
        3 => (1, 8),
        4 => (1, 16),
        5 => (2, *buf.get(1)? as usize),
        6 => (3, u16::from_be_bytes([*buf.get(1)?, *buf.get(2)?]) as usize),
        _ => (
            5,
            u32::from_be_bytes([*buf.get(1)?, *buf.get(2)?, *buf.get(3)?, *buf.get(4)?]) as usize,
        ),
    };
    let data = buf.get(hlen..hlen.checked_add(dlen)?)?;
    Some((ty, data, hlen + dlen))
}

const BASE_UUID_TAIL: [u8; 12] = [
    0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB,
];

/// UUID のシーケンスを解釈する。16bit に落とせない UUID は None (どのレコードにも一致しない)。
fn parse_uuid_list(de: &[u8]) -> Option<(Vec<Option<u16>>, usize)> {
    let (ty, mut data, total) = parse_de(de)?;
    if ty != 6 {
        return None;
    }
    let mut out = Vec::new();
    while !data.is_empty() {
        let (ty, d, n) = parse_de(data)?;
        if ty != 3 {
            return None;
        }
        out.push(match d.len() {
            2 => Some(u16::from_be_bytes([d[0], d[1]])),
            4 if d[0] == 0 && d[1] == 0 => Some(u16::from_be_bytes([d[2], d[3]])),
            16 if d[0] == 0 && d[1] == 0 && d[4..] == BASE_UUID_TAIL => {
                Some(u16::from_be_bytes([d[2], d[3]]))
            }
            _ => None,
        });
        data = &data[n..];
    }
    Some((out, total))
}

/// 属性 ID リスト (単独 ID または範囲) を解釈する。
fn parse_attr_list(de: &[u8]) -> Option<(Vec<(u16, u16)>, usize)> {
    let (ty, mut data, total) = parse_de(de)?;
    if ty != 6 {
        return None;
    }
    let mut out = Vec::new();
    while !data.is_empty() {
        let (ty, d, n) = parse_de(data)?;
        if ty != 1 {
            return None;
        }
        match d.len() {
            2 => {
                let id = u16::from_be_bytes([d[0], d[1]]);
                out.push((id, id));
            }
            4 => out.push((
                u16::from_be_bytes([d[0], d[1]]),
                u16::from_be_bytes([d[2], d[3]]),
            )),
            _ => return None,
        }
        data = &data[n..];
    }
    Some((out, total))
}

fn matches(rec: &Record, pattern: &[Option<u16>]) -> bool {
    !pattern.is_empty()
        && pattern
            .iter()
            .all(|u| u.is_some_and(|u| rec.uuids.contains(&u)))
}

fn attr_list(rec: &Record, ranges: &[(u16, u16)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, val) in &rec.attrs {
        if ranges.iter().any(|(lo, hi)| lo <= id && id <= hi) {
            body.extend_from_slice(&u16e(*id));
            body.extend_from_slice(val);
        }
    }
    with_len(0x35, &body)
}

const ERR_INVALID_HANDLE: u16 = 0x0002;
const ERR_INVALID_SYNTAX: u16 = 0x0003;
const ERR_INVALID_CONTINUATION: u16 = 0x0005;

fn pdu(id: u8, tid: u16, params: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + params.len());
    out.push(id);
    out.extend_from_slice(&tid.to_be_bytes());
    out.extend_from_slice(&(params.len() as u16).to_be_bytes());
    out.extend_from_slice(params);
    out
}

fn error(tid: u16, code: u16) -> Vec<u8> {
    pdu(0x01, tid, &code.to_be_bytes())
}

/// 継続状態 (自前の形式: 2 バイトのオフセット) を読む。
fn parse_continuation(buf: &[u8]) -> Option<usize> {
    match *buf.first()? {
        0 => Some(0),
        2 => Some(u16::from_be_bytes([*buf.get(1)?, *buf.get(2)?]) as usize),
        _ => None,
    }
}

/// 属性データを max_bytes ごとに分割して返す共通処理。
fn chunked(id: u8, tid: u16, full: &[u8], offset: usize, max_bytes: usize) -> Vec<u8> {
    if offset > full.len() {
        return error(tid, ERR_INVALID_CONTINUATION);
    }
    let n = max_bytes.max(7).min(full.len() - offset);
    let mut params = Vec::with_capacity(n + 5);
    params.extend_from_slice(&(n as u16).to_be_bytes());
    params.extend_from_slice(&full[offset..offset + n]);
    if offset + n < full.len() {
        params.push(2);
        params.extend_from_slice(&((offset + n) as u16).to_be_bytes());
    } else {
        params.push(0);
    }
    pdu(id, tid, &params)
}

/// SDP リクエスト PDU を処理し、レスポンス PDU を返す。
/// `mtu` は相手に送れる L2CAP ペイロードの上限、`product_id` は PnP 情報に載せるプロダクト ID。
pub fn handle_request(req: &[u8], mtu: usize, product_id: u16) -> Option<Vec<u8>> {
    if req.len() < 5 {
        return None;
    }
    let id = req[0];
    let tid = u16::from_be_bytes([req[1], req[2]]);
    let plen = u16::from_be_bytes([req[3], req[4]]) as usize;
    let Some(p) = req.get(5..5 + plen) else {
        return Some(error(tid, ERR_INVALID_SYNTAX));
    };
    // PDU ヘッダ(5) + バイト数(2) + 継続状態(3) を除いた分だけ載せられる
    let room = mtu.saturating_sub(10).max(7);
    let recs = records(product_id);
    let res = (|| -> Option<Vec<u8>> {
        match id {
            // ServiceSearchRequest
            0x02 => {
                let (pattern, n) = parse_uuid_list(p)?;
                let max = u16::from_be_bytes([*p.get(n)?, *p.get(n + 1)?]) as usize;
                let handles: Vec<u32> = recs
                    .iter()
                    .filter(|r| matches(r, &pattern))
                    .map(|r| r.handle)
                    .take(max)
                    .collect();
                let mut params = Vec::new();
                params.extend_from_slice(&(handles.len() as u16).to_be_bytes());
                params.extend_from_slice(&(handles.len() as u16).to_be_bytes());
                for h in handles {
                    params.extend_from_slice(&h.to_be_bytes());
                }
                params.push(0);
                Some(pdu(0x03, tid, &params))
            }
            // ServiceAttributeRequest
            0x04 => {
                let handle = u32::from_be_bytes([*p.first()?, *p.get(1)?, *p.get(2)?, *p.get(3)?]);
                let max = u16::from_be_bytes([*p.get(4)?, *p.get(5)?]) as usize;
                let (ranges, n) = parse_attr_list(p.get(6..)?)?;
                let Some(offset) = parse_continuation(p.get(6 + n..)?) else {
                    return Some(error(tid, ERR_INVALID_CONTINUATION));
                };
                let Some(rec) = recs.iter().find(|r| r.handle == handle) else {
                    return Some(error(tid, ERR_INVALID_HANDLE));
                };
                let full = attr_list(rec, &ranges);
                Some(chunked(0x05, tid, &full, offset, max.min(room)))
            }
            // ServiceSearchAttributeRequest
            0x06 => {
                let (pattern, n) = parse_uuid_list(p)?;
                let max = u16::from_be_bytes([*p.get(n)?, *p.get(n + 1)?]) as usize;
                let (ranges, m) = parse_attr_list(p.get(n + 2..)?)?;
                let Some(offset) = parse_continuation(p.get(n + 2 + m..)?) else {
                    return Some(error(tid, ERR_INVALID_CONTINUATION));
                };
                let lists: Vec<u8> = recs
                    .iter()
                    .filter(|r| matches(r, &pattern))
                    .flat_map(|r| attr_list(r, &ranges))
                    .collect();
                let full = with_len(0x35, &lists);
                Some(chunked(0x07, tid, &full, offset, max.min(room)))
            }
            _ => None,
        }
    })();
    Some(res.unwrap_or_else(|| error(tid, ERR_INVALID_SYNTAX)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssa_request(tid: u16, uuid16: u16, max: u16, cont: &[u8]) -> Vec<u8> {
        let mut p = seq(&[uuid(uuid16)]);
        p.extend_from_slice(&max.to_be_bytes());
        p.extend_from_slice(&seq(&[u32e(0x0000_FFFF)]));
        p.extend_from_slice(cont);
        pdu(0x06, tid, &p)
    }

    /// 継続状態をたどって属性リスト全体を取得する。
    fn fetch_all(uuid16: u16, max: u16) -> Vec<u8> {
        let mut cont = vec![0u8];
        let mut all = Vec::new();
        for _ in 0..100 {
            let rsp = handle_request(&ssa_request(7, uuid16, max, &cont), 672, 0x2009).unwrap();
            assert_eq!(rsp[0], 0x07);
            assert_eq!(u16::from_be_bytes([rsp[1], rsp[2]]), 7);
            let plen = u16::from_be_bytes([rsp[3], rsp[4]]) as usize;
            assert_eq!(rsp.len(), 5 + plen);
            let n = u16::from_be_bytes([rsp[5], rsp[6]]) as usize;
            assert!(n <= max as usize);
            all.extend_from_slice(&rsp[7..7 + n]);
            cont = rsp[7 + n..].to_vec();
            if cont == [0] {
                return all;
            }
        }
        panic!("continuation did not terminate");
    }

    #[test]
    fn hid_record_search() {
        let all = fetch_all(0x1124, 0xFFFF);
        let (ty, lists, total) = parse_de(&all).unwrap();
        assert_eq!((ty, total), (6, all.len()));
        // レコードは 1 件だけ
        let (ty, rec, n) = parse_de(lists).unwrap();
        assert_eq!(ty, 6);
        assert_eq!(n, lists.len());
        // 先頭は属性 0x0000 (レコードハンドル)
        assert_eq!(&rec[..8], &[0x09, 0x00, 0x00, 0x0A, 0x00, 0x01, 0x00, 0x00]);
        // HID ディスクリプタが含まれている
        assert!(
            rec.windows(HID_DESCRIPTOR.len())
                .any(|w| w == HID_DESCRIPTOR)
        );
    }

    #[test]
    fn continuation_gives_same_bytes() {
        assert_eq!(fetch_all(0x1124, 48), fetch_all(0x1124, 0xFFFF));
        // L2CAP (0x0100) での検索は HID レコードだけ、公開ブラウズ (0x1002) は両方
        assert_eq!(fetch_all(0x0100, 100), fetch_all(0x1124, 0xFFFF));
        assert!(fetch_all(0x1002, 100).len() > fetch_all(0x1124, 100).len());
    }

    #[test]
    fn unknown_uuid_gives_empty_list() {
        assert_eq!(fetch_all(0x110B, 100), vec![0x35, 0x00]);
    }

    #[test]
    fn service_search_and_attribute() {
        let mut p = seq(&[uuid(0x1200)]);
        p.extend_from_slice(&[0x00, 0x10, 0x00]);
        let rsp = handle_request(&pdu(0x02, 1, &p), 672, 0x2009).unwrap();
        assert_eq!(rsp, pdu(0x03, 1, &[0, 1, 0, 1, 0x00, 0x01, 0x00, 0x01, 0]));

        let mut p = 0x0001_0001u32.to_be_bytes().to_vec();
        p.extend_from_slice(&[0x01, 0x00]);
        p.extend_from_slice(&seq(&[u16e(0x0201)]));
        p.push(0);
        let rsp = handle_request(&pdu(0x04, 2, &p), 672, 0x2009).unwrap();
        assert_eq!(
            rsp,
            pdu(
                0x05,
                2,
                &[0, 8, 0x35, 6, 0x09, 0x02, 0x01, 0x09, 0x05, 0x7E, 0]
            )
        );

        // プロダクト ID は種類ごとに変わる (Joy-Con (L) = 0x2006)
        let mut p = 0x0001_0001u32.to_be_bytes().to_vec();
        p.extend_from_slice(&[0x01, 0x00]);
        p.extend_from_slice(&seq(&[u16e(0x0202)]));
        p.push(0);
        let rsp = handle_request(&pdu(0x04, 3, &p), 672, 0x2006).unwrap();
        assert_eq!(
            rsp,
            pdu(
                0x05,
                3,
                &[0, 8, 0x35, 6, 0x09, 0x02, 0x02, 0x09, 0x20, 0x06, 0]
            )
        );
    }

    #[test]
    fn malformed_is_error() {
        let rsp = handle_request(&pdu(0x06, 3, &[0x35, 0x40]), 672, 0x2009).unwrap();
        assert_eq!(rsp, pdu(0x01, 3, &[0x00, 0x03]));
    }
}
