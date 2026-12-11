//! Pro Controller / Joy-Con のプロトコル層 (サブコマンド応答・SPI フラッシュ・入力レポート)。
//!
//! 参考: dekuNukem/Nintendo_Switch_Reverse_Engineering, joycontrol, NXBT

use std::time::{Duration, Instant};

/// エミュレートするコントローラーの種類。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Pro,
    JoyConL,
    JoyConR,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        match s.to_ascii_lowercase().replace('_', "-").as_str() {
            "pro" | "procon" | "pro-controller" => Some(Kind::Pro),
            "joycon-l" | "joy-con-l" | "jcl" | "l" => Some(Kind::JoyConL),
            "joycon-r" | "joy-con-r" | "jcr" | "r" => Some(Kind::JoyConR),
            _ => None,
        }
    }

    /// Bluetooth のデバイス名 (Switch はこの名前で種類を見分ける)。
    pub fn device_name(self) -> &'static str {
        match self {
            Kind::Pro => "Pro Controller",
            Kind::JoyConL => "Joy-Con (L)",
            Kind::JoyConR => "Joy-Con (R)",
        }
    }

    /// ファイル名やオプションに使う短い名前。
    pub fn slug(self) -> &'static str {
        match self {
            Kind::Pro => "pro",
            Kind::JoyConL => "joycon-l",
            Kind::JoyConR => "joycon-r",
        }
    }

    /// デバイス情報サブコマンドで返す種別。
    fn id(self) -> u8 {
        match self {
            Kind::JoyConL => 1,
            Kind::JoyConR => 2,
            Kind::Pro => 3,
        }
    }

    /// USB/Bluetooth のプロダクト ID (SDP の PnP 情報に載せる)。
    pub fn product_id(self) -> u16 {
        match self {
            Kind::JoyConL => 0x2006,
            Kind::JoyConR => 0x2007,
            Kind::Pro => 0x2009,
        }
    }

    pub fn has_left_stick(self) -> bool {
        self != Kind::JoyConR
    }

    pub fn has_right_stick(self) -> bool {
        self != Kind::JoyConL
    }

    /// 入力レポートの接続情報 (下位 4 ビット)。Joy-Con は 0xE、Pro Controller は 0。
    fn connection_info(self) -> u8 {
        match self {
            Kind::Pro => 0x00,
            _ => 0x0E,
        }
    }

    /// (本体色, ボタン色)
    fn colors(self) -> ([u8; 3], [u8; 3]) {
        match self {
            Kind::Pro => ([0x32, 0x32, 0x32], [0xFF, 0xFF, 0xFF]),
            Kind::JoyConL => ([0x0A, 0xB9, 0xE6], [0x00, 0x1E, 0x1E]), // ネオンブルー
            Kind::JoyConR => ([0xFF, 0x3C, 0x28], [0x1E, 0x0A, 0x0A]), // ネオンレッド
        }
    }

    /// 「持ちかた/順番を変える」画面で登録するときに押すボタン。
    pub fn register_buttons(self) -> &'static str {
        match self {
            Kind::Pro => "l r",
            _ => "sl sr",
        }
    }

    fn mask(self) -> u8 {
        match self {
            Kind::Pro => P,
            Kind::JoyConL => L,
            Kind::JoyConR => R,
        }
    }
}

/// ボタン状態。入力レポートの 3 バイトそのまま。
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Buttons(pub [u8; 3]);

const P: u8 = 1;
const L: u8 = 2;
const R: u8 = 4;

/// (名前, バイト位置, ビット, そのボタンを持つコントローラー)
const BUTTON_TABLE: &[(&str, usize, u8, u8)] = &[
    ("y", 0, 0x01, P | R),
    ("x", 0, 0x02, P | R),
    ("b", 0, 0x04, P | R),
    ("a", 0, 0x08, P | R),
    ("sr", 0, 0x10, R),
    ("sl", 0, 0x20, R),
    ("r", 0, 0x40, P | R),
    ("zr", 0, 0x80, P | R),
    ("minus", 1, 0x01, P | L),
    ("plus", 1, 0x02, P | R),
    ("rstick", 1, 0x04, P | R),
    ("lstick", 1, 0x08, P | L),
    ("home", 1, 0x10, P | R),
    ("capture", 1, 0x20, P | L),
    ("down", 2, 0x01, P | L),
    ("up", 2, 0x02, P | L),
    ("right", 2, 0x04, P | L),
    ("left", 2, 0x08, P | L),
    ("sr", 2, 0x10, L),
    ("sl", 2, 0x20, L),
    ("l", 2, 0x40, P | L),
    ("zl", 2, 0x80, P | L),
];

