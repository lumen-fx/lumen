//! Getting a video's frame onto the screen.
//!
//! The extract hands the render world a leaf per `<video>`: where the
//! element sits, how the frame fits it, and the element's frame feed. The
//! painter draws the feed, which is a texture on a GPU renderer and a pixel
//! image otherwise. A frame arriving on the GPU changes the texture, not the
//! leaf, so the window's other content is not painted again for it.

use crate::plugin::VideoElement;
use lumen_module::lumen_core::components::{ImageFit, ImageRendering, Transform, Visuals};
use lumen_module::lumen_core::native::{
    ExtractedNative, NativeExtract, NativePaintCtx, NativePainter, upsert_native_leaves,
};
use lumen_module::lumen_core::prelude::*;
use lumen_module::lumen_paint::kurbo::{Affine, Rect, RoundedRect, RoundedRectRadii};
use lumen_module::lumen_paint::peniko::{BlendMode, Fill, ImageQuality, ImageSampler};
use lumen_module::lumen_paint::{FrameFeed, FrameUploads, PaintTarget, Shape, fit_box};
use std::sync::Arc;

/// Names this module's leaves and its painter.
pub const EXTENSION_ID: &str = "lumen.video";

/// One video, as the render world sees it.
pub struct VideoLeaf {
    /// The frames.
    pub feed: FrameFeed,
    /// How the frame fits the element.
    pub fit: ImageFit,
    /// Sample the nearest texel.
    pub nearest: bool,
    /// The poster shows instead of frames.
    pub poster: bool,
    /// The alpha the frame paints with: the element's `opacity` and its
    /// ancestors'.
    pub opacity: f32,
    /// The element's corner radii, `[top-left, top-right, bottom-right,
    /// bottom-left]`, which round the frame as they round the box.
    pub radii: [f32; 4],
}

/// Where a frame of `frame` pixels lands in a box of `size` at `origin`:
/// its origin and drawn size, in logical pixels.
pub fn frame_rect(
    frame: (u32, u32),
    origin: glam::Vec2,
    size: glam::Vec2,
    fit: ImageFit,
) -> [f32; 4] {
    let ((dx, dy), (w, h)) = fit_box(
        (f64::from(frame.0), f64::from(frame.1)),
        (f64::from(size.x), f64::from(size.y)),
        fit,
    );
    [
        origin.x + dx as f32,
        origin.y + dy as f32,
        w as f32,
        h as f32,
    ]
}

/// Publish one leaf per video element.
pub fn extract_videos(main: &mut World, render: &mut World) {
    let uploads = render.get_resource::<FrameUploads>().cloned();
    let mut place = NativeExtract::new(main);
    let mut query = main.query::<(
        Entity,
        &Transform,
        &VideoElement,
        Option<&ImageFit>,
        Option<&ImageRendering>,
        Option<&Visuals>,
    )>();
    let mut leaves = Vec::new();
    for (entity, transform, element, fit, rendering, visuals) in query.iter(main) {
        let feed = &element.media.feed;
        feed.attach(uploads.as_ref());
        // A video out of sight plays on, but its frames are not copied,
        // uploaded or painted until it shows again.
        let placed = place.place(entity, transform);
        feed.set_shown(placed.is_some());
        let Some(placed) = placed else {
            continue;
        };
        let fit = fit.copied().unwrap_or(ImageFit::Contain);
        let nearest = rendering.is_some_and(|r| r.is_nearest());
        let poster = element.poster_shows();
        let radii = visuals.map_or([0.0; 4], |v| v.corner_radii.unwrap_or([v.radius; 4]));
        let opacity = placed.opacity.clamp(0.0, 1.0);
        let revision =
            revision(feed.revision(), fit, nearest, poster) ^ looks(opacity, radii).rotate_left(40);
        leaves.push((
            entity,
            ExtractedNative {
                extension_id: EXTENSION_ID.into(),
                payload: Arc::new(VideoLeaf {
                    feed: feed.clone(),
                    fit,
                    nearest,
                    poster,
                    opacity,
                    radii,
                }),
                bounds: placed.bounds,
                order: placed.order,
                revision,
                // A frame that covers the box spills past it otherwise.
                clip_to_bounds: true,
            },
        ));
    }
    upsert_native_leaves(render, EXTENSION_ID, leaves);
}

