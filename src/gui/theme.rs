//! 配色と、部品の見た目。

use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontFamily, FontId, Galley, Margin, Painter, Rect,
    Response, Role, Sense, Stroke, StrokeKind, TextStyle, Theme, Ui, Vec2, WidgetInfo, pos2, vec2,
};

/// 太字のフォントの名前 (`fonts` が登録する)
pub const BOLD: &str = "bold";

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD.into()))
}

/// 画面に使う色。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// ウィンドウの地
    pub bg: Color32,
    /// 左の操作欄の地
    pub side: Color32,
    /// カード (枠で囲んだまとまり) の地
    pub card: Color32,
    /// 枠線
    pub line: Color32,
    /// ボタンやマスの地 (普段、マウスを乗せたとき、押したとき)
    pub field: Color32,
    pub field_hover: Color32,
    pub field_active: Color32,
    /// 操作欄と同じ色の地 (コントローラーの図の枠の中) に置くマスの地。
    /// `field` のままだと、ライトでは地とほとんど同じ色になって見えない
    pub side_field: Color32,
    /// 文字 (普通、控えめ、ごく控えめ)
    pub text: Color32,
    pub weak: Color32,
    pub faint: Color32,
    /// 強調色 (文字や線に使う)
    pub accent: Color32,
    /// 強調色で塗る地 (ボタンなど。普段、マウスを乗せたとき) と、その上に載せる文字の色。
    /// 白い文字が読みやすいよう、暗い配色では文字用の強調色より濃くしてある
    pub accent_fill: Color32,
    pub accent_fill_hover: Color32,
    pub on_accent: Color32,
    /// 強調色を薄くした地 (押している入力のマスなど)
    pub accent_soft: Color32,
    /// 状態を表す色 (良い、注意、悪い)
    pub good: Color32,
    pub warn: Color32,
    pub bad: Color32,
}

const fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub const DARK: Palette = Palette {
    bg: rgb(0x0F1116),
    side: rgb(0x151821),
    card: rgb(0x1C202B),
    line: rgb(0x2B3140),
    field: rgb(0x272D3B),
    field_hover: rgb(0x323A4C),
    field_active: rgb(0x3D4760),
    side_field: rgb(0x272D3B),
    text: rgb(0xE8EBF1),
    weak: rgb(0xA7B0C2),
    faint: rgb(0x8590A4),
    accent: rgb(0x6C98FF),
    accent_fill: rgb(0x3F6FE6),
    accent_fill_hover: rgb(0x5580EE),
    on_accent: rgb(0xFFFFFF),
    accent_soft: rgb(0x263A6B),
    good: rgb(0x3FB950),
    warn: rgb(0xE3B341),
    bad: rgb(0xF2665F),
};

pub const LIGHT: Palette = Palette {
    bg: rgb(0xF3F5F9),
    side: rgb(0xE8ECF3),
    card: rgb(0xFFFFFF),
    line: rgb(0xD8DEE9),
    field: rgb(0xECEFF5),
    field_hover: rgb(0xE0E5EF),
    field_active: rgb(0xD0D8E7),
    side_field: rgb(0xFFFFFF),
    text: rgb(0x1B2130),
    weak: rgb(0x4B5567),
    faint: rgb(0x667083),
    accent: rgb(0x2A63E0),
    accent_fill: rgb(0x2A63E0),
    accent_fill_hover: rgb(0x3D74EA),
    on_accent: rgb(0xFFFFFF),
    accent_soft: rgb(0xD8E4FF),
    good: rgb(0x1E9A45),
    warn: rgb(0x935600),
    bad: rgb(0xC22B27),
};

/// 今のテーマ (ダークかライトか) の色。
pub fn palette(ui: &Ui) -> &'static Palette {
    if ui.visuals().dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

