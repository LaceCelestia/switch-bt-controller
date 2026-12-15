//! PC につないだゲームパッドの読み取り。
//!
//! XInput 対応パッドは XInput で、それ以外 (DirectInput のみのパッド) は winmm のジョイスティック API で読む。
//! どちらも Windows が標準で持つ DLL を直接呼ぶだけで、追加のドライバーやライブラリは要らない。
//! XInput パッドは winmm 側にも同じ機器として現れるので、二重に読まないよう
//! XInput パッドがつながっている間は winmm 側を読まない。

use std::time::{Duration, Instant};

use crate::mapping::{JoySnapshot, PadSnapshot};

/// つながっていない機器を探し直す間隔 (つながっていないスロットの問い合わせは遅いので毎回はしない)
const SCAN_INTERVAL: Duration = Duration::from_secs(1);

/// XInput の生値を割り当て用の値に直す。sticks は左 X, 左 Y, 右 X, 右 Y。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pad_snapshot(buttons: u16, triggers: [u8; 2], sticks: [i16; 4]) -> PadSnapshot {
    let n = |v: i16| (v as f32 / 32767.0).clamp(-1.0, 1.0);
    PadSnapshot {
        buttons,
        triggers: [triggers[0] as f32 / 255.0, triggers[1] as f32 / 255.0],
        sticks: [(n(sticks[0]), n(sticks[1])), (n(sticks[2]), n(sticks[3]))],
    }
}

/// winmm ジョイスティックの軸の範囲と、付いている軸。軸は x y z r u v の順。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JoyRange {
    pub present: [bool; 6],
    pub min: [u32; 6],
    pub max: [u32; 6],
    pub has_pov: bool,
}

/// winmm の生値を割り当て用の値に直す。pov は 1/100 度単位 (0 が上、時計回り)、中立は 0xFFFF。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn joy_snapshot(range: &JoyRange, pos: [u32; 6], buttons: u32, pov: u32) -> JoySnapshot {
    let mut axes = [0.0; 6];
    for i in 0..6 {
        if range.present[i] && range.max[i] > range.min[i] {
            let span = (range.max[i] - range.min[i]) as f32;
            let v = pos[i].saturating_sub(range.min[i]) as f32 / span;
            axes[i] = (v * 2.0 - 1.0).clamp(-1.0, 1.0);
        }
    }
    let pov = (range.has_pov && pov < 36000).then(|| {
        let a = (pov as f32 / 100.0).to_radians();
        let q = |v: f32| {
            if v > 0.38 {
                1
            } else if v < -0.38 {
                -1
            } else {
                0
            }
        };
        (q(a.sin()), q(a.cos()))
    });
    JoySnapshot { buttons, axes, pov }
}

/// 1 回分の読み取り結果。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PadPoll {
    pub pad: Option<PadSnapshot>,
    pub joy: Option<JoySnapshot>,
}

/// つながっているゲームパッドを見つけて読み続ける。
pub struct Gamepads {
    #[cfg(windows)]
    xinput: Option<sys::XInputGetState>,
    /// 使っている XInput パッドの番号 (0..4)
    pad_index: Option<u32>,
    /// 使っている winmm ジョイスティックの番号と軸の範囲、表示用の VID:PID
    joy: Option<(u32, JoyRange, (u16, u16))>,
    next_scan: Instant,
}

impl Default for Gamepads {
    fn default() -> Gamepads {
        Gamepads::new()
    }
}

impl Gamepads {
    pub fn new() -> Gamepads {
        Gamepads {
            #[cfg(windows)]
            xinput: sys::load_xinput(),
            pad_index: None,
            joy: None,
            next_scan: Instant::now(),
        }
    }

    /// 今使っているゲームパッドの説明。
    pub fn label(&self) -> Option<String> {
        if let Some(i) = self.pad_index {
            return Some(format!("XInput パッド {}", i + 1));
        }
        self.joy.as_ref().map(|(id, _, (vid, pid))| {
            format!(
                "ジョイスティック {} ({vid:04X}:{pid:04X}、XInput 非対応)",
                id + 1
            )
        })
    }

    /// 今の状態を読む。want_joy が false なら XInput 非対応パッドは探さない。
    #[cfg(windows)]
    pub fn poll(&mut self, want_joy: bool) -> PadPoll {
        let now = Instant::now();
        let scan = now >= self.next_scan;
        if scan {
            self.next_scan = now + SCAN_INTERVAL;
        }

        let mut pad = None;
        if let Some(get) = self.xinput {
            if let Some(i) = self.pad_index {
                pad = sys::read_xinput(get, i);
                if pad.is_none() {
                    self.pad_index = None;
                }
            } else if scan {
                for i in 0..4 {
                    if let Some(p) = sys::read_xinput(get, i) {
                        self.pad_index = Some(i);
                        pad = Some(p);
                        break;
                    }
                }
            }
        }

        let mut joy = None;
        if pad.is_some() || !want_joy {
            self.joy = None;
        } else if let Some((id, range, _)) = &self.joy {
            joy = sys::read_joy(*id, range);
            if joy.is_none() {
                self.joy = None;
            }
        } else if scan {
            for id in 0..sys::joy_count() {
                let Some((range, ids)) = sys::joy_caps(id) else {
                    continue;
                };
                if let Some(j) = sys::read_joy(id, &range) {
                    self.joy = Some((id, range, ids));
                    joy = Some(j);
                    break;
                }
            }
        }
        PadPoll { pad, joy }
    }