impl Buttons {
    /// ボタン名を解釈する。そのコントローラーに無いボタンはエラー。
    pub fn lookup(name: &str, kind: Kind) -> Result<Buttons, String> {
        let n = name.to_ascii_lowercase();
        let n = match n.as_str() {
            "+" => "plus",
            "-" => "minus",
            "ls" | "l3" => "lstick",
            "rs" | "r3" => "rstick",
            // Joy-Con は 1 本しか無いので stick だけでも押し込みを指せる
            "stick" if kind == Kind::JoyConL => "lstick",
            "stick" if kind == Kind::JoyConR => "rstick",
            "dup" => "up",
            "ddown" => "down",
            "dleft" => "left",
            "dright" => "right",
            other => other,
        };
        let mut known = false;
        for &(name, byte, bit, kinds) in BUTTON_TABLE {
            if name != n {
                continue;
            }
            known = true;
            if kinds & kind.mask() != 0 {
                let mut b = Buttons::default();
                b.0[byte] = bit;
                return Ok(b);
            }
        }
        if known {
            Err(format!("{} に {n} ボタンはありません", kind.device_name()))
        } else {
            Err(format!("不明なボタン: {name}"))
        }
    }

    /// そのコントローラーで使えるボタン名の一覧。
    pub fn names(kind: Kind) -> Vec<&'static str> {
        BUTTON_TABLE
            .iter()
            .filter(|(_, _, _, kinds)| kinds & kind.mask() != 0)
            .map(|(n, _, _, _)| *n)
            .collect()
    }

    pub fn insert(&mut self, other: Buttons) {
        for i in 0..3 {
            self.0[i] |= other.0[i];
        }
    }

    pub fn remove(&mut self, other: Buttons) {
        for i in 0..3 {
            self.0[i] &= !other.0[i];
        }
    }

    pub fn pressed_names(&self) -> Vec<&'static str> {
        BUTTON_TABLE
            .iter()
            .filter(|(_, byte, bit, _)| self.0[*byte] & bit != 0)
            .map(|(n, _, _, _)| *n)
            .collect()
    }
}

/// スティックのキャリブレーション (SPI フラッシュに入れる値と一致させる)。
#[derive(Clone, Copy)]
pub struct StickCal {
    pub center: (u16, u16),
    pub max_above: (u16, u16),
    pub min_below: (u16, u16),
}

pub const LEFT_CAL: StickCal = StickCal {
    center: (0x86F, 0x77C),
    max_above: (0x5BA, 0x62F),
    min_below: (0x5ED, 0x5B9),
};
pub const RIGHT_CAL: StickCal = StickCal {
    center: (0x816, 0x7DD),
    max_above: (0x586, 0x5E6),
    min_below: (0x5F2, 0x5FB),
};

fn pack12(a: u16, b: u16) -> [u8; 3] {
    [
        (a & 0xFF) as u8,
        (((b & 0xF) << 4) | (a >> 8)) as u8,
        (b >> 4) as u8,
    ]
}

impl StickCal {
    /// -1.0..=1.0 の倒し量を 12bit の生値に変換する (上・右が正)。
    pub fn raw(&self, x: f32, y: f32) -> (u16, u16) {
        fn axis(v: f32, center: u16, above: u16, below: u16) -> u16 {
            let v = v.clamp(-1.0, 1.0);
            let range = if v >= 0.0 { above } else { below } as f32;
            (center as f32 + v * range).round().clamp(0.0, 4095.0) as u16
        }
        (
            axis(x, self.center.0, self.max_above.0, self.min_below.0),
            axis(y, self.center.1, self.max_above.1, self.min_below.1),
        )
    }
}

