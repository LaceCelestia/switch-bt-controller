//! 画面に出す名前 (Switch 側の操作と、キーボード・ゲームパッドの入力)。

use switch_bt_controller::mapping::{Dir, Source, Target};

fn arrow(dir: Dir) -> &'static str {
    match dir {
        Dir::Up => "↑",
        Dir::Down => "↓",
        Dir::Left => "←",
        Dir::Right => "→",
    }
}

fn stick(right: bool) -> &'static str {
    if right {
        "R スティック"
    } else {
        "L スティック"
    }
}

/// Switch 側の操作の名前。
pub fn target_label(target: Target) -> String {
    match target {
        Target::Stick { right, dir } => format!("{} {}", stick(right), arrow(dir)),
        Target::Button(_) => {
            let name = target.name();
            match name.as_str() {
                "up" => "十字ボタン ↑".to_string(),
                "down" => "十字ボタン ↓".to_string(),
                "left" => "十字ボタン ←".to_string(),
                "right" => "十字ボタン →".to_string(),
                "plus" => "＋".to_string(),
                "minus" => "－".to_string(),
                "lstick" => "L スティック押し込み".to_string(),
                "rstick" => "R スティック押し込み".to_string(),
                "home" => "HOME".to_string(),
                "capture" => "キャプチャー".to_string(),
                _ => name.to_ascii_uppercase(),
            }
        }
    }
}

/// キーボードのキーやゲームパッドの入力の名前。
pub fn source_label(source: Source) -> String {
    let name = source.to_string();
    match source {
        Source::Key(_) => match name.as_str() {
            "up" => "↑ キー".to_string(),
            "down" => "↓ キー".to_string(),
            "left" => "← キー".to_string(),
            "right" => "→ キー".to_string(),
            "space" => "Space".to_string(),
            "enter" => "Enter".to_string(),
            "backspace" => "Backspace".to_string(),
            "tab" => "Tab".to_string(),
            "shift" => "Shift".to_string(),
            "ctrl" => "Ctrl".to_string(),
            "alt" => "Alt".to_string(),
            "home" => "Home".to_string(),
            "end" => "End".to_string(),
            "pageup" => "PageUp".to_string(),
            "pagedown" => "PageDown".to_string(),
            "insert" => "Insert".to_string(),
            "delete" => "Delete".to_string(),
            "capslock" => "CapsLock".to_string(),
            "henkan" => "変換".to_string(),
            "muhenkan" => "無変換".to_string(),
            n if n.starts_with("num") => format!("テンキー {}", &n[3..]),
            n if n.starts_with("vk") => format!("キー ({n})"),
            n => n.to_ascii_uppercase(),
        },
        Source::PadButton(_) => match name.trim_start_matches("pad:") {
            "back" => "Back".to_string(),
            "start" => "Start".to_string(),
            "guide" => "Guide".to_string(),
            // ゲームパッド側は、マスに収まるよう LS / RS と略す
            "ls" => "LS 押し込み".to_string(),
            "rs" => "RS 押し込み".to_string(),
            "dpad-up" => "十字キー ↑".to_string(),
            "dpad-down" => "十字キー ↓".to_string(),
            "dpad-left" => "十字キー ←".to_string(),
            "dpad-right" => "十字キー →".to_string(),
            n => n.to_ascii_uppercase(),
        },
        Source::PadTrigger { right } => if right { "RT" } else { "LT" }.to_string(),
        Source::PadStick { right, dir } => {
            format!("{} {}", if right { "RS" } else { "LS" }, arrow(dir))
        }
        Source::JoyButton(n) => format!("ボタン {n}"),
        Source::JoyAxis { positive, .. } => {
            let axis = name
                .trim_start_matches("joy:")
                .trim_end_matches(['+', '-'])
                .to_ascii_uppercase();
            format!("{axis} 軸 {}", if positive { "＋" } else { "－" })
        }
        Source::JoyPov(dir) => format!("ハット {}", arrow(dir)),
    }
}

#[cfg(test)]
mod tests {
    use switch_bt_controller::mapping::all_targets;
    use switch_bt_controller::procon::Kind;

    use super::*;

    #[test]
    fn names() {
        let t = |n: &str| target_label(Target::parse(n, Kind::Pro).unwrap());
        assert_eq!(t("a"), "A");
        assert_eq!(t("zl"), "ZL");
        assert_eq!(t("up"), "十字ボタン ↑");
        assert_eq!(t("plus"), "＋");
        assert_eq!(t("lstick"), "L スティック押し込み");
        assert_eq!(t("rstick-left"), "R スティック ←");
        assert_eq!(
            target_label(Target::parse("sl", Kind::JoyConL).unwrap()),
            "SL"
        );
        let s = |n: &str| source_label(Source::parse(n).unwrap());
        assert_eq!(s("w"), "W");
        assert_eq!(s("5"), "5");
        assert_eq!(s("up"), "↑ キー");
        assert_eq!(s("space"), "Space");
        assert_eq!(s("f5"), "F5");
        assert_eq!(s("num3"), "テンキー 3");
        assert_eq!(s("vkba"), "キー (vkba)");
        assert_eq!(s("muhenkan"), "無変換");
        assert_eq!(s("pad:a"), "A");
        assert_eq!(s("pad:lb"), "LB");
        assert_eq!(s("pad:rt"), "RT");
        assert_eq!(s("pad:dpad-left"), "十字キー ←");
        assert_eq!(s("pad:rstick-down"), "RS ↓");
        assert_eq!(s("pad:ls"), "LS 押し込み");
        assert_eq!(s("joy:button12"), "ボタン 12");
        assert_eq!(s("joy:x+"), "X 軸 ＋");
        assert_eq!(s("joy:v-"), "V 軸 －");
        assert_eq!(s("joy:pov-right"), "ハット →");
        // 同じコントローラーの中で、操作の名前は重ならない
        for kind in [Kind::Pro, Kind::JoyConL, Kind::JoyConR] {
            let mut names: Vec<String> = all_targets(kind).into_iter().map(target_label).collect();
            let n = names.len();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), n);
        }
    }
}