/// 文字の大きさ、間隔、標準の部品の色を決める (ダークとライトの両方)。
pub fn apply(ctx: &egui::Context) {
    for (theme, p) in [(Theme::Dark, &DARK), (Theme::Light, &LIGHT)] {
        ctx.style_mut_of(theme, |style| {
            style.text_styles = [
                (TextStyle::Small, regular(11.5)),
                (TextStyle::Body, regular(13.5)),
                (TextStyle::Button, regular(13.5)),
                (TextStyle::Heading, bold(18.0)),
                (
                    TextStyle::Monospace,
                    FontId::new(12.5, FontFamily::Monospace),
                ),
            ]
            .into();
            let spacing = &mut style.spacing;
            spacing.item_spacing = vec2(8.0, 6.0);
            spacing.button_padding = vec2(10.0, 5.0);
            spacing.interact_size = vec2(40.0, 28.0);
            spacing.menu_margin = Margin::same(6);
            spacing.slider_rail_height = 4.0;
            spacing.scroll.bar_width = 8.0;
            // スクロールバーが出ている間は、その分だけ中身を狭めて重ならないようにする
            spacing.scroll.floating_allocated_width = 6.0;

            let radius = CornerRadius::same(7);
            let v = &mut style.visuals;
            v.panel_fill = p.bg;
            v.window_fill = p.card;
            v.window_stroke = Stroke::new(1.0, p.line);
            v.window_corner_radius = CornerRadius::same(10);
            v.menu_corner_radius = CornerRadius::same(9);
            v.extreme_bg_color = p.field;
            v.faint_bg_color = p.field;
            v.hyperlink_color = p.accent;
            v.warn_fg_color = p.warn;
            v.error_fg_color = p.bad;
            v.weak_text_color = Some(p.weak);
            v.selection.bg_fill = p.accent_fill;
            v.selection.stroke = Stroke::new(1.0, p.on_accent);
            v.slider_trailing_fill = true;
            let w = &mut v.widgets;
            w.noninteractive.bg_fill = p.card;
            w.noninteractive.weak_bg_fill = p.card;
            w.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
            w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
            w.noninteractive.corner_radius = radius;
            for (visuals, fill, line) in [
                (&mut w.inactive, p.field, Color32::TRANSPARENT),
                (&mut w.hovered, p.field_hover, p.faint),
                (&mut w.active, p.field_active, p.accent),
                (&mut w.open, p.field_hover, p.faint),
            ] {
                visuals.bg_fill = fill;
                visuals.weak_bg_fill = fill;
                visuals.bg_stroke = Stroke::new(1.0, line);
                visuals.fg_stroke = Stroke::new(1.0, p.text);
                visuals.corner_radius = radius;
                visuals.expansion = 0.0;
            }
        });
    }
}

/// 枠で囲んだまとまり。
pub fn card(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
}

/// まとまりの小見出し。
pub fn caption(ui: &mut Ui, text: &str) -> Response {
    let color = palette(ui).weak;
    ui.label(egui::RichText::new(text).font(bold(11.5)).color(color))
}

/// 折り返して表示する文を組む。
///
/// 行の端で機械的に折り返すと、最後の行に 1〜2 文字だけが落ちることがある
/// (「…閉じてくださ / い。」)。そうなるときは、行の数を増やさない範囲で少し手前から折り返し、
/// 最後の行にもまとまった長さを残す。
pub fn wrapped(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let layout = |width: f32| {
        ui.painter()
            .layout(text.to_string(), font.clone(), color, width)
    };
    let plain = layout(width);
    if !ends_with_a_stray(&plain, width) {
        return plain;
    }
    let step = (width * 0.03).max(3.0);
    for i in 1..=12 {
        let narrow = layout(width - step * i as f32);
        if narrow.rows.len() != plain.rows.len() {
            break;
        }
        if !ends_with_a_stray(&narrow, width) {
            return narrow;
        }
    }
    plain
}

/// 折り返した段落の最後の行が、ごく短いか (幅の 2 割に満たない)。
fn ends_with_a_stray(galley: &Galley, width: f32) -> bool {
    let rows = &galley.rows;
    (1..rows.len()).any(|i| {
        let continued = !rows[i - 1].ends_with_newline;
        let last_of_paragraph = rows[i].ends_with_newline || i + 1 == rows.len();
        continued && last_of_paragraph && rows[i].row.size.x < width * 0.2
    })
}

/// 折り返して表示する文 (`wrapped` で組む)。
pub fn text_block(ui: &mut Ui, text: &str, font: FontId, color: Color32) -> Response {
    let galley = wrapped(ui, text, font, color, ui.available_width());
    ui.label(galley)
}

