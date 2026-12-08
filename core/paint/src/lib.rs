//! What a frame looks like, independent of what draws it.
//!
//! The retained [`lumen_core::node_ir::Node`] tree becomes pixels in two
//! steps. This crate does the first: [`walk_node`] visits the tree and the
//! leaf emitters turn each node into calls on a [`Painter`]. A render backend
//! does the second: it implements [`Painter`] over its own draw target and
//! rasterizes what it was handed. Every backend paints through the same walk,
//! so they agree on the frame by construction rather than by keeping two
//! copies of it in step.
//!
//! The trait is immediate-mode and object-safe. Types are peniko's and
//! kurbo's, the vocabulary vello and vello_cpu both speak, so a sink is a
//! thin adapter.
//!
//! A sink that can record and replay encoded work offers fragments
//! ([`Painter::begin_fragment`]); the walker then encodes each repeated
//! appearance once and replays it at every position through the
//! [`FragmentCache`]. A sink that cannot answers `false` and the walker paints
//! every leaf directly.
//!
//! A sink that can rasterize offscreen offers layers
//! ([`Painter::begin_offscreen`]); the walker then paints a faded group into
//! one, keeps it in a [`LayerCache`], and composites the kept pixels on later
//! frames for as long as the group paints the same, so an unchanged group
//! costs one composite and a fade costs no repaint.
//!
//! The frame logic around the walk is shared too: [`wants_frame`] decides
//! whether a window's frame is worth painting, [`paint_frame`] walks the
//! window's retained tree into a sink, and [`answer_capture`] hands a
//! pending screenshot the result, so every renderer gates, paints, and
//! captures the same way on every kind of target.
//!
//! A drawing wanted as pixels rather than as part of the frame goes through
//! the [`Rasterizer`] the render backend publishes.
//!
//! Pixels that never reach the CPU (a frame another process renders on the
//! GPU) are drawn by [`TextureId`] through [`Painter::draw_texture`]; the
//! render backend resolves the id to a texture it holds.

#![warn(missing_docs)]

pub mod cache;
pub mod emit;
pub mod feed;
pub mod frame;
pub mod glyphs;
pub mod layers;
pub mod pixels;
pub mod rasterize;
pub mod recording;
pub mod svg;
pub mod texture;
pub mod transformed;
pub mod walker;

pub use cache::{CacheStats, FragmentCache, FragmentKey};
pub use emit::{
    draw_glyph_run, draw_image, draw_text, emit_border, emit_outline, emit_outline_cached,
    emit_rect, emit_rect_cached, emit_shadow, emit_shadow_cached, emit_svg, fit_box, folded,
    peniko_color, text_bounds,
};
pub use feed::{FeedFrame, FrameFeed, FrameUploader, FrameUploads, Fresh, RgbaFrame};
pub use frame::{answer_capture, capture_requested, clear_color, paint_frame, wants_frame};
pub use glyphs::{GLYPH_TOLERANCE, GlyphOutlines};
pub use layers::{LayerCache, LayerStats};
pub use peniko;
pub use peniko::kurbo;
pub use pixels::PixelImage;
pub use rasterize::{Rasterize, Rasterizer};
pub use recording::Recording;
pub use texture::{BackendImage, TextureId, TextureRefusal};
pub use walker::{ClipStack, WalkContext, diff_retained_scenes, scene_has_damage, walk_node};

use lumen_text::GlyphPosition;
use peniko::kurbo::{Affine, BezPath, Rect, RoundedRect, Stroke};
use peniko::{BlendMode, BrushRef, Color, Fill, FontData, ImageBrush, ImageSampler};
use std::any::Any;
use std::sync::Arc;

/// The geometry a [`Painter`] fills, strokes, or clips to.
///
/// Rects and rounded rects stay distinct from general paths so a sink can
/// take the fast path its rasterizer has for them.
#[derive(Clone, Copy, Debug)]
pub enum Shape<'a> {
    /// An axis-aligned rectangle.
    Rect(Rect),
    /// A rectangle with per-corner radii.
    RoundedRect(RoundedRect),
    /// Any path.
    Path(&'a BezPath),
}

impl From<Rect> for Shape<'_> {
    fn from(rect: Rect) -> Self {
        Shape::Rect(rect)
    }
}

impl From<RoundedRect> for Shape<'_> {
    fn from(rect: RoundedRect) -> Self {
        Shape::RoundedRect(rect)
    }
}

