use gpui::{FillOptions, FillRule, Hsla, PathBuilder, PathStyle, Pixels, Point, Window, point, px};

use crate::annotate::sketch::{LIVE_INK_SIZE, freehand_outline, pen_outline};

pub fn paint(
    points: &[[f32; 2]],
    origin: Point<Pixels>,
    size: f32,
    color: Hsla,
    window: &mut Window,
) {
    fill(&freehand_outline(points, size), origin, color, window);
}

/// Ink as thick as the user's own while they draw.
pub fn paint_live(
    points: &[([f32; 2], f32)],
    origin: Point<Pixels>,
    color: Hsla,
    window: &mut Window,
) {
    fill(&pen_outline(points, LIVE_INK_SIZE), origin, color, window);
}

fn fill(outline: &[[f32; 2]], origin: Point<Pixels>, color: Hsla, window: &mut Window) {
    let outline: Vec<_> = outline
        .iter()
        .map(|[x, y]| origin + point(px(*x), px(*y)))
        .collect();
    if outline.len() < 3 {
        return;
    }
    // The outline overlaps itself where a circle closes, and the default rule cuts that out.
    let solid = FillOptions::default().with_fill_rule(FillRule::NonZero);
    let mut path = PathBuilder::fill().with_style(PathStyle::Fill(solid));
    path.add_polygon(&outline, true);
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}
