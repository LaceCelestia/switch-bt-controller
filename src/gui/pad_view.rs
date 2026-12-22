//! コントローラーの図。押しているボタンとスティックの位置が見え、
//! ボタンをクリックして割り当てを始めることもできる。

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Painter, Rect, Response, Role, Sense, Stroke, StrokeKind,
    Ui, Vec2, WidgetInfo, vec2,
};

use switch_bt_controller::mapping::{Dir, PadState, Target};
use switch_bt_controller::procon::{Buttons, Kind};

use crate::labels::target_label;
use crate::theme::{self, Palette, bold};

/// 図の座標での高さ
const HEIGHT: f32 = 204.0;

/// その操作が今 Switch へ送られているか。
pub fn target_active(state: &PadState, target: Target) -> bool {
    match target {
        Target::Button(b) => (0..3).all(|i| state.buttons.0[i] & b.0[i] == b.0[i]),
        Target::Stick { right, dir } => {
            let (x, y) = if right { state.right } else { state.left };
            let v = match dir {
                Dir::Up => y,
                Dir::Down => -y,
                Dir::Left => -x,
                Dir::Right => x,
            };
            v > 0.3
        }
    }
}

/// ボタンの中に描く印。
#[derive(Clone, Copy)]
enum Mark {
    Text(&'static str),
    /// 向きを表す三角
    Arrow(Dir),
    Minus,
    Plus,
    /// 輪 (HOME)
    Ring,
    /// 点 (キャプチャー)
    Dot,
}

/// ボタンの形 (図の座標)。
#[derive(Clone, Copy)]
enum Form {
    /// 丸 (中心 x, y, 半径)
    Round(f32, f32, f32),
    /// 角の丸い四角 (左, 上, 右, 下, 角の丸み)
    Bar(f32, f32, f32, f32, f32),
}

struct Part {
    /// ボタンの名前 (`Buttons::lookup` に渡す)
    name: &'static str,
    form: Form,
    mark: Mark,
}

const fn round(name: &'static str, x: f32, y: f32, r: f32, mark: Mark) -> Part {
    Part {
        name,
        form: Form::Round(x, y, r),
        mark,
    }
}

const fn bar(name: &'static str, rect: [f32; 4], r: f32, mark: Mark) -> Part {
    Part {
        name,
        form: Form::Bar(rect[0], rect[1], rect[2], rect[3], r),
        mark,
    }
}

struct Layout {
    /// 図の座標のうち、実際に描く範囲 (左端の x と幅)。画面では、幅に合わせて拡大・縮小する
    left: f32,
    width: f32,
    /// 本体を作る形 (左, 上, 右, 下) と、角の丸み (左上, 右上, 左下, 右下)
    body: &'static [([f32; 4], [f32; 4])],
    parts: &'static [Part],
    /// スティック (右スティックか, 中心 x, y)
    sticks: &'static [(bool, f32, f32)],
    /// 十字ボタンの中心 (4 本の腕の間を埋める)
    dpad: Option<(f32, f32)>,
}

const PRO: Layout = Layout {
    left: 24.0,
    width: 252.0,
    body: &[
        ([30.0, 44.0, 270.0, 160.0], [48.0; 4]),
        ([34.0, 92.0, 104.0, 198.0], [30.0; 4]),
        ([196.0, 92.0, 266.0, 198.0], [30.0; 4]),
    ],
    parts: &[
        bar("zl", [54.0, 6.0, 110.0, 22.0], 7.0, Mark::Text("ZL")),
        bar("l", [44.0, 26.0, 122.0, 42.0], 7.0, Mark::Text("L")),
        bar("zr", [190.0, 6.0, 246.0, 22.0], 7.0, Mark::Text("ZR")),
        bar("r", [178.0, 26.0, 256.0, 42.0], 7.0, Mark::Text("R")),
        round("minus", 128.0, 64.0, 6.5, Mark::Minus),
        round("plus", 172.0, 64.0, 6.5, Mark::Plus),
        bar("capture", [130.5, 81.5, 143.5, 94.5], 3.5, Mark::Dot),
        round("home", 163.0, 88.0, 7.0, Mark::Ring),
        round("x", 212.0, 65.0, 10.0, Mark::Text("X")),
        round("b", 212.0, 103.0, 10.0, Mark::Text("B")),
        round("y", 193.0, 84.0, 10.0, Mark::Text("Y")),
        round("a", 231.0, 84.0, 10.0, Mark::Text("A")),
        bar(
            "up",
            [111.5, 108.0, 124.5, 124.0],
            3.0,
            Mark::Arrow(Dir::Up),
        ),
        bar(
            "down",
            [111.5, 136.0, 124.5, 152.0],
            3.0,
            Mark::Arrow(Dir::Down),
        ),
        bar(
            "left",
            [96.0, 123.5, 112.0, 136.5],
            3.0,
            Mark::Arrow(Dir::Left),
        ),
        bar(
            "right",
            [124.0, 123.5, 140.0, 136.5],
            3.0,
            Mark::Arrow(Dir::Right),
        ),
    ],
    sticks: &[(false, 88.0, 84.0), (true, 182.0, 130.0)],
    dpad: Some((118.0, 130.0)),
};

const JOYCON_L: Layout = Layout {
    // 細長いので、大きめに描く
    left: 55.0,
    width: 190.0,
    // 外側 (左) だけ丸い
    body: &[([111.0, 44.0, 189.0, 200.0], [38.0, 8.0, 38.0, 8.0])],
    parts: &[
        bar("zl", [121.0, 8.0, 173.0, 24.0], 7.0, Mark::Text("ZL")),
        bar("l", [113.0, 27.0, 181.0, 42.0], 7.0, Mark::Text("L")),
        round("minus", 172.0, 60.0, 5.5, Mark::Minus),
        round("up", 150.0, 120.0, 9.0, Mark::Arrow(Dir::Up)),
        round("down", 150.0, 156.0, 9.0, Mark::Arrow(Dir::Down)),
        round("left", 132.0, 138.0, 9.0, Mark::Arrow(Dir::Left)),
        round("right", 168.0, 138.0, 9.0, Mark::Arrow(Dir::Right)),
        bar("capture", [156.0, 174.0, 168.0, 186.0], 3.5, Mark::Dot),
        bar("sl", [193.0, 72.0, 209.0, 102.0], 4.0, Mark::Text("SL")),
        bar("sr", [193.0, 126.0, 209.0, 156.0], 4.0, Mark::Text("SR")),
    ],
    sticks: &[(false, 150.0, 88.0)],
    dpad: None,
};

const JOYCON_R: Layout = Layout {
    left: 55.0,
    width: 190.0,
    body: &[([111.0, 44.0, 189.0, 200.0], [8.0, 38.0, 8.0, 38.0])],
    parts: &[
        bar("zr", [127.0, 8.0, 179.0, 24.0], 7.0, Mark::Text("ZR")),
        bar("r", [119.0, 27.0, 187.0, 42.0], 7.0, Mark::Text("R")),
        round("plus", 128.0, 60.0, 5.5, Mark::Plus),
        round("x", 150.0, 70.0, 9.0, Mark::Text("X")),
        round("b", 150.0, 106.0, 9.0, Mark::Text("B")),
        round("y", 132.0, 88.0, 9.0, Mark::Text("Y")),
        round("a", 168.0, 88.0, 9.0, Mark::Text("A")),
        round("home", 144.0, 180.0, 6.5, Mark::Ring),
        bar("sr", [91.0, 72.0, 107.0, 102.0], 4.0, Mark::Text("SR")),
        bar("sl", [91.0, 126.0, 107.0, 156.0], 4.0, Mark::Text("SL")),
    ],
    sticks: &[(true, 150.0, 138.0)],
    dpad: None,
};

fn layout(kind: Kind) -> &'static Layout {
    match kind {
        Kind::Pro => &PRO,
        Kind::JoyConL => &JOYCON_L,
        Kind::JoyConR => &JOYCON_R,
    }
}

