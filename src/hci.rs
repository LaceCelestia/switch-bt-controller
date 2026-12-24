//! HCI の定数・パケット組み立て・アドレス処理。

/// 切断の理由: 相手側が切った。
pub const REMOTE_TERMINATED: u8 = 0x13;

/// Bluetooth デバイスアドレス。HCI 上の並び（リトルエンディアン）のまま保持する。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BdAddr(pub [u8; 6]);

impl BdAddr {
    pub fn from_slice(b: &[u8]) -> BdAddr {
        let mut a = [0u8; 6];
        a.copy_from_slice(&b[..6]);
        BdAddr(a)
    }

    /// 表示用のビッグエンディアン順 (AA:BB:CC:DD:EE:FF の左から) のバイト列。
    pub fn to_be_bytes(self) -> [u8; 6] {
        let mut b = self.0;
        b.reverse();
        b
    }

    pub fn parse(s: &str) -> Option<BdAddr> {
        let parts: Vec<&str> = s.trim().split([':', '-']).collect();
        if parts.len() != 6 {
            return None;
        }
        let mut be = [0u8; 6];
        for (i, p) in parts.iter().enumerate() {
            be[i] = u8::from_str_radix(p, 16).ok()?;
        }
        be.reverse();
        Some(BdAddr(be))
    }
}

impl std::fmt::Display for BdAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let b = self.to_be_bytes();
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            b[0], b[1], b[2], b[3], b[4], b[5]
        )
    }
}

impl std::fmt::Debug for BdAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self}")
    }
}

pub mod op {
    // Link Control (OGF 0x01)
    pub const CREATE_CONNECTION: u16 = 0x0405;
    pub const DISCONNECT: u16 = 0x0406;
    pub const ACCEPT_CONNECTION_REQUEST: u16 = 0x0409;
    pub const REJECT_CONNECTION_REQUEST: u16 = 0x040A;
    pub const LINK_KEY_REQUEST_REPLY: u16 = 0x040B;
    pub const LINK_KEY_REQUEST_NEGATIVE_REPLY: u16 = 0x040C;
    pub const PIN_CODE_REQUEST_NEGATIVE_REPLY: u16 = 0x040E;
    pub const AUTHENTICATION_REQUESTED: u16 = 0x0411;
    pub const SET_CONNECTION_ENCRYPTION: u16 = 0x0413;
    pub const IO_CAPABILITY_REQUEST_REPLY: u16 = 0x042B;
    pub const USER_CONFIRMATION_REQUEST_REPLY: u16 = 0x042C;
    pub const USER_PASSKEY_REQUEST_NEGATIVE_REPLY: u16 = 0x042F;
    // Link Policy (OGF 0x02)
    pub const WRITE_DEFAULT_LINK_POLICY_SETTINGS: u16 = 0x080F;
    // Controller & Baseband (OGF 0x03)
    pub const SET_EVENT_MASK: u16 = 0x0C01;
    pub const RESET: u16 = 0x0C03;
    pub const WRITE_LOCAL_NAME: u16 = 0x0C13;
    pub const WRITE_PAGE_TIMEOUT: u16 = 0x0C18;
    pub const WRITE_SCAN_ENABLE: u16 = 0x0C1A;
    pub const WRITE_PAGE_SCAN_ACTIVITY: u16 = 0x0C1C;
    pub const WRITE_INQUIRY_SCAN_ACTIVITY: u16 = 0x0C1E;
    pub const WRITE_AUTHENTICATION_ENABLE: u16 = 0x0C20;
    pub const WRITE_CLASS_OF_DEVICE: u16 = 0x0C24;
    pub const WRITE_INQUIRY_MODE: u16 = 0x0C45;
    pub const WRITE_EXTENDED_INQUIRY_RESPONSE: u16 = 0x0C52;
    pub const WRITE_SIMPLE_PAIRING_MODE: u16 = 0x0C56;
    // Informational (OGF 0x04)
    pub const READ_LOCAL_VERSION_INFORMATION: u16 = 0x1001;
    pub const READ_BUFFER_SIZE: u16 = 0x1005;
    pub const READ_BD_ADDR: u16 = 0x1009;
    // LE Controller (OGF 0x08)
    pub const LE_SET_ADVERTISING_PARAMETERS: u16 = 0x2006;
    pub const LE_SET_ADVERTISING_DATA: u16 = 0x2008;
    pub const LE_SET_ADVERTISING_ENABLE: u16 = 0x200A;
    pub const LE_SET_SCAN_PARAMETERS: u16 = 0x200B;
    pub const LE_SET_SCAN_ENABLE: u16 = 0x200C;
    // Realtek vendor commands
    pub const RTL_DOWNLOAD: u16 = 0xFC20;
    /// 書き込んだファームウェアを捨てて ROM の状態に戻す。応答は返らないことがある
    pub const RTL_DROP_FIRMWARE: u16 = 0xFC66;
    pub const RTL_READ_ROM_VERSION: u16 = 0xFC6D;
}