/// SPI フラッシュの内容。未設定の領域は 0xFF。
struct Flash {
    regions: Vec<(u32, Vec<u8>)>,
}

impl Flash {
    fn new(kind: Kind) -> Flash {
        let mut stick_params: [u8; 18] = [
            0x0F, 0x30, 0x61, 0x96, 0x30, 0xF3, 0xD4, 0x14, 0x54, 0x41, 0x15, 0x54, 0xC7, 0x79,
            0x9C, 0x33, 0x36, 0x63,
        ];
        if kind != Kind::Pro {
            stick_params[3] = 0xAE; // Joy-Con はデッドゾーンが違う
        }
        let mut regions = Vec::new();
        // 6 軸センサーの工場出荷時キャリブレーション
        regions.push((
            0x6020,
            vec![
                0xD3, 0xFF, 0xD5, 0xFF, 0x55, 0x01, 0x00, 0x40, 0x00, 0x40, 0x00, 0x40, 0x19, 0x00,
                0xDD, 0xFF, 0xDC, 0xFF, 0x3B, 0x34, 0x3B, 0x34, 0x3B, 0x34,
            ],
        ));
        // スティックの工場出荷時キャリブレーション (左: 最大/中心/最小、右: 中心/最小/最大)
        // 付いていない側のスティックは未書き込み (0xFF) のまま
        let mut cal = Vec::new();
        if kind.has_left_stick() {
            cal.extend_from_slice(&pack12(LEFT_CAL.max_above.0, LEFT_CAL.max_above.1));
            cal.extend_from_slice(&pack12(LEFT_CAL.center.0, LEFT_CAL.center.1));
            cal.extend_from_slice(&pack12(LEFT_CAL.min_below.0, LEFT_CAL.min_below.1));
        } else {
            cal.extend_from_slice(&[0xFF; 9]);
        }
        if kind.has_right_stick() {
            cal.extend_from_slice(&pack12(RIGHT_CAL.center.0, RIGHT_CAL.center.1));
            cal.extend_from_slice(&pack12(RIGHT_CAL.min_below.0, RIGHT_CAL.min_below.1));
            cal.extend_from_slice(&pack12(RIGHT_CAL.max_above.0, RIGHT_CAL.max_above.1));
        } else {
            cal.extend_from_slice(&[0xFF; 9]);
        }
        regions.push((0x603D, cal));
        // 本体色・ボタン色
        let (body, buttons) = kind.colors();
        regions.push((0x6050, [body, buttons].concat()));
        // センサーの水平オフセットと左スティックのパラメータ
        let mut p = match kind {
            Kind::Pro => vec![0x50, 0xFD, 0x00, 0x00, 0xC6, 0x0F],
            Kind::JoyConL => vec![0x5E, 0x01, 0x00, 0x00, 0xF1, 0x0F],
            Kind::JoyConR => vec![0x5E, 0x01, 0x00, 0x00, 0x0F, 0xF0],
        };
        p.extend_from_slice(&stick_params);
        regions.push((0x6080, p));
        // 右スティックのパラメータ
        regions.push((0x6098, stick_params.to_vec()));
        Flash { regions }
    }

    fn read(&self, addr: u32, len: usize) -> Vec<u8> {
        let mut out = vec![0xFF; len];
        for (base, data) in &self.regions {
            for (i, b) in data.iter().enumerate() {
                let a = base + i as u32;
                if a >= addr && ((a - addr) as usize) < len {
                    out[(a - addr) as usize] = *b;
                }
            }
        }
        out
    }
}

/// 入力レポートの長さ (先頭の 0xA1 を含む)。
pub const REPORT_LEN: usize = 50;
const VIBRATOR_BYTES: [u8; 4] = [0xA0, 0xB0, 0xC0, 0x90];

pub struct ProCon {
    pub kind: Kind,
    /// 自分の BD_ADDR (表示順 = ビッグエンディアン)
    addr_be: [u8; 6],
    flash: Flash,
    pub buttons: Buttons,
    pub left_stick: (u16, u16),
    pub right_stick: (u16, u16),
    device_info_queried: bool,
    pub got_output: bool,
    pub mode: Option<u8>,
    pub vibration_enabled: bool,
    pub imu_enabled: bool,
    pub player_lights: Option<u8>,
    started: Instant,
    vibrator_idx: usize,
}