/// ボタンの色 (地, 枠, 中の印)。
struct Look {
    fill: Color32,
    stroke: Stroke,
    ink: Color32,
    /// 押されても割り当て待ちでもない
    plain: bool,
}

pub struct PadView<'a> {
    pub kind: Kind,
    /// Switch へ送っている状態
    pub state: &'a PadState,
    /// 割り当てる入力を待っている操作
    pub capturing: Option<Target>,
    /// マウスを乗せたときに出す説明 (その操作に割り当ててある入力など)
    pub describe: &'a dyn Fn(Target) -> String,
}

impl PadView<'_> {
    /// 幅 width で図を描く。クリックされたボタンがあれば返す。
    pub fn show(&self, ui: &mut Ui, width: f32) -> Option<Target> {
        let p = theme::palette(ui);
        let layout = layout(self.kind);
        let scale = width / layout.width;
        let (rect, _) = ui.allocate_exact_size(vec2(layout.width, HEIGHT) * scale, Sense::hover());
        let at = |x: f32, y: f32| rect.min + vec2(x - layout.left, y) * scale;
        let painter = ui.painter();

        // 本体。先にひと回り大きく枠の色で描き、その上に地の色で描く (重なった形の境目に線を出さない)
        for (grow, color) in [(1.2, p.line), (0.0, p.card)] {
            for &([x0, y0, x1, y1], r) in layout.body {
                let corner = |r: f32| (r * scale + grow).round().clamp(0.0, 255.0) as u8;
                painter.rect_filled(
                    Rect::from_min_max(at(x0, y0), at(x1, y1)).expand(grow),
                    CornerRadius {
                        nw: corner(r[0]),
                        ne: corner(r[1]),
                        sw: corner(r[2]),
                        se: corner(r[3]),
                    },
                    color,
                );
            }
        }
        if let Some((x, y)) = layout.dpad {
            painter.rect_filled(
                Rect::from_center_size(at(x, y), Vec2::splat(13.0 * scale)),
                0.0,
                p.field,
            );
        }

        let mut clicked = None;
        for part in layout.parts {
            let Ok(buttons) = Buttons::lookup(part.name, self.kind) else {
                continue;
            };
            let target = Target::Button(buttons);
            let (shape, radius) = match part.form {
                Form::Round(x, y, r) => (
                    Rect::from_center_size(at(x, y), Vec2::splat(2.0 * r * scale)),
                    r * scale,
                ),
                Form::Bar(x0, y0, x1, y1, r) => {
                    (Rect::from_min_max(at(x0, y0), at(x1, y1)), r * scale)
                }
            };
            let response = self.interact(ui, shape, target);
            if response.clicked() {
                clicked = Some(target);
            }
            let look = self.look(p, target, &response);
            painter.rect(shape, radius, look.fill, look.stroke, StrokeKind::Inside);
            draw_mark(painter, shape, part.mark, look.ink, scale);
        }

        for &(right, x, y) in layout.sticks {
            let center = at(x, y);
            painter.circle(center, 21.0 * scale, p.bg, Stroke::new(1.0, p.line));
            let (sx, sy) = if right {
                self.state.right
            } else {
                self.state.left
            };
            // 画面の座標は下が正なので、上下を逆にする
            let cap = center + vec2(sx, -sy) * 7.0 * scale;
            let name = if right { "rstick" } else { "lstick" };
            let Ok(buttons) = Buttons::lookup(name, self.kind) else {
                continue;
            };
            let target = Target::Button(buttons);
            let hit = Rect::from_center_size(center, Vec2::splat(42.0 * scale));
            let response = self.interact(ui, hit, target);
            if response.clicked() {
                clicked = Some(target);
            }
            let mut look = self.look(p, target, &response);
            if look.plain && (sx != 0.0 || sy != 0.0) {
                // 倒している間は、押し込んでいなくても色を付ける
                look.fill = p.accent_soft;
                look.stroke = Stroke::new(1.5, p.accent);
            }
            painter.circle(cap, 14.0 * scale, look.fill, look.stroke);
        }
        clicked
    }

    fn interact(&self, ui: &Ui, rect: Rect, target: Target) -> Response {
        let id = ui.make_persistent_id(("pad-view", target.name()));
        let response = ui.interact(rect, id, Sense::click());
        response.widget_info(|| {
            WidgetInfo::labeled(Role::Button, true, format!("図の {}", target_label(target)))
        });
        response.on_hover_ui(|ui| {
            ui.label((self.describe)(target));
        })
    }

    fn look(&self, p: &Palette, target: Target, response: &Response) -> Look {
        if self.capturing == Some(target) {
            Look {
                fill: p.accent_soft,
                stroke: Stroke::new(1.5, p.accent),
                ink: p.accent,
                plain: false,
            }
        } else if target_active(self.state, target) {
            Look {
                fill: p.accent_fill,
                stroke: Stroke::NONE,
                ink: p.on_accent,
                plain: false,
            }
        } else if response.hovered() {
            Look {
                fill: p.field_hover,
                stroke: Stroke::new(1.0, p.faint),
                ink: p.text,
                plain: true,
            }
        } else {
            Look {
                fill: p.field,
                stroke: Stroke::new(1.0, p.line),
                ink: p.weak,
                plain: true,
            }
        }
    }
}