/// 左の操作欄の地に直接置く、控えめなボタン。
pub fn side_button(ui: &mut Ui, text: &str, color: Color32, size: Vec2) -> Response {
    let p = palette(ui);
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.weak_bg_fill = p.side_field;
        widgets.hovered.weak_bg_fill = p.field_active;
        let button = egui::Button::new(egui::RichText::new(text).color(color)).corner_radius(9.0);
        ui.add_sized(size, button)
    })
    .inner
}

/// いちばん目立たせるボタン (接続)。
pub fn primary_button(ui: &mut Ui, text: &str, size: Vec2) -> Response {
    let p = palette(ui);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, text));
    if ui.is_rect_visible(rect) {
        let fill = if response.is_pointer_button_down_on() {
            p.accent_fill.gamma_multiply(0.85)
        } else if response.hovered() {
            p.accent_fill_hover
        } else {
            p.accent_fill
        };
        ui.painter().rect_filled(rect, 9.0, fill);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            bold(15.0),
            p.on_accent,
        );
    }
    response
}

/// 横に並べた選択肢から 1 つを選ぶ。選び直されたら true。
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut T,
    options: &[(T, &str)],
) -> bool {
    let p = palette(ui);
    let enabled = ui.is_enabled();
    let (outer, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    ui.painter().rect_filled(outer, 8.0, p.field);
    let width = (outer.width() - 4.0) / options.len().max(1) as f32;
    let mut changed = false;
    for (i, (option, text)) in options.iter().enumerate() {
        let rect = Rect::from_min_size(
            outer.min + vec2(2.0 + width * i as f32, 2.0),
            vec2(width, outer.height() - 4.0),
        );
        let response = ui.interact(
            rect,
            ui.make_persistent_id((id_salt, i)),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let selected = *value == *option;
        response.widget_info(|| WidgetInfo::selected(Role::RadioButton, enabled, selected, *text));
        if selected {
            ui.painter().rect_filled(rect, 6.0, p.card);
            ui.painter()
                .rect_stroke(rect, 6.0, Stroke::new(1.0, p.line), StrokeKind::Inside);
        } else if response.hovered() {
            ui.painter().rect_filled(rect, 6.0, p.field_hover);
        }
        let (font, color) = if selected {
            (bold(12.5), p.text)
        } else {
            (regular(12.5), p.weak)
        };
        ui.painter()
            .text(rect.center(), Align2::CENTER_CENTER, *text, font, color);
        if response.clicked() && !selected {
            *value = *option;
            changed = true;
        }
    }
    changed
}

/// 説明の文字と、オン・オフのスイッチを 1 行にした部品。切り替えられたら `changed()` が true になる。
pub fn switch_row(ui: &mut Ui, on: &mut bool, text: &str) -> Response {
    const SWITCH: Vec2 = vec2(34.0, 20.0);
    let p = palette(ui);
    let width = ui.available_width();
    let galley = ui.painter().layout(
        text.to_string(),
        regular(13.5),
        p.text,
        width - SWITCH.x - 10.0,
    );
    let height = galley.size().y.max(SWITCH.y);
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let enabled = ui.is_enabled();
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let state = *on;
    // 文中の改行は見た目のための区切りなので、読み上げ用の名前には入れない
    response
        .widget_info(|| WidgetInfo::selected(Role::Switch, enabled, state, text.replace('\n', "")));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.galley(
            pos2(rect.left(), rect.center().y - galley.size().y / 2.0),
            galley,
            p.text,
        );
        let t = ui.ctx().animate_bool_responsive(response.id, *on);
        let track = Rect::from_min_size(
            pos2(rect.right() - SWITCH.x, rect.center().y - SWITCH.y / 2.0),
            SWITCH,
        );
        let off = if response.hovered() {
            p.field_active
        } else {
            p.field_hover
        };
        painter.rect_filled(track, SWITCH.y / 2.0, off.lerp_to_gamma(p.accent_fill, t));
        let knob = pos2(
            egui::lerp((track.left() + 10.0)..=(track.right() - 10.0), t),
            track.center().y,
        );
        painter.circle_filled(knob, 7.0, Color32::WHITE);
    }
    response
}

/// 小さな丸い札の幅。
pub fn chip_width(ui: &Ui, text: &str) -> f32 {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), regular(11.5), Color32::PLACEHOLDER);
    galley.size().x + 32.0
}