pub mod evt {
    pub const CONNECTION_COMPLETE: u8 = 0x03;
    pub const CONNECTION_REQUEST: u8 = 0x04;
    pub const DISCONNECTION_COMPLETE: u8 = 0x05;
    pub const AUTHENTICATION_COMPLETE: u8 = 0x06;
    pub const ENCRYPTION_CHANGE: u8 = 0x08;
    pub const COMMAND_COMPLETE: u8 = 0x0E;
    pub const COMMAND_STATUS: u8 = 0x0F;
    pub const HARDWARE_ERROR: u8 = 0x10;
    pub const ROLE_CHANGE: u8 = 0x12;
    pub const NUMBER_OF_COMPLETED_PACKETS: u8 = 0x13;
    pub const MODE_CHANGE: u8 = 0x14;
    pub const PIN_CODE_REQUEST: u8 = 0x16;
    pub const LINK_KEY_REQUEST: u8 = 0x17;
    pub const LINK_KEY_NOTIFICATION: u8 = 0x18;
    pub const IO_CAPABILITY_REQUEST: u8 = 0x31;
    pub const IO_CAPABILITY_RESPONSE: u8 = 0x32;
    pub const USER_CONFIRMATION_REQUEST: u8 = 0x33;
    pub const USER_PASSKEY_REQUEST: u8 = 0x34;
    pub const SIMPLE_PAIRING_COMPLETE: u8 = 0x36;
    pub const LE_META: u8 = 0x3E;

    // LE Meta イベントの種類 (パラメータの先頭 1 バイト)
    pub const LE_CONNECTION_COMPLETE: u8 = 0x01;
    pub const LE_ADVERTISING_REPORT: u8 = 0x02;
    pub const LE_ENHANCED_CONNECTION_COMPLETE: u8 = 0x0A;
}

/// 受け取るイベントの種類 (Set Event Mask)。SSP 関連と LE Meta (ビット 61) まで含む。
pub const EVENT_MASK: u64 = 0x3DBF_F807_FFFB_FFFF;

/// HCI コマンドパケット（USB の control 転送にそのまま載せる形）を作る。
pub fn command(opcode: u16, params: &[u8]) -> Vec<u8> {
    assert!(params.len() <= 255);
    let mut v = Vec::with_capacity(3 + params.len());
    v.extend_from_slice(&opcode.to_le_bytes());
    v.push(params.len() as u8);
    v.extend_from_slice(params);
    v
}

/// HCI ステータスコードの簡単な説明。
pub fn status_name(code: u8) -> &'static str {
    match code {
        0x00 => "Success",
        0x01 => "Unknown HCI Command",
        0x02 => "Unknown Connection Identifier",
        0x04 => "Page Timeout",
        0x05 => "Authentication Failure",
        0x06 => "PIN or Key Missing",
        0x08 => "Connection Timeout",
        0x0B => "ACL Connection Already Exists",
        0x0C => "Command Disallowed",
        0x0D => "Connection Rejected (Limited Resources)",
        0x0F => "Connection Rejected (Unacceptable BD_ADDR)",
        0x12 => "Invalid HCI Command Parameters",
        0x13 => "Remote User Terminated Connection",
        0x16 => "Connection Terminated by Local Host",
        0x21 => "Role Change Not Allowed",
        0x22 => "LMP Response Timeout",
        0x35 => "Role Switch Failed",
        _ => "?",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addr_roundtrip() {
        let a = BdAddr::parse("98:B6:E9:12:34:56").unwrap();
        assert_eq!(a.0, [0x56, 0x34, 0x12, 0xE9, 0xB6, 0x98]);
        assert_eq!(a.to_string(), "98:B6:E9:12:34:56");
    }

    #[test]
    fn command_packet() {
        assert_eq!(command(op::RESET, &[]), vec![0x03, 0x0C, 0x00]);
        assert_eq!(command(op::WRITE_SCAN_ENABLE, &[3]), vec![0x1A, 0x0C, 1, 3]);
    }
}