impl<'a> From<&'a BezPath> for Shape<'a> {
    fn from(path: &'a BezPath) -> Self {
        Shape::Path(path)
    }
}

/// How the pixels a mask paints become the coverage of what it masks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskKind {
    /// Coverage is the luminance of the mask's colour times its alpha: white
    /// shows, black and transparent hide. The SVG and CSS default.
    Luminance,
    /// Coverage is the mask's alpha alone, whatever its colour.
    Alpha,
}

/// One run of glyphs from one font face, positioned on a shared baseline.
#[derive(Clone, Copy, Debug)]
pub struct GlyphRun<'a> {
    /// The face the glyph ids index into.
    pub font: &'a FontData,
    /// Size in target pixels.
    pub font_size: f32,
    /// Variation coordinates of the instance the run was shaped at, as
    /// F2Dot14 bits. Empty for a static face.
    pub normalized_coords: &'a [i16],
    /// Maps run coordinates (glyph `x`, `y` from the baseline origin) to the
    /// target.
    pub transform: Affine,
    /// How the glyphs are filled.
    pub brush: BrushRef<'a>,
    /// The glyphs, positioned relative to the run origin.
    pub glyphs: &'a [GlyphPosition],
}

/// Encoded work a sink recorded between [`Painter::begin_fragment`] and
/// [`Painter::end_fragment`], replayable at any transform.
///
/// Opaque to everything but the sink that made it: a fragment from one sink
/// replays on that sink only.
#[derive(Clone)]
pub struct Fragment(Arc<dyn Any + Send + Sync>);

impl Fragment {
    /// Wrap a sink's recorded work.
    pub fn new<T: Any + Send + Sync>(recorded: Arc<T>) -> Self {
        Self(recorded)
    }

    /// The recorded work as `T`, or `None` when another kind of sink made it.
    pub fn downcast<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.0.downcast_ref::<T>()
    }
}

impl std::fmt::Debug for Fragment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Fragment")
    }
}

/// Pixels a sink rasterized between [`Painter::begin_offscreen`] and
/// [`Painter::end_offscreen`], kept so a later frame can composite them again
/// with [`Painter::draw_offscreen`] instead of painting what made them.
///
/// Opaque to everything but the sink that made it, like a [`Fragment`].
/// Dropping the last clone releases the sink's pixels.
#[derive(Clone)]
pub struct OffscreenLayer(Arc<dyn Any + Send + Sync>);

impl OffscreenLayer {
    /// Wrap a sink's rasterized layer.
    pub fn new<T: Any + Send + Sync>(pixels: Arc<T>) -> Self {
        Self(pixels)
    }

    /// The layer as `T`, or `None` when another kind of sink made it.
    pub fn downcast<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.0.downcast_ref::<T>()
    }
}

impl std::fmt::Debug for OffscreenLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OffscreenLayer")
    }
}

