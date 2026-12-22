//! 画面の文字。OS に入っている日本語の UI 用フォントを使う。
//!
//! Windows のフォントファイル (.ttc) は 1 つに複数の書体が入っているので、名前で書体を選ぶ。
//! ファイルは十数 MB あるので、読み込まずにメモリへ割り付けて、使う部分だけを OS に読ませる。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::epaint::text::Blob;
use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

use crate::theme::BOLD;

/// 候補のフォントファイルと、その中から使いたい書体の名前 (英語のフルネーム)。
/// 名前が空なら、ファイルの最初の書体を使う。
type Candidate = (&'static str, &'static [&'static str]);

#[cfg(windows)]
mod candidates {
    use super::Candidate;

    pub const REGULAR: &[Candidate] = &[
        ("YuGothM.ttc", &["Yu Gothic UI", "Yu Gothic UI Regular"]),
        ("meiryo.ttc", &["Meiryo UI"]),
        ("msgothic.ttc", &["MS UI Gothic"]),
    ];
    pub const BOLD: &[Candidate] = &[
        ("YuGothB.ttc", &["Yu Gothic UI Semibold"]),
        ("YuGothB.ttc", &["Yu Gothic UI Bold"]),
        ("meiryob.ttc", &["Meiryo UI Bold"]),
    ];
    /// 日本語のフォントに無い記号や文字を補う
    pub const EXTRA: &[Candidate] = &[("segoeui.ttf", &[])];
    pub const MONO: &[Candidate] = &[("consola.ttf", &[])];
}

#[cfg(not(windows))]
mod candidates {
    use super::Candidate;

    // Windows 以外は表示の確認にしか使わないので、よくある場所だけを探す
    pub const REGULAR: &[Candidate] = &[
        (
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            &["Noto Sans CJK JP", "Noto Sans CJK JP Regular"],
        ),
        ("/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf", &[]),
    ];
    pub const BOLD: &[Candidate] = &[(
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
        &["Noto Sans CJK JP Bold"],
    )];
    pub const EXTRA: &[Candidate] = &[];
    pub const MONO: &[Candidate] = &[];
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    let b = data.get(at..at + 2)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn be32(data: &[u8], at: usize) -> Option<usize> {
    let b = data.get(at..at + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

/// フォントファイルに入っている書体の名前 (英語のフルネーム) を、番号順に返す。
pub fn face_names(data: &[u8]) -> Vec<Option<String>> {
    let fonts: Vec<usize> = if data.get(..4) == Some(b"ttcf".as_slice()) {
        let count = be32(data, 8).unwrap_or(0).min(64);
        (0..count).filter_map(|i| be32(data, 12 + i * 4)).collect()
    } else {
        vec![0]
    };
    fonts.into_iter().map(|at| full_name(data, at)).collect()
}

/// font の位置から始まる書体の、名前の表 (name) にあるフルネーム。
fn full_name(data: &[u8], font: usize) -> Option<String> {
    let tables = be16(data, font + 4)? as usize;
    let name = (0..tables).find_map(|i| {
        let record = font + 12 + i * 16;
        if data.get(record..record + 4)? == b"name" {
            be32(data, record + 8)
        } else {
            None
        }
    })?;
    let count = be16(data, name + 2)? as usize;
    let strings = name + be16(data, name + 4)? as usize;
    let mut found = None;
    for i in 0..count {
        let record = name + 6 + i * 12;
        let (platform, language, id) = (
            be16(data, record)?,
            be16(data, record + 4)?,
            be16(data, record + 6)?,
        );
        // Windows 向けの名前 (UTF-16) のうち、フルネーム
        if platform != 3 || id != 4 {
            continue;
        }
        let (len, at) = (
            be16(data, record + 8)? as usize,
            be16(data, record + 10)? as usize,
        );
        let units: Vec<u16> = data
            .get(strings + at..strings + at + len)?
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        let text = String::from_utf16_lossy(&units);
        // 英語の名前があればそれを、無ければ最初に見つかったものを使う
        if language == 0x0409 {
            return Some(text);
        }
        found.get_or_insert(text);
    }
    found
}

/// names のどれかと同じ名前の書体の番号。
fn face_index(data: &[u8], names: &[&str]) -> Option<u32> {
    face_names(data)
        .iter()
        .position(|face| {
            face.as_deref()
                .is_some_and(|f| names.iter().any(|n| n.eq_ignore_ascii_case(f)))
        })
        .map(|i| i as u32)
}

/// フォントファイルをメモリに割り付ける。割り付けは終了まで外さない (文字はずっと描くので)。
#[cfg(windows)]
fn open(path: &Path) -> Option<Blob> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt as _;
    use std::ptr::{null, null_mut};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *const c_void,
            disposition: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn GetFileSizeEx(file: *mut c_void, size: *mut i64) -> i32;
        fn CreateFileMappingW(
            file: *mut c_void,
            security: *const c_void,
            protect: u32,
            size_high: u32,
            size_low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            mapping: *mut c_void,
            access: u32,
            offset_high: u32,
            offset_low: u32,
            bytes: usize,
        ) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const PAGE_READONLY: u32 = 2;
    const FILE_MAP_READ: u32 = 4;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let bytes: &'static [u8] = unsafe {
        let file = CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        // 失敗は INVALID_HANDLE_VALUE (-1)
        if file.is_null() || file as isize == -1 {
            return None;
        }
        let mut size = 0i64;
        let mapping = if GetFileSizeEx(file, &mut size) != 0 && size > 0 {
            CreateFileMappingW(file, null(), PAGE_READONLY, 0, 0, null())
        } else {
            null_mut()
        };
        // 割り付けたあとは、ファイルと割り付けの控えを閉じても中身は読める
        CloseHandle(file);
        if mapping.is_null() {
            return None;
        }
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        CloseHandle(mapping);
        if view.is_null() {
            return None;
        }
        std::slice::from_raw_parts(view.cast::<u8>(), size as usize)
    };
    Some(Arc::new(bytes))
}

#[cfg(not(windows))]
fn open(path: &Path) -> Option<Blob> {
    Some(Arc::new(std::fs::read(path).ok()?))
}

#[cfg(windows)]
fn font_dir() -> PathBuf {
    let windows = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    PathBuf::from(windows).join("Fonts")
}

#[cfg(not(windows))]
fn font_dir() -> PathBuf {
    PathBuf::from("/")
}

/// 候補を順に試し、最初に開けたフォントを (記録用の名前, フォント) で返す。
fn pick(candidates: &[Candidate]) -> Option<(String, FontData)> {
    let dir = font_dir();
    candidates.iter().find_map(|(file, names)| {
        let blob = open(&dir.join(file))?;
        let data: &[u8] = (*blob).as_ref();
        let index = match names {
            [] => 0,
            // 同じファイルの別の書体が次の候補にあるので、名前が見つからなければ次へ進む
            names => face_index(data, names)?,
        };
        let label = match face_names(data).get(index as usize) {
            Some(Some(name)) => format!("{name} ({file} #{index})"),
            _ => format!("{file} #{index}"),
        };
        Some((label, FontData::from_blob(blob.clone(), index)))
    })
}

/// 画面のフォントを決める。
pub fn install(ctx: &egui::Context) {
    let regular = pick(candidates::REGULAR);
    let bold = pick(candidates::BOLD);
    let extra = pick(candidates::EXTRA);
    let mono = pick(candidates::MONO);
    let name = |font: &Option<(String, FontData)>| {
        font.as_ref()
            .map_or_else(|| "none".to_string(), |(name, _)| name.clone())
    };
    log::debug!(
        "font: regular={} / bold={} / extra={} / mono={}",
        name(&regular),
        name(&bold),
        name(&extra),
        name(&mono)
    );

    // Windows 以外では egui 内蔵のフォントが入っている。日本語のフォントはその前に置く
    let mut defs = FontDefinitions::default();
    let builtin = |defs: &FontDefinitions, family: FontFamily| {
        defs.families.get(&family).cloned().unwrap_or_default()
    };
    let (text, code) = (
        builtin(&defs, FontFamily::Proportional),
        builtin(&defs, FontFamily::Monospace),
    );
    let mut add = |key: &str, font: &Option<(String, FontData)>| -> Option<String> {
        let (_, data) = font.as_ref()?;
        defs.font_data
            .insert(key.to_string(), Arc::new(data.clone()));
        Some(key.to_string())
    };
    let regular_key = add("ui-regular", &regular);
    let bold_key = add("ui-bold", &bold);
    let extra_key = add("ui-extra", &extra);
    let mono_key = add("ui-mono", &mono);
    let chain = |first: &[&Option<String>], rest: &[String]| -> Vec<String> {
        first
            .iter()
            .filter_map(|k| (*k).clone())
            .chain(rest.iter().cloned())
            .collect()
    };
    defs.families.insert(
        FontFamily::Proportional,
        chain(&[&regular_key, &extra_key], &text),
    );
    // 太字が無ければ、普通の太さで代える
    defs.families.insert(
        FontFamily::Name(BOLD.into()),
        chain(&[&bold_key, &regular_key, &extra_key], &text),
    );
    defs.families.insert(
        FontFamily::Monospace,
        chain(&[&mono_key, &regular_key, &extra_key], &code),
    );
    ctx.set_fonts(defs);
    if regular.is_none() {
        // 決めたフォントがどれも無いときだけ、OS のフォントを全部調べて日本語を出せるものを探す
        // (調べるのに時間とメモリを使うので、普段はやらない)
        ctx.add_font_provider(Arc::new(
            egui_system_font_provider::SystemFontProvider::new().with_locale(Some("ja")),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 名前の表だけを持つ書体を 1 つ作る (位置は at から)。
    fn face(at: usize, names: &[(u16, u16, &str)]) -> Vec<u8> {
        let mut records = Vec::new();
        let mut strings = Vec::new();
        for (language, id, text) in names {
            let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            for v in [
                3,
                1,
                *language,
                *id,
                utf16.len() as u16,
                strings.len() as u16,
            ] {
                records.extend(v.to_be_bytes());
            }
            strings.extend(utf16);
        }
        let name_at = at + 12 + 16;
        let mut out = Vec::new();
        out.extend(0x0001_0000u32.to_be_bytes());
        out.extend(1u16.to_be_bytes());
        out.extend([0; 6]);
        out.extend(b"name");
        out.extend(0u32.to_be_bytes());
        out.extend((name_at as u32).to_be_bytes());
        out.extend(((6 + records.len() + strings.len()) as u32).to_be_bytes());
        out.extend(0u16.to_be_bytes());
        out.extend((names.len() as u16).to_be_bytes());
        out.extend(((6 + records.len()) as u16).to_be_bytes());
        out.extend(records);
        out.extend(strings);
        out
    }

    #[test]
    fn faces_in_a_collection_are_found_by_name() {
        // 書体が 2 つ入ったファイル。2 つ目は日本語の名前が先に書いてある
        let header = 12 + 2 * 4;
        let first = face(
            header,
            &[(0x0409, 1, "Yu Gothic"), (0x0409, 4, "Yu Gothic Medium")],
        );
        let second = face(
            header + first.len(),
            &[(0x0411, 4, "游ゴシック UI"), (0x0409, 4, "Yu Gothic UI")],
        );
        let mut ttc = Vec::new();
        ttc.extend(b"ttcf");
        ttc.extend(0x0002_0000u32.to_be_bytes());
        ttc.extend(2u32.to_be_bytes());
        ttc.extend((header as u32).to_be_bytes());
        ttc.extend(((header + first.len()) as u32).to_be_bytes());
        ttc.extend(&first);
        ttc.extend(&second);
        assert_eq!(
            face_names(&ttc),
            [
                Some("Yu Gothic Medium".to_string()),
                Some("Yu Gothic UI".to_string())
            ]
        );
        assert_eq!(face_index(&ttc, &["Yu Gothic UI", "x"]), Some(1));
        assert_eq!(face_index(&ttc, &["yu gothic medium"]), Some(0));
        assert_eq!(face_index(&ttc, &["Meiryo UI"]), None);

        // 書体が 1 つだけのファイル。英語の名前が無ければ、ある名前を使う
        let single = face(0, &[(0x0411, 4, "メイリオ")]);
        assert_eq!(face_names(&single), [Some("メイリオ".to_string())]);
        // 壊れたファイルでも落ちない
        assert_eq!(face_names(&ttc[..40]), [None, None]);
        assert_eq!(face_names(b"ttcf"), Vec::<Option<String>>::new());
        assert_eq!(face_names(&[]), [None]);
    }
}
