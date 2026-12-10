//! Getting a `<qr-code>` onto the screen, through the engine's native-paint
//! seam.
//!
//! The extract hands the render world one leaf per element: the symbol, the
//! colour its CSS `color` resolved to, and the inset from the element's box
//! to its content box. The painter fills the dark modules as one path, so
//! adjacent modules share edges with no seam between them. The element's
//! own background, which the engine paints under the leaf, is the light
//! modules and the quiet zone.
//!
//! Sharp at any size: when nothing rotates or skews the element, each module
//! is a whole number of device pixels and the symbol starts on a pixel
//! boundary, centred in the content box. A module smaller than a pixel, or a
//! transformed element, draws at its exact size instead.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use lumen_module::lumen_core::components::{Color, Edges, Style, TextStyle, Transform};
use lumen_module::lumen_core::native::{
    ExtractedNative, NativeExtract, NativePaintCtx, NativePainter, upsert_native_leaves,
};
use lumen_module::lumen_core::prelude::*;
use lumen_module::lumen_paint::kurbo::{Affine, BezPath, Rect as KurboRect};
use lumen_module::lumen_paint::peniko::{self, Fill};
use lumen_module::lumen_paint::{PaintTarget, Shape};

use crate::QrSymbol;

/// Names this module's leaves and its painter.
pub const EXTENSION_ID: &str = "lumen.qrcode";

/// The colour of the dark modules when the element has no `color` at all,
/// which only happens with no stylesheet: the module's own user-agent sheet
/// gives every `<qr-code>` one.
const FALLBACK_COLOR: Color = Color::rgb(0.0, 0.0, 0.0);

/// One `<qr-code>`, as the render world sees it.
pub struct QrLeaf {
    /// The symbol.
    pub symbol: Arc<crate::Symbol>,
    /// The quiet zone around it, in modules.
    pub quiet_zone: usize,
    /// The dark modules' colour, opacity folded in.
    pub color: Color,
    /// From the element's box to its content box: padding plus border, as
    /// left, top, right, bottom.
    pub inset: [f32; 4],
}

/// Publish one leaf per `<qr-code>` that has a symbol.
pub fn extract_qr_codes(main: &mut World, render: &mut World) {
    let mut place = NativeExtract::new(main);
    // One name shared by every leaf, rather than one copy each per frame.
    let extension_id: Arc<str> = Arc::from(EXTENSION_ID);
    let mut query = main.query::<(
        Entity,
        &Transform,
        &QrSymbol,
        Option<&TextStyle>,
        Option<&Style>,
    )>();
    let leaves: Vec<(Entity, ExtractedNative)> = query
        .iter(main)
        .filter_map(|(entity, transform, qr, text, style)| {
            let symbol = qr.symbol.clone()?;
            let placed = place.place(entity, transform)?;
            let base = text.map_or(FALLBACK_COLOR, |t| t.color);
            let color = Color::rgba(base.r, base.g, base.b, base.a * placed.opacity);
            let inset = style.map_or([0.0; 4], |s| content_inset(&s.padding, &s.border));
            let revision = leaf_revision(qr.revision, color, inset);
            Some((
                entity,
                ExtractedNative {
                    extension_id: Arc::clone(&extension_id),
                    payload: Arc::new(QrLeaf {
                        symbol,
                        quiet_zone: qr.quiet_zone,
                        color,
                        inset,
                    }),
                    bounds: placed.bounds,
                    order: placed.order,
                    revision,
                    clip_to_bounds: true,
                },
            ))
        })
        .collect();
    upsert_native_leaves(render, EXTENSION_ID, leaves);
}

/// Padding plus border on each side, as left, top, right, bottom.
fn content_inset(padding: &Edges, border: &Edges) -> [f32; 4] {
    [
        padding.left + border.left,
        padding.top + border.top,
        padding.right + border.right,
        padding.bottom + border.bottom,
    ]
}