fn draw_mark(painter: &Painter, rect: Rect, mark: Mark, ink: Color32, scale: f32) {
    let c = rect.center();
    let line = Stroke::new(1.6 * scale, ink);
    match mark {
        Mark::Text(text) => {
            let size = (rect.width().min(rect.height()) * 0.56).clamp(7.0, 13.0);
            painter.text(c, Align2::CENTER_CENTER, text, bold(size), ink);
        }
        Mark::Arrow(dir) => {
            let s = 3.2 * scale;
            // 上向きの三角を、向きに合わせて回す
            let turn = |x: f32, y: f32| match dir {
                Dir::Up => vec2(x, y),
                Dir::Down => vec2(-x, -y),
                Dir::Left => vec2(y, -x),
                Dir::Right => vec2(-y, x),
            };
            let points = vec![
                c + turn(0.0, -s),
                c + turn(s, s * 0.8),
                c + turn(-s, s * 0.8),
            ];
            painter.add(egui::Shape::convex_polygon(points, ink, Stroke::NONE));
        }
        Mark::Minus => {
            painter.line_segment(
                [c - vec2(3.2 * scale, 0.0), c + vec2(3.2 * scale, 0.0)],
                line,
            );
        }
        Mark::Plus => {
            painter.line_segment(
                [c - vec2(3.2 * scale, 0.0), c + vec2(3.2 * scale, 0.0)],
                line,
            );
            painter.line_segment(
                [c - vec2(0.0, 3.2 * scale), c + vec2(0.0, 3.2 * scale)],
                line,
            );
        }
        Mark::Ring => {
            painter.circle_stroke(c, 2.8 * scale, Stroke::new(1.3 * scale, ink));
        }
        Mark::Dot => {
            painter.circle_filled(c, 2.4 * scale, ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 図には、そのコントローラーのボタンが過不足なく描いてある。
    #[test]
    fn every_button_is_drawn_once() {
        for kind in [Kind::Pro, Kind::JoyConL, Kind::JoyConR] {
            let layout = layout(kind);
            let mut drawn: Vec<&str> = layout.parts.iter().map(|p| p.name).collect();
            drawn.extend(
                layout
                    .sticks
                    .iter()
                    .map(|(right, _, _)| if *right { "rstick" } else { "lstick" }),
            );
            drawn.sort_unstable();
            let mut all = Buttons::names(kind);
            all.sort_unstable();
            assert_eq!(drawn, all, "{kind:?}");
            // どの部品も図の中に収まっている
            for part in layout.parts {
                let [x0, y0, x1, y1] = match part.form {
                    Form::Round(x, y, r) => [x - r, y - r, x + r, y + r],
                    Form::Bar(x0, y0, x1, y1, _) => [x0, y0, x1, y1],
                };
                assert!(
                    x0 >= layout.left
                        && y0 >= 0.0
                        && x1 <= layout.left + layout.width
                        && y1 <= HEIGHT
                        && x0 < x1
                        && y0 < y1,
                    "{kind:?} {}",
                    part.name
                );
            }
        }
    }

    #[test]
    fn stick_directions_light_up_past_a_threshold() {
        let mut state = PadState::default();
        let up = Target::Stick {
            right: false,
            dir: Dir::Up,
        };
        assert!(!target_active(&state, up));
        state.left = (0.0, 0.2);
        assert!(!target_active(&state, up));
        state.left = (0.0, 1.0);
        assert!(target_active(&state, up));
        assert!(!target_active(
            &state,
            Target::Stick {
                right: true,
                dir: Dir::Up
            }
        ));
        let a = Buttons::lookup("a", Kind::Pro).unwrap();
        assert!(!target_active(&state, Target::Button(a)));
        state.buttons.insert(a);
        assert!(target_active(&state, Target::Button(a)));
    }
}
