use gpui::{FillOptions, FillRule, Hsla, PathBuilder, PathStyle, Pixels, Point, Window, point, px};

use crate::annotate::sketch::freehand_outline;

/// Paints a line along `points` that looks like Annotate's ink, `size` points wide.
pub fn paint(
    points: &[[f32; 2]],
    origin: Point<Pixels>,
    size: f32,
    color: Hsla,
    window: &mut Window,
) {
    let outline: Vec<_> = freehand_outline(points, size)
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