impl ProCon {
    pub fn new(kind: Kind, addr_be: [u8; 6]) -> ProCon {
        ProCon {
            kind,
            addr_be,
            flash: Flash::new(kind),
            buttons: Buttons::default(),
            // 付いていない側のスティックは 0 のまま送る
            left_stick: if kind.has_left_stick() {
                LEFT_CAL.center
            } else {
                (0, 0)
            },
            right_stick: if kind.has_right_stick() {
                RIGHT_CAL.center
            } else {
                (0, 0)
            },
            device_info_queried: false,
            got_output: false,
            mode: None,
            vibration_enabled: false,
            imu_enabled: false,
            player_lights: None,
            started: Instant::now(),
            vibrator_idx: 0,
        }
    }

    /// Switch がコントローラーとして認識し終えたか (プレイヤーランプが設定された)。
    pub fn is_ready(&self) -> bool {
        // プレイヤーランプの設定は初期化のやり取りの最後に来る
        self.player_lights.is_some()
    }

    /// 次の入力レポートまでの間隔。
    pub fn report_interval(&self) -> Duration {
        if !self.got_output {
            // Switch が話しかけてくるまでは 1 秒ごとに存在を知らせる
            Duration::from_secs(1)
        } else if !self.is_ready() {
            Duration::from_millis(66)
        } else {
            Duration::from_millis(15)
        }
    }

    fn base_report(&mut self, id: u8) -> Vec<u8> {
        let mut r = vec![0u8; REPORT_LEN];
        r[0] = 0xA1;
        r[1] = id;
        // タイマーは実機同様おおよそ 5ms 刻みで進める
        r[2] = (self.started.elapsed().as_millis() / 5) as u8;
        if self.device_info_queried {
            r[3] = 0x90 | self.kind.connection_info(); // バッテリー満充電 + 接続情報
            r[4..7].copy_from_slice(&self.buttons.0);
            r[7..10].copy_from_slice(&pack12(self.left_stick.0, self.left_stick.1));
            r[10..13].copy_from_slice(&pack12(self.right_stick.0, self.right_stick.1));
            r[13] = VIBRATOR_BYTES[self.vibrator_idx];
        }
        r
    }

    /// 0x30 フル入力レポート。
    pub fn input_report(&mut self) -> Vec<u8> {
        let mut r = self.base_report(0x30);
        if self.imu_enabled {
            // 机に置いた状態の実機から取った静止時の 6 軸データ (3 サンプル)
            const IMU: [u8; 36] = [
                0x75, 0xFD, 0xFD, 0xFF, 0x09, 0x10, 0x21, 0x00, 0xD5, 0xFF, 0xE0, 0xFF, 0x72, 0xFD,
                0xF9, 0xFF, 0x0A, 0x10, 0x22, 0x00, 0xD5, 0xFF, 0xE0, 0xFF, 0x76, 0xFD, 0xFC, 0xFF,
                0x09, 0x10, 0x23, 0x00, 0xD5, 0xFF, 0xE0, 0xFF,
            ];
            r[14..50].copy_from_slice(&IMU);
        }
        r
    }