/// The stamp the seam compares leaves by: equal revision at equal bounds has
/// to mean equal pixels, so everything else the pixels depend on goes in.
fn leaf_revision(symbol: u64, color: Color, inset: [f32; 4]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    symbol.hash(&mut hasher);
    for v in [color.r, color.g, color.b, color.a]
        .into_iter()
        .chain(inset)
    {
        v.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

/// Where the symbol's modules go, in the space the painter draws in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    /// The top-left corner of the first module, past the quiet zone.
    pub origin: (f64, f64),
    /// One module's side.
    pub module: f64,
}

/// Fit a symbol of `modules` modules per side, quiet zone included, into the
/// box `(x, y, w, h)`, centred. With `snap`, the module is a whole number of
/// units and the origin lands on a whole unit, so in device pixels every
/// edge is crisp; a module that would be under one unit is left exact.
#[must_use]
pub fn fit(rect: (f64, f64, f64, f64), modules: usize, quiet: usize, snap: bool) -> Option<Layout> {
    let (x, y, w, h) = rect;
    let total = (modules + quiet * 2) as f64;
    let side = w.min(h);
    if side <= 0.0 || modules == 0 {
        return None;
    }
    let mut module = side / total;
    if snap && module >= 1.0 {
        module = module.floor();
    }
    let drawn = module * total;
    let mut left = x + (w - drawn) / 2.0;
    let mut top = y + (h - drawn) / 2.0;
    if snap {
        left = left.round();
        top = top.round();
    }
    Some(Layout {
        origin: (left + module * quiet as f64, top + module * quiet as f64),
        module,
    })
}

/// The dark modules as one path, at `layout`.
///
/// Built every frame the element is drawn, so it is sized once up front:
/// five elements per run, and no growing on the way.
#[must_use]
pub fn modules_path(symbol: &crate::Symbol, layout: Layout) -> BezPath {
    let mut path = BezPath::from_vec(Vec::with_capacity(symbol.runs().count() * 5));
    let m = layout.module;
    for (row, col, len) in symbol.runs() {
        let x0 = layout.origin.0 + col as f64 * m;
        let y0 = layout.origin.1 + row as f64 * m;
        let x1 = x0 + len as f64 * m;
        let y1 = y0 + m;
        path.move_to((x0, y0));
        path.line_to((x1, y0));
        path.line_to((x1, y1));
        path.line_to((x0, y1));
        path.close_path();
    }
    path
}

/// Fills a `<qr-code>`'s dark modules.
pub struct QrPainter;

impl NativePainter for QrPainter {
    fn paint(&self, ctx: &mut NativePaintCtx<'_>) {
        let Some(leaf) = ctx.payload_as::<QrLeaf>() else {
            return;
        };
        let symbol = &*leaf.symbol;
        let bounds = ctx.bounds;
        let device = Affine::new(ctx.device_transform().coeffs);
        let [l, t, r, b] = leaf.inset.map(f64::from);
        let content = (
            f64::from(bounds.origin.x) + l,
            f64::from(bounds.origin.y) + t,
            (f64::from(bounds.size.x) - l - r).max(0.0),
            (f64::from(bounds.size.y) - t - b).max(0.0),
        );
        let quiet = leaf.quiet_zone;
        // An axis-aligned element is laid out in device pixels, where
        // snapping means something; anything else draws in its own space.
        let c = device.as_coeffs();
        let (layout, transform) = if c[1] == 0.0 && c[2] == 0.0 && c[0] > 0.0 && c[3] > 0.0 {
            let device_rect = device.transform_rect_bbox(KurboRect::new(
                content.0,
                content.1,
                content.0 + content.2,
                content.1 + content.3,
            ));
            (
                fit(
                    (
                        device_rect.x0,
                        device_rect.y0,
                        device_rect.width(),
                        device_rect.height(),
                    ),
                    symbol.size,
                    quiet,
                    true,
                ),
                Affine::IDENTITY,
            )
        } else {
            (fit(content, symbol.size, quiet, false), device)
        };
        let Some(layout) = layout else {
            return;
        };
        let path = modules_path(symbol, layout);
        let color = peniko::Color::new([leaf.color.r, leaf.color.g, leaf.color.b, leaf.color.a]);
        let Some(target) = ctx.target_as::<PaintTarget>() else {
            report_backend_mismatch(ctx.backend_id);
            return;
        };
        target.fill(
            Fill::NonZero,
            transform,
            color.into(),
            None,
            &Shape::Path(&path),
        );
    }
}

/// Report a target this painter cannot draw into, once for the run.
fn report_backend_mismatch(backend_id: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if !REPORTED.swap(true, Ordering::Relaxed) {
        lumen_module::lumen_core::warn_line!(
            "lumen-qrcode: the '{backend_id}' renderer handed this module a draw target it \
             does not recognize, so no QR code is drawn. The module and the engine were built \
             against different versions of lumen-paint."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapped_symbol_uses_whole_pixels_and_is_centred() {
        // 21 modules and a quiet zone of 4 on each side is 29; 100 / 29 is
        // 3.4, so a module is 3 pixels and the 87-pixel symbol sits 6.5
        // pixels in, rounded to 7 (rounding half away from zero).
        let layout = fit((0.0, 0.0, 100.0, 100.0), 21, 4, true).unwrap();
        assert_eq!(layout.module, 3.0);
        assert_eq!(layout.origin, (7.0 + 12.0, 7.0 + 12.0));
    }

    #[test]
    fn a_wide_box_centres_the_square_on_the_short_side() {
        let layout = fit((10.0, 20.0, 300.0, 29.0), 21, 4, false).unwrap();
        assert_eq!(layout.module, 1.0);
        assert_eq!(layout.origin, (10.0 + 135.5 + 4.0, 20.0 + 4.0));
    }

    #[test]
    fn a_module_under_a_pixel_is_not_rounded_away() {
        let layout = fit((0.0, 0.0, 14.5, 14.5), 21, 4, true).unwrap();
        assert!((layout.module - 0.5).abs() < 1e-9);
    }

    #[test]
    fn an_empty_box_draws_nothing() {
        assert!(fit((0.0, 0.0, 0.0, 50.0), 21, 4, true).is_none());
    }

    #[test]
    fn the_path_holds_one_rectangle_per_run() {
        let symbol = crate::encode("path", crate::Level::Medium).unwrap();
        let layout = fit((0.0, 0.0, 29.0, 29.0), symbol.size, 4, true).unwrap();
        let path = modules_path(&symbol, layout);
        let closes = path
            .elements()
            .iter()
            .filter(|e| matches!(e, lumen_module::lumen_paint::kurbo::PathEl::ClosePath))
            .count();
        assert_eq!(closes, symbol.runs().count());
    }

    #[test]
    fn the_revision_moves_with_the_colour_and_the_inset() {
        let base = leaf_revision(1, FALLBACK_COLOR, [0.0; 4]);
        assert_eq!(base, leaf_revision(1, FALLBACK_COLOR, [0.0; 4]));
        assert_ne!(base, leaf_revision(2, FALLBACK_COLOR, [0.0; 4]));
        assert_ne!(base, leaf_revision(1, Color::rgb(1.0, 0.0, 0.0), [0.0; 4]));
        assert_ne!(base, leaf_revision(1, FALLBACK_COLOR, [1.0, 0.0, 0.0, 0.0]));
    }
}