/// The stamp that says the leaf paints the same: equal stamps at equal
/// geometry are equal pixels in the window's frame.
fn revision(feed: u64, fit: ImageFit, nearest: bool, poster: bool) -> u64 {
    let fit = match fit {
        ImageFit::Fill => 0u64,
        ImageFit::Contain => 1,
        ImageFit::Cover => 2,
        ImageFit::None => 3,
        ImageFit::ScaleDown => 4,
    };
    feed.rotate_left(5) ^ (fit << 1) ^ (u64::from(nearest) << 4) ^ u64::from(poster)
}

/// A stamp for what the frame is drawn through: its alpha and its corners.
fn looks(opacity: f32, radii: [f32; 4]) -> u64 {
    radii.iter().fold(u64::from(opacity.to_bits()), |acc, r| {
        acc.rotate_left(13) ^ u64::from(r.to_bits())
    })
}

/// The box's outline, rounded by its corner radii.
fn outline(origin: glam::Vec2, size: glam::Vec2, radii: [f32; 4]) -> Shape<'static> {
    let rect = Rect::new(
        f64::from(origin.x),
        f64::from(origin.y),
        f64::from(origin.x + size.x),
        f64::from(origin.y + size.y),
    );
    if radii.iter().all(|r| *r <= 0.0) {
        return Shape::Rect(rect);
    }
    let [tl, tr, br, bl] = radii.map(f64::from);
    Shape::RoundedRect(RoundedRect::from_rect(
        rect,
        RoundedRectRadii::new(tl, tr, br, bl),
    ))
}

/// Draws a video's frame.
pub struct VideoPainter;

impl NativePainter for VideoPainter {
    fn paint(&self, ctx: &mut NativePaintCtx<'_>) {
        let Some(leaf) = ctx.payload_as::<VideoLeaf>() else {
            return;
        };
        if leaf.poster {
            return;
        }
        let Some(frame) = leaf.feed.frame() else {
            // Before the first frame the element shows its own background.
            return;
        };
        let bounds = ctx.bounds;
        let device = Affine::new(ctx.device_transform().coeffs);
        let [x, y, w, h] = frame_rect(frame.size, bounds.origin, bounds.size, leaf.fit);
        let feed = leaf.feed.clone();
        let quality = if leaf.nearest {
            ImageQuality::Low
        } else {
            ImageQuality::Medium
        };
        let Some(target) = ctx.target_as::<PaintTarget>() else {
            return;
        };
        // A faded or rounded element shows its frame through a layer, as the
        // built-in image paint does: the layer carries the alpha and clips
        // to the box's rounded outline.
        let layered = leaf.opacity < 1.0 || leaf.radii.iter().any(|r| *r > 0.0);
        if layered {
            target.push_layer(
                Fill::NonZero,
                BlendMode::default(),
                leaf.opacity,
                device,
                &outline(bounds.origin, bounds.size, leaf.radii),
            );
        }
        let transform = device
            * Affine::translate((f64::from(x), f64::from(y)))
            * Affine::scale_non_uniform(
                f64::from(w) / f64::from(frame.size.0.max(1)),
                f64::from(h) / f64::from(frame.size.1.max(1)),
            );
        // A texture the target cannot show moves the feed to pixels, and the
        // frame shows from the next paint.
        let _ = feed.paint(
            &mut **target,
            ImageSampler::default().with_quality(quality),
            transform,
        );
        if layered {
            target.pop_layer();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame fits the box the way `object-fit` says.
    #[test]
    fn frames_fit_the_box() {
        let origin = glam::Vec2::new(10.0, 20.0);
        let size = glam::Vec2::new(200.0, 100.0);
        assert_eq!(
            frame_rect((400, 400), origin, size, ImageFit::Contain),
            [60.0, 20.0, 100.0, 100.0]
        );
        assert_eq!(
            frame_rect((400, 400), origin, size, ImageFit::Fill),
            [10.0, 20.0, 200.0, 100.0]
        );
    }

    /// The stamp moves with what the leaf paints.
    #[test]
    fn the_stamp_moves_with_what_the_leaf_paints() {
        let r = revision(7, ImageFit::Contain, false, false);
        assert_eq!(r, revision(7, ImageFit::Contain, false, false));
        assert_ne!(r, revision(8, ImageFit::Contain, false, false));
        assert_ne!(r, revision(7, ImageFit::Cover, false, false));
        assert_ne!(r, revision(7, ImageFit::Contain, true, false));
        assert_ne!(r, revision(7, ImageFit::Contain, false, true));
    }
}