    /// Switch からの出力レポート (先頭 0xA2) を処理する。
    /// サブコマンドだった場合は 0x21 応答レポートを返す。
    pub fn handle_output(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        if data.len() < 2 || data[0] != 0xA2 {
            return None;
        }
        self.got_output = true;
        // 0x01: 振動 + サブコマンド, 0x10: 振動のみ, 0x11: NFC/IR MCU
        if data[1] != 0x01 || data.len() < 12 {
            return None;
        }
        let sub = data[11];
        let args = &data[12..];
        let arg = |i: usize| args.get(i).copied().unwrap_or(0);

        self.vibrator_idx = (self.vibrator_idx + 1) % VIBRATOR_BYTES.len();
        if sub == 0x02 {
            self.device_info_queried = true;
        }
        let mut r = self.base_report(0x21);
        r[15] = sub;
        match sub {
            // デバイス情報
            0x02 => {
                r[14] = 0x82;
                r[16] = 0x03; // ファームウェア 3.139
                r[17] = 0x8B;
                r[18] = self.kind.id();
                r[19] = 0x02;
                r[20..26].copy_from_slice(&self.addr_be);
                r[26] = 0x01;
                r[27] = 0x01; // 色は SPI の値を使う
            }
            // 入力レポートモード設定
            0x03 => {
                r[14] = 0x80;
                self.mode = Some(arg(0));
            }
            // L/R ボタンを押していた時間
            0x04 => {
                r[14] = 0x83;
            }
            // 出荷状態の解除
            0x08 => {
                r[14] = 0x80;
            }
            // SPI フラッシュ読み出し
            0x10 => {
                let addr = u32::from_le_bytes([arg(0), arg(1), arg(2), arg(3)]);
                let len = (arg(4) as usize).min(0x1D);
                r[14] = 0x90;
                r[16..20].copy_from_slice(&addr.to_le_bytes());
                r[20] = len as u8;
                r[21..21 + len].copy_from_slice(&self.flash.read(addr, len));
            }
            // NFC/IR MCU 設定
            0x21 => {
                r[14] = 0xA0;
                r[16..24].copy_from_slice(&[0x01, 0x00, 0xFF, 0x00, 0x08, 0x00, 0x1B, 0x01]);
                r[49] = 0xC8;
            }
            // NFC/IR MCU 状態
            0x22 => {
                r[14] = 0x80;
            }
            // プレイヤーランプ
            0x30 => {
                r[14] = 0x80;
                self.player_lights = Some(arg(0));
            }
            // ホームボタンのランプ
            0x38 => {
                r[14] = 0x80;
            }
            // 6 軸センサー有効化
            0x40 => {
                r[14] = 0x80;
                self.imu_enabled = arg(0) == 0x01;
            }
            // 6 軸センサー感度
            0x41 => {
                r[14] = 0x80;
            }
            // 振動有効化
            0x48 => {
                r[14] = 0x80;
                self.vibration_enabled = true;
            }
            _ => {
                log::debug!("未対応のサブコマンド 0x{sub:02X} (args {:02X?})", args);
                r[14] = 0x80;
            }
        }
        Some(r)
    }
}