/// A draw target the walker and the leaf emitters paint into.
///
/// Every call is immediate: it paints over what is already there, in call
/// order. Layers nest; each [`Self::push_layer`] is closed by one
/// [`Self::pop_layer`].
pub trait Painter: Send + 'static {
    /// Fill `shape` under `transform` with `brush`, under the `style` fill
    /// rule. `brush_transform` maps the brush separately from the shape.
    fn fill(
        &mut self,
        style: Fill,
        transform: Affine,
        brush: BrushRef<'_>,
        brush_transform: Option<Affine>,
        shape: &Shape<'_>,
    );

    /// Stroke the outline of `shape` under `transform` with `brush`.
    fn stroke(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: BrushRef<'_>,
        brush_transform: Option<Affine>,
        shape: &Shape<'_>,
    );

    /// Open a layer clipped to `clip` (under `transform`, with the
    /// `clip_style` fill rule) that composites at `alpha` with `blend` when
    /// it closes.
    fn push_layer(
        &mut self,
        clip_style: Fill,
        blend: BlendMode,
        alpha: f32,
        transform: Affine,
        clip: &Shape<'_>,
    );

    /// Close the innermost open layer.
    fn pop_layer(&mut self);

    /// Paint what `content` draws, scaled by the coverage of what `mask`
    /// draws, read as `kind`. Both are clipped to `region` under
    /// `transform`.
    ///
    /// Each callback paints into the sink it is handed, in the same
    /// coordinates as every other call, and closes the layers it opens. A
    /// sink may call them in either order, and may hand them a different
    /// sink than itself: one that keeps the mask apart from the frame.
    fn draw_masked(
        &mut self,
        kind: MaskKind,
        transform: Affine,
        region: &Shape<'_>,
        mask: &mut dyn FnMut(&mut dyn Painter),
        content: &mut dyn FnMut(&mut dyn Painter),
    );

    /// How many layers are open. Lets a caller close exactly the layers a
    /// callee opened and no others.
    fn layer_depth(&self) -> usize;

    /// Fill `rect` (rounded by `radius`) in `color` with a Gaussian blur of
    /// standard deviation `std_dev`: the box-shadow primitive.
    fn draw_blurred_rounded_rect(
        &mut self,
        transform: Affine,
        rect: Rect,
        color: Color,
        radius: f64,
        std_dev: f64,
    );

    /// Draw `image` with its top-left corner at the origin of `transform`,
    /// one image pixel per unit.
    fn draw_image(&mut self, image: &ImageBrush, transform: Affine);

    /// Draw `image` with its top-left corner at the origin of `transform`,
    /// one image pixel per unit, sampled as `sampler` says.
    ///
    /// A sink that keeps a resident copy per [`PixelImage::id`] brings that
    /// copy up to date by re-uploading only the tiles written since it last
    /// drew the image. The default keeps none: it flattens the image into a
    /// fresh [`peniko::ImageData`] on every call and draws that through
    /// [`Self::draw_image`], which is correct and costs a full copy and a
    /// full upload per call.
    fn draw_pixels(&mut self, image: &PixelImage, sampler: ImageSampler, transform: Affine) {
        if image.width() == 0 || image.height() == 0 {
            return;
        }
        self.draw_image(
            &ImageBrush {
                image: image.to_image_data(),
                sampler,
            },
            transform,
        );
    }

    /// Show the backend texture `image` names with its top-left corner at the
    /// origin of `transform`, one texture pixel per unit, sampled as `sampler`
    /// says.
    ///
    /// A sink that holds backend textures shows the texture beneath the
    /// frame, through a hole the draw leaves in what the frame painted so far
    /// inside the current clips; whatever paints after it paints over it. The
    /// texture is opaque there whatever its alpha says. A draw that would need
    /// the texture faded, blended, masked, rotated or painted apart from the
    /// frame is refused with the reason, and nothing is drawn.
    ///
    /// The default holds no textures: it draws `image.fallback` through
    /// [`Self::draw_pixels`] at the texture's size and reports
    /// [`TextureRefusal::Unavailable`].
    fn draw_texture(
        &mut self,
        image: &BackendImage<'_>,
        sampler: ImageSampler,
        transform: Affine,
    ) -> Result<(), TextureRefusal> {
        if let Some(fallback) = image.fallback
            && fallback.width() > 0
            && fallback.height() > 0
        {
            let scale = Affine::scale_non_uniform(
                f64::from(image.width) / f64::from(fallback.width()),
                f64::from(image.height) / f64::from(fallback.height()),
            );
            self.draw_pixels(fallback, sampler, transform * scale);
        }
        Err(TextureRefusal::Unavailable)
    }

    /// Fill one run of glyphs.
    ///
    /// A sink fills outline runs through [`GlyphOutlines`], so every backend
    /// draws the same glyph edges, and draws the colour-glyph runs it
    /// declines its own way.
    fn draw_glyphs(&mut self, run: &GlyphRun<'_>);

    /// Start recording into a fragment instead of the frame. Returns `false`
    /// when this sink has no fragments, in which case nothing changed and the
    /// caller paints directly.
    fn begin_fragment(&mut self) -> bool {
        false
    }

    /// Stop the recording [`Self::begin_fragment`] started and hand it back.
    /// `None` when no recording was open.
    fn end_fragment(&mut self) -> Option<Fragment> {
        None
    }

    /// Replay `fragment` under `transform`. Returns `false` when the fragment
    /// came from another kind of sink and nothing was painted.
    fn append_fragment(&mut self, fragment: &Fragment, transform: Affine) -> bool {
        let _ = (fragment, transform);
        false
    }

    /// Start painting into an offscreen layer covering `bounds`, a rect in
    /// target pixels with whole-pixel edges, instead of the frame. Every call
    /// until the matching [`Self::end_offscreen`] paints into the layer, in
    /// the same coordinates as the frame; what falls outside `bounds` is
    /// lost. Layers nest. Returns `false` when this sink has no offscreen
    /// layers, in which case nothing changed and the caller paints directly.
    fn begin_offscreen(&mut self, bounds: Rect) -> bool {
        let _ = bounds;
        false
    }

    /// Finish the innermost layer [`Self::begin_offscreen`] opened and hand
    /// back its pixels, transparent wherever nothing painted. Paints nothing
    /// itself. `None` when no layer was open.
    fn end_offscreen(&mut self) -> Option<OffscreenLayer> {
        None
    }

    /// Composite `layer` over what is painted so far, at the bounds it was
    /// painted at, with its alpha scaled by `alpha`. Returns `false` when the
    /// layer came from another kind of sink and nothing was painted.
    fn draw_offscreen(&mut self, layer: &OffscreenLayer, alpha: f32) -> bool {
        let _ = (layer, alpha);
        false
    }

    /// Names the backend behind this sink; it is what
    /// [`lumen_core::native::NativePaintCtx::backend_id`] reports, and it
    /// tells a caller of [`Self::native`] what to downcast to.
    fn backend_id(&self) -> &'static str;

    /// This sink as its concrete type, for a caller that needs something the
    /// trait does not offer. Downcast it to the type the backend documents
    /// beside its [`Self::backend_id`].
    fn native(&mut self) -> &mut dyn Any;
}