/// 小さな丸い札 (つながっているゲームパッドの名前など)。
pub fn chip(ui: &mut Ui, text: &str, dot: Color32) -> Response {
    let p = palette(ui);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), regular(11.5), p.weak);
    let lead = 14.0;
    let size = vec2(galley.size().x + lead + 18.0, 22.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, 11.0, p.field);
        painter.circle_filled(pos2(rect.left() + 12.0, rect.center().y), 3.5, dot);
        painter.galley(
            pos2(
                rect.left() + 9.0 + lead,
                rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            p.weak,
        );
    }
    response
}

/// 状態を表す丸。pulse (0..=1) を渡すと、周りの輪の濃さが変わる。
pub fn status_dot(painter: &Painter, center: egui::Pos2, color: Color32, pulse: f32) {
    painter.circle_filled(center, 9.0, color.gamma_multiply(0.12 + 0.2 * pulse));
    painter.circle_filled(center, 5.0, color);
}

/// 開閉を表す三角 (開いていれば下向き)。
pub fn chevron(painter: &Painter, center: egui::Pos2, open: bool, color: Color32) {
    let points = if open {
        vec![
            center + vec2(-4.5, -2.5),
            center + vec2(4.5, -2.5),
            center + vec2(0.0, 3.5),
        ]
    } else {
        vec![
            center + vec2(-2.5, -4.5),
            center + vec2(3.5, 0.0),
            center + vec2(-2.5, 4.5),
        ]
    };
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

/// アプリの印 (角の丸い四角に、白いコントローラー)。ウィンドウのアイコンと同じ絵柄。
pub fn logo(painter: &Painter, rect: Rect, p: &Palette) {
    let s = rect.width() / 64.0;
    let at = |x: f32, y: f32| rect.min + vec2(x, y) * s;
    painter.rect_filled(rect, 14.0 * s, p.accent_fill);
    let body = Rect::from_center_size(at(32.0, 33.0), vec2(42.0, 23.0) * s);
    painter.rect_filled(body, 11.5 * s, Color32::WHITE);
    painter.circle_filled(at(21.0, 33.0), 4.5 * s, p.accent_fill);
    painter.circle_filled(at(41.0, 30.0), 2.8 * s, p.accent_fill);
    painter.circle_filled(at(46.5, 35.5), 2.8 * s, p.accent_fill);
}

/// ウィンドウとタスクバーに出すアイコン (`logo` と同じ絵柄を点で描く)。
pub fn app_icon() -> egui::IconData {
    const N: usize = 64;
    // 図形の縁からの距離 (内側が負)
    fn rounded_box(x: f32, y: f32, half_w: f32, half_h: f32, r: f32) -> f32 {
        let (qx, qy) = (x.abs() - half_w + r, y.abs() - half_h + r);
        qx.max(qy).min(0.0) + qx.max(0.0).hypot(qy.max(0.0)) - r
    }
    fn circle(x: f32, y: f32, r: f32) -> f32 {
        x.hypot(y) - r
    }
    // 距離を、その点が図形に覆われている割合にする (縁をなめらかにする)
    fn cover(distance: f32) -> f32 {
        (0.5 - distance).clamp(0.0, 1.0)
    }
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let mut rgba = Vec::with_capacity(N * N * 4);
    for y in 0..N {
        for x in 0..N {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let shape = cover(rounded_box(px - 32.0, py - 32.0, 31.0, 31.0, 14.0));
            let holes = cover(circle(px - 21.0, py - 33.0, 4.5))
                .max(cover(circle(px - 41.0, py - 30.0, 2.8)))
                .max(cover(circle(px - 46.5, py - 35.5, 2.8)));
            let white = cover(rounded_box(px - 32.0, py - 33.0, 21.0, 11.5, 11.5)) * (1.0 - holes);
            // 上から下へ、少しだけ濃くする
            let t = py / N as f32;
            let base = [
                mix(0x6A as f32, 0x44 as f32, t),
                mix(0x99 as f32, 0x76 as f32, t),
                mix(0xFF as f32, 0xF0 as f32, t),
            ];
            for c in base {
                rgba.push(mix(c, 255.0, white).round() as u8);
            }
            rgba.push((shape * 255.0).round() as u8);
        }
    }
    egui::IconData {
        rgba,
        width: N as u32,
        height: N as u32,
    }
}