/// プレイヤーランプのビット列からプレイヤー番号を求める。
pub fn player_number(bits: u8) -> Option<u8> {
    match bits {
        0x01 | 0x10 => Some(1),
        0x03 | 0x30 => Some(2),
        0x07 | 0x70 => Some(3),
        0x0F | 0xF0 => Some(4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subcommand(sub: u8, args: &[u8]) -> Vec<u8> {
        let mut d = vec![
            0xA2, 0x01, 0x00, 0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40, sub,
        ];
        d.extend_from_slice(args);
        d.resize(50, 0);
        d
    }

    #[test]
    fn device_info() {
        let mut p = ProCon::new(Kind::Pro, [0x98, 0xB6, 0xE9, 0x01, 0x02, 0x03]);
        let r = p.handle_output(&subcommand(0x02, &[])).unwrap();
        assert_eq!(r.len(), REPORT_LEN);
        assert_eq!(&r[..2], &[0xA1, 0x21]);
        assert_eq!(r[3], 0x90);
        assert_eq!(
            &r[14..28],
            &[
                0x82, 0x02, 0x03, 0x8B, 0x03, 0x02, 0x98, 0xB6, 0xE9, 0x01, 0x02, 0x03, 0x01, 0x01
            ]
        );
    }

    #[test]
    fn spi_read_stick_calibration() {
        let mut p = ProCon::new(Kind::Pro, [0; 6]);
        let r = p
            .handle_output(&subcommand(0x10, &[0x3D, 0x60, 0x00, 0x00, 0x19]))
            .unwrap();
        assert_eq!(&r[14..21], &[0x90, 0x10, 0x3D, 0x60, 0x00, 0x00, 0x19]);
        // 実機 (NXBT が使っている値) と同じ並びになること
        assert_eq!(
            &r[21..39],
            &[
                0xBA, 0xF5, 0x62, 0x6F, 0xC8, 0x77, 0xED, 0x95, 0x5B, 0x16, 0xD8, 0x7D, 0xF2, 0xB5,
                0x5F, 0x86, 0x65, 0x5E
            ]
        );
        assert_eq!(r[39], 0xFF);
        assert_eq!(&r[40..46], &[0x32, 0x32, 0x32, 0xFF, 0xFF, 0xFF]);
    }

    #[test]
    fn spi_read_blank_and_params() {
        let mut p = ProCon::new(Kind::Pro, [0; 6]);
        let r = p
            .handle_output(&subcommand(0x10, &[0x00, 0x60, 0x00, 0x00, 0x10]))
            .unwrap();
        assert!(r[21..37].iter().all(|b| *b == 0xFF));
        let r = p
            .handle_output(&subcommand(0x10, &[0x80, 0x60, 0x00, 0x00, 0x18]))
            .unwrap();
        assert_eq!(&r[21..27], &[0x50, 0xFD, 0x00, 0x00, 0xC6, 0x0F]);
        assert_eq!(&r[27..30], &[0x0F, 0x30, 0x61]);
    }

    #[test]
    fn handshake_state() {
        let mut p = ProCon::new(Kind::Pro, [0; 6]);
        assert_eq!(p.report_interval(), Duration::from_secs(1));
        // デバイス情報を聞かれるまではボタン等を載せない
        p.buttons.insert(Buttons::lookup("a", Kind::Pro).unwrap());
        assert_eq!(p.input_report()[3..14], [0u8; 11]);
        p.handle_output(&subcommand(0x02, &[]));
        assert_eq!(p.report_interval(), Duration::from_millis(66));
        p.handle_output(&subcommand(0x03, &[0x30]));
        p.handle_output(&subcommand(0x48, &[0x01]));
        assert!(p.vibration_enabled && !p.is_ready());
        p.handle_output(&subcommand(0x30, &[0x01]));
        assert!(p.is_ready());
        assert_eq!(p.report_interval(), Duration::from_millis(15));
        assert_eq!(p.mode, Some(0x30));
        assert_eq!(player_number(p.player_lights.unwrap()), Some(1));
        let r = p.input_report();
        assert_eq!(r.len(), REPORT_LEN);
        assert_eq!(r[1], 0x30);
        assert_eq!(r[4], 0x08);
        // スティックは中心
        assert_eq!(&r[7..13], &[0x6F, 0xC8, 0x77, 0x16, 0xD8, 0x7D]);
    }

    #[test]
    fn rumble_only_has_no_reply() {
        let mut p = ProCon::new(Kind::Pro, [0; 6]);
        let mut d = vec![0xA2, 0x10];
        d.resize(50, 0);
        assert!(p.handle_output(&d).is_none());
        assert!(p.got_output);
    }

    #[test]
    fn buttons_and_sticks() {
        let mut b = Buttons::default();
        b.insert(Buttons::lookup("ZL", Kind::Pro).unwrap());
        b.insert(Buttons::lookup("home", Kind::Pro).unwrap());
        b.insert(Buttons::lookup("+", Kind::Pro).unwrap());
        assert_eq!(b.0, [0x00, 0x12, 0x80]);
        b.remove(Buttons::lookup("home", Kind::Pro).unwrap());
        assert_eq!(b.pressed_names(), vec!["plus", "zl"]);
        assert!(Buttons::lookup("nope", Kind::Pro).is_err());

        assert_eq!(LEFT_CAL.raw(0.0, 0.0), LEFT_CAL.center);
        assert_eq!(LEFT_CAL.raw(1.0, -1.0), (0x86F + 0x5BA, 0x77C - 0x5B9));
        assert_eq!(RIGHT_CAL.raw(-2.0, 1.0), (0x816 - 0x5F2, 0x7DD + 0x5E6));
    }

    #[test]
    fn joycon_l_identity_and_flash() {
        let mut p = ProCon::new(Kind::JoyConL, [1, 2, 3, 4, 5, 6]);
        let r = p.handle_output(&subcommand(0x02, &[])).unwrap();
        assert_eq!(r[3], 0x9E);
        assert_eq!(r[18], 0x01);
        // 右スティックは無いので 0、左は中心
        assert_eq!(&r[7..13], &[0x6F, 0xC8, 0x77, 0x00, 0x00, 0x00]);

        let r = p
            .handle_output(&subcommand(0x10, &[0x3D, 0x60, 0x00, 0x00, 0x19]))
            .unwrap();
        assert_eq!(&r[21..24], &[0xBA, 0xF5, 0x62]);
        assert!(r[30..39].iter().all(|b| *b == 0xFF));
        assert_eq!(&r[40..46], &[0x0A, 0xB9, 0xE6, 0x00, 0x1E, 0x1E]);

        let r = p
            .handle_output(&subcommand(0x10, &[0x80, 0x60, 0x00, 0x00, 0x18]))
            .unwrap();
        assert_eq!(&r[21..27], &[0x5E, 0x01, 0x00, 0x00, 0xF1, 0x0F]);
        assert_eq!(r[30], 0xAE);
    }

    #[test]
    fn joycon_r_identity_and_flash() {
        let mut p = ProCon::new(Kind::JoyConR, [0; 6]);
        let r = p.handle_output(&subcommand(0x02, &[])).unwrap();
        assert_eq!((r[3], r[18]), (0x9E, 0x02));
        assert_eq!(&r[7..13], &[0x00, 0x00, 0x00, 0x16, 0xD8, 0x7D]);

        let r = p
            .handle_output(&subcommand(0x10, &[0x3D, 0x60, 0x00, 0x00, 0x19]))
            .unwrap();
        assert!(r[21..30].iter().all(|b| *b == 0xFF));
        assert_eq!(&r[30..33], &[0x16, 0xD8, 0x7D]);

        let r = p
            .handle_output(&subcommand(0x10, &[0x80, 0x60, 0x00, 0x00, 0x18]))
            .unwrap();
        assert_eq!(&r[21..27], &[0x5E, 0x01, 0x00, 0x00, 0x0F, 0xF0]);
        let r = p
            .handle_output(&subcommand(0x10, &[0x98, 0x60, 0x00, 0x00, 0x12]))
            .unwrap();
        assert_eq!(&r[21..25], &[0x0F, 0x30, 0x61, 0xAE]);
    }

    #[test]
    fn buttons_per_kind() {
        // SL / SR は左右で入るバイトが違う
        assert_eq!(
            Buttons::lookup("sl", Kind::JoyConL).unwrap().0,
            [0, 0, 0x20]
        );
        assert_eq!(
            Buttons::lookup("sr", Kind::JoyConL).unwrap().0,
            [0, 0, 0x10]
        );
        assert_eq!(
            Buttons::lookup("SL", Kind::JoyConR).unwrap().0,
            [0x20, 0, 0]
        );
        assert_eq!(
            Buttons::lookup("sr", Kind::JoyConR).unwrap().0,
            [0x10, 0, 0]
        );
        // 無いボタンはエラー
        assert!(Buttons::lookup("sl", Kind::Pro).is_err());
        assert!(Buttons::lookup("a", Kind::JoyConL).is_err());
        assert!(Buttons::lookup("up", Kind::JoyConR).is_err());
        assert!(Buttons::lookup("home", Kind::JoyConL).is_err());
        assert_eq!(
            Buttons::lookup("home", Kind::JoyConR).unwrap().0,
            [0, 0x10, 0]
        );
        assert_eq!(
            Buttons::lookup("capture", Kind::JoyConL).unwrap().0,
            [0, 0x20, 0]
        );
        // stick はその Joy-Con のスティック押し込み
        assert_eq!(
            Buttons::lookup("stick", Kind::JoyConL).unwrap().0,
            [0, 0x08, 0]
        );
        assert_eq!(
            Buttons::lookup("stick", Kind::JoyConR).unwrap().0,
            [0, 0x04, 0]
        );
        assert_eq!(Buttons::names(Kind::Pro).len(), 18);
        assert_eq!(Buttons::names(Kind::JoyConL).len(), 11);
        assert_eq!(Buttons::names(Kind::JoyConR).len(), 11);

        assert_eq!(Kind::parse("Joy-Con-L"), Some(Kind::JoyConL));
        assert_eq!(Kind::parse("jcr"), Some(Kind::JoyConR));
        assert_eq!(Kind::parse("pro"), Some(Kind::Pro));
        assert_eq!(Kind::parse("wii"), None);
    }
}