    #[cfg(not(windows))]
    pub fn poll(&mut self, _want_joy: bool) -> PadPoll {
        // ゲームパッドの読み取りは Windows の API に頼っているので、他の OS では常に「無し」
        let _ = (SCAN_INTERVAL, self.next_scan);
        PadPoll::default()
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;

    use super::{JoyRange, joy_snapshot, pad_snapshot};
    use crate::mapping::{JoySnapshot, PadSnapshot};

    /// XINPUT_STATE。Guide ボタンも返す非公開版が少し長い構造体を書く場合に備えて、末尾に余白を持たせる。
    #[repr(C)]
    #[derive(Default)]
    pub struct XState {
        packet: u32,
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        thumb_lx: i16,
        thumb_ly: i16,
        thumb_rx: i16,
        thumb_ry: i16,
        reserved: [u32; 4],
    }

    pub type XInputGetState = unsafe extern "system" fn(u32, *mut XState) -> u32;

    /// JOYINFOEX
    #[repr(C)]
    #[derive(Default)]
    struct JoyInfoEx {
        size: u32,
        flags: u32,
        pos: [u32; 6],
        buttons: u32,
        button_number: u32,
        pov: u32,
        reserved: [u32; 2],
    }

    /// JOYCAPSW
    #[repr(C)]
    struct JoyCapsW {
        mid: u16,
        pid: u16,
        name: [u16; 32],
        xmin: u32,
        xmax: u32,
        ymin: u32,
        ymax: u32,
        zmin: u32,
        zmax: u32,
        num_buttons: u32,
        period_min: u32,
        period_max: u32,
        rmin: u32,
        rmax: u32,
        umin: u32,
        umax: u32,
        vmin: u32,
        vmax: u32,
        caps: u32,
        max_axes: u32,
        num_axes: u32,
        max_buttons: u32,
        reg_key: [u16; 32],
        oem_vxd: [u16; 260],
    }

    const _: () = assert!(std::mem::size_of::<XState>() == 32);
    const _: () = assert!(std::mem::size_of::<JoyInfoEx>() == 52);
    const _: () = assert!(std::mem::size_of::<JoyCapsW>() == 728);

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0800;
    /// X Y Z R U V とボタン、ハットスイッチ (1/100 度単位)
    const JOY_RETURNALL: u32 = 0x00FF;
    const JOY_RETURNPOVCTS: u32 = 0x0200;
    const JOYCAPS_HASZ: u32 = 0x0001;
    const JOYCAPS_HASR: u32 = 0x0002;
    const JOYCAPS_HASU: u32 = 0x0004;
    const JOYCAPS_HASV: u32 = 0x0008;
    const JOYCAPS_HASPOV: u32 = 0x0010;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn joyGetNumDevs() -> u32;
        fn joyGetPosEx(id: u32, info: *mut JoyInfoEx) -> u32;
        fn joyGetDevCapsW(id: usize, caps: *mut JoyCapsW, size: u32) -> u32;
    }

