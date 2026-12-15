//! Small vector marks are painted at the current display scale. No downloaded
//! fonts, icon packs or profile pictures are needed to open the preview.

use super::Palette;
use crate::model::Chat;
use eframe::egui::{
    Align2, Color32, FontId, IconData, Painter, Pos2, Shape, Stroke, Vec2,
    epaint::CubicBezierShape, vec2,
};

const W: [Vec2; 5] = [
    vec2(-9.0, -7.0),
    vec2(-4.7, 7.0),
    vec2(0.0, -4.5),
    vec2(4.7, 7.0),
    vec2(9.0, -7.0),
];

pub(super) fn wordmark(painter: &Painter, left: Pos2, p: Palette) {
    let o = left + vec2(9.0, 2.0);
    let stroke = Stroke::new(3.15_f32, p.ink);
    painter.add(Shape::line(W.into_iter().map(|v| o + v).collect(), stroke));
    // Epaint expands circle strokes outwards; align each bowl to its stem.
    let bowl = 6.0 - stroke.width / 2.0;
    for x in [20.0, 52.0] {
        painter.circle_stroke(o + vec2(x, 0.0), bowl, stroke);
        painter.line_segment([o + vec2(x + 6.1, -7.5), o + vec2(x + 6.1, 7.5)], stroke);
    }
    let s = o + vec2(36.0, 0.0);
    for sign in [-1.0, 1.0] {
        painter.add(CubicBezierShape::from_points_stroke(
            [
                s + vec2(4.0, -5.1) * sign,
                s + vec2(-4.1, -9.2) * sign,
                s + vec2(-8.2, -1.6) * sign,
                s,
            ],
            false,
            Color32::TRANSPARENT,
            stroke,
        ));
    }
    painter.line_segment([o + vec2(63.5, -13.0), o + vec2(63.5, 0.0)], stroke);
    painter.circle_stroke(o + vec2(69.5, 0.0), bowl, stroke);
    painter.line_segment([o + vec2(81.0, -7.5), o + vec2(81.0, 7.5)], stroke);
    painter.line_segment(
        [o + vec2(80.3, -11.0), o + vec2(82.8, -13.2)],
        Stroke::new(3.8_f32, p.accent),
    );
}

/// Reuse the first letter of the wordmark for the window and task switcher.
pub fn icon() -> IconData {
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64 {
        for x in 0..64 {
            let v = (vec2(x as f32, y as f32) - Vec2::splat(31.5)) / 2.0;
            let glyph = W.windows(2).any(|pair| {
                let line = pair[1] - pair[0];
                let rel = v - pair[0];
                let t = (rel.dot(line) / line.length_sq()).clamp(0.0, 1.0);
                (rel - t * line).length() < 1.85
            });
            let pixel = if glyph {
                [255, 255, 255, 255]
            } else if v.length() < 15.6 {
                [25, 105, 61, 255]
            } else {
                [0, 0, 0, 0]
            };
            rgba.extend_from_slice(&pixel);
        }
    }
    IconData {
        rgba,
        width: 64,
        height: 64,
    }
}

pub fn avatar(painter: &Painter, center: Pos2, radius: f32, chat: &Chat, dark: bool) {
    if chat.group {
        group_mark(painter, center, radius, chat.id);
        return;
    }
    let rgb = Color32::from_rgb;
    let pairs = [
        (rgb(234, 225, 247), rgb(92, 66, 131)),
        (rgb(253, 224, 201), rgb(137, 62, 30)),
        (rgb(212, 236, 223), rgb(39, 98, 70)),
        (rgb(214, 232, 250), rgb(42, 77, 121)),
        (rgb(247, 217, 224), rgb(141, 56, 73)),
        (rgb(245, 231, 178), rgb(111, 80, 18)),
    ];
    let (light, deep) = pairs[chat.id as usize % pairs.len()];
    let (fill, text) = if dark { (deep, light) } else { (light, deep) };
    painter.circle_filled(center, radius, fill);
    painter.text(
        center,
        Align2::CENTER_CENTER,
        &chat.initials,
        FontId::proportional(radius * 0.73),
        text,
    );
}

// Distinguish group conversations with a two-person silhouette, not a second
// set of initials. Keep the shape recognizable even at header size.
fn group_mark(painter: &Painter, center: Pos2, radius: f32, id: u64) {
    let rgb = Color32::from_rgb;
    let hues = [
        (rgb(92, 80, 146), rgb(198, 187, 252)),
        (rgb(25, 111, 86), rgb(170, 230, 193)),
        (rgb(158, 76, 34), rgb(251, 189, 132)),
    ];
    let (bg, accent) = hues[(id as usize / 2) % hues.len()];
    painter.circle_filled(center, radius, bg);
    for (x, y, color) in [(0.24, -0.05, accent), (-0.21, 0.03, Color32::WHITE)] {
        let c = center + vec2(x, y) * radius;
        painter.circle_filled(c - vec2(0.0, 0.21 * radius), 0.225 * radius, color);
        painter.add(CubicBezierShape::from_points_stroke(
            [
                c + vec2(-0.38, 0.38) * radius,
                c + vec2(-0.38, -0.04) * radius,
                c + vec2(0.38, -0.04) * radius,
                c + vec2(0.38, 0.38) * radius,
            ],
            true,
            color,
            Stroke::NONE,
        ));
    }
}