/// The draw target every backend hands a [`lumen_core::native::NativePainter`].
///
/// A native painter downcasts the context's target to this type with
/// `ctx.target_as::<PaintTarget>()` and paints through [`Painter`], which
/// draws the same on every backend.
pub type PaintTarget = Box<dyn Painter>;

#[cfg(test)]
mod tests {
    use super::*;

    /// Each geometry converts into the shape variant a sink fast-paths.
    #[test]
    fn geometry_converts_into_its_own_shape() {
        let rect = Rect::new(0.0, 0.0, 2.0, 2.0);
        let rounded = RoundedRect::from_rect(rect, 1.0);
        let path = BezPath::from_vec(Vec::new());
        assert!(matches!(Shape::from(rect), Shape::Rect(r) if r == rect));
        assert!(matches!(Shape::from(rounded), Shape::RoundedRect(r) if r == rounded));
        assert!(matches!(Shape::from(&path), Shape::Path(p) if p.elements().is_empty()));
    }

    /// A fragment hands its work back only to the sink type that made it.
    #[test]
    fn a_fragment_downcasts_only_to_the_type_it_wraps() {
        let fragment = Fragment::new(Arc::new(7u32));
        assert_eq!(fragment.downcast::<u32>(), Some(&7));
        assert!(fragment.downcast::<String>().is_none());
        assert_eq!(format!("{fragment:?}"), "Fragment");
    }

    /// A sink that does not override the fragment calls has no fragments:
    /// it refuses to record, has nothing to end, and paints no replay.
    #[test]
    fn a_sink_without_fragments_refuses_every_fragment_call() {
        let mut sink = Recording::default();
        assert!(!sink.begin_fragment());
        assert!(sink.end_fragment().is_none());
        let foreign = Fragment::new(Arc::new(()));
        assert!(!sink.append_fragment(&foreign, Affine::IDENTITY));
        assert!(sink.is_empty());
    }

    /// A sink that does not override the offscreen calls has no offscreen layers: it refuses to
    /// open one, has none to end, and composites no layer, painting nothing.
    #[test]
    fn a_sink_without_offscreen_layers_refuses_every_layer_call() {
        let mut sink = Recording::default();
        assert!(!sink.begin_offscreen(Rect::new(0.0, 0.0, 4.0, 4.0)));
        assert!(sink.end_offscreen().is_none());
        let foreign = OffscreenLayer::new(Arc::new(3u8));
        assert!(!sink.draw_offscreen(&foreign, 0.5));
        assert!(sink.is_empty());
    }

    /// A layer hands its pixels back only to the sink type that made it.
    #[test]
    fn an_offscreen_layer_downcasts_only_to_the_type_it_wraps() {
        let layer = OffscreenLayer::new(Arc::new(7u32));
        assert_eq!(layer.downcast::<u32>(), Some(&7));
        assert!(layer.downcast::<String>().is_none());
        assert_eq!(format!("{layer:?}"), "OffscreenLayer");
    }
}