    /// XInput の DLL を System32 から読み込む。無ければ None (XInput パッドは使えない)。
    pub fn load_xinput() -> Option<XInputGetState> {
        // (DLL 名, 序数 100 を持つか)。序数 100 は Guide ボタンも返す XInputGetState。
        for (dll, has_ex) in [
            ("xinput1_4.dll", true),
            ("xinput1_3.dll", true),
            ("xinput9_1_0.dll", false),
        ] {
            let name: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
            let module = unsafe {
                LoadLibraryExW(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if module.is_null() {
                continue;
            }
            let mut f = std::ptr::null_mut();
            if has_ex {
                f = unsafe { GetProcAddress(module, 100usize as *const u8) };
            }
            if f.is_null() {
                f = unsafe { GetProcAddress(module, c"XInputGetState".as_ptr().cast()) };
            }
            if !f.is_null() {
                return Some(unsafe { std::mem::transmute::<*mut c_void, XInputGetState>(f) });
            }
        }
        None
    }

    pub fn read_xinput(get: XInputGetState, index: u32) -> Option<PadSnapshot> {
        let mut s = XState::default();
        if unsafe { get(index, &mut s) } != 0 {
            return None;
        }
        Some(pad_snapshot(
            s.buttons,
            [s.left_trigger, s.right_trigger],
            [s.thumb_lx, s.thumb_ly, s.thumb_rx, s.thumb_ry],
        ))
    }

    pub fn joy_count() -> u32 {
        unsafe { joyGetNumDevs() }.min(16)
    }

    /// 軸の範囲と (VID, PID)。その番号に機器が無ければ None。
    pub fn joy_caps(id: u32) -> Option<(JoyRange, (u16, u16))> {
        let mut caps = std::mem::MaybeUninit::<JoyCapsW>::zeroed();
        let size = std::mem::size_of::<JoyCapsW>() as u32;
        if unsafe { joyGetDevCapsW(id as usize, caps.as_mut_ptr(), size) } != 0 {
            return None;
        }
        // 全フィールドが整数なので、ゼロ埋めした領域はそのまま有効な値
        let c = unsafe { caps.assume_init() };
        let range = JoyRange {
            present: [
                true,
                true,
                c.caps & JOYCAPS_HASZ != 0,
                c.caps & JOYCAPS_HASR != 0,
                c.caps & JOYCAPS_HASU != 0,
                c.caps & JOYCAPS_HASV != 0,
            ],
            min: [c.xmin, c.ymin, c.zmin, c.rmin, c.umin, c.vmin],
            max: [c.xmax, c.ymax, c.zmax, c.rmax, c.umax, c.vmax],
            has_pov: c.caps & JOYCAPS_HASPOV != 0,
        };
        Some((range, (c.mid, c.pid)))
    }

    pub fn read_joy(id: u32, range: &JoyRange) -> Option<JoySnapshot> {
        let mut info = JoyInfoEx {
            size: std::mem::size_of::<JoyInfoEx>() as u32,
            flags: JOY_RETURNALL | JOY_RETURNPOVCTS,
            ..JoyInfoEx::default()
        };
        if unsafe { joyGetPosEx(id, &mut info) } != 0 {
            return None;
        }
        // 中立のハットスイッチは 0xFFFF (機器によっては上位ワードにごみが入る)
        let pov = if info.pov & 0xFFFF == 0xFFFF {
            0xFFFF
        } else {
            info.pov
        };
        Some(joy_snapshot(range, info.pos, info.buttons, pov))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xinput_values() {
        let p = pad_snapshot(0x1001, [0, 255], [32767, -32768, 0, 16384]);
        assert_eq!(p.buttons, 0x1001);
        assert_eq!(p.triggers, [0.0, 1.0]);
        assert_eq!(p.sticks[0], (1.0, -1.0));
        assert_eq!(p.sticks[1].0, 0.0);
        assert!((p.sticks[1].1 - 0.5).abs() < 1e-3);
    }

    #[test]
    fn joystick_values() {
        let range = JoyRange {
            present: [true, true, true, false, false, false],
            min: [0, 0, 100, 0, 0, 0],
            max: [65535, 65535, 300, 65535, 0, 0],
            has_pov: true,
        };
        let j = joy_snapshot(&range, [0, 65535, 200, 65535, 7, 7], 0b101, 0xFFFF);
        // 付いていない軸や範囲の無い軸は 0 のまま
        assert_eq!(j.axes, [-1.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(j.buttons, 0b101);
        assert_eq!(j.pov, None);
        // 範囲の外の値は端に丸める
        let j = joy_snapshot(&range, [70000, 0, 50, 0, 0, 0], 0, 0xFFFF);
        assert_eq!(&j.axes[..3], [1.0, -1.0, -1.0]);
        // ハットスイッチは 8 方向 (右・上が正)
        let pov = |v: u32| joy_snapshot(&range, [0; 6], 0, v).pov;
        assert_eq!(pov(0), Some((0, 1)));
        assert_eq!(pov(4500), Some((1, 1)));
        assert_eq!(pov(9000), Some((1, 0)));
        assert_eq!(pov(13500), Some((1, -1)));
        assert_eq!(pov(18000), Some((0, -1)));
        assert_eq!(pov(22500), Some((-1, -1)));
        assert_eq!(pov(27000), Some((-1, 0)));
        assert_eq!(pov(31500), Some((-1, 1)));
        assert_eq!(pov(65535), None);
        let no_pov = JoyRange {
            has_pov: false,
            ..range
        };
        assert_eq!(joy_snapshot(&no_pov, [0; 6], 0, 0).pov, None);
    }

    #[test]
    fn polling_without_devices_is_safe() {
        // 実機の無い環境 (CI を含む) でも、DLL の読み込みと問い合わせが落ちずに「無し」を返す
        let mut pads = Gamepads::new();
        for _ in 0..3 {
            let p = pads.poll(true);
            if p.pad.is_none() && p.joy.is_none() {
                assert_eq!(pads.label(), None);
            } else {
                assert!(pads.label().is_some());
            }
        }
    }
}
