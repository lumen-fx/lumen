//! Frames a producer pushes from a thread of its own, shown in place.
//!
//! A video decoder, a camera, a screen capture: each produces a stream of
//! RGBA frames in CPU memory, on its own thread and at its own rate. A
//! [`FrameFeed`] is where such a stream lands. The producer calls
//! [`FrameFeed::push`] with each frame; the feed puts it where the app's
//! renderer can show it at the least cost:
//!
//! - **On a GPU renderer** the frame is uploaded into a texture once, and
//!   painted with [`crate::Painter::draw_texture`]. A new frame only presents
//!   the texture again: the window's other content is not extracted or
//!   painted for it.
//! - **On a CPU renderer**, or where a texture cannot show (an element
//!   faded with `opacity`, masked, rotated), the frame goes to a
//!   [`PixelImage`] instead, painted with [`crate::Painter::draw_pixels`].
//!
//! The renderer brings the GPU half: it puts a [`FrameUploads`] resource in
//! the render world, and an extract fn hands it to each feed with
//! [`FrameFeed::attach`]. A feed never attached keeps its frames as pixels,
//! which every renderer draws.
//!
//! The producer's side wakes the app with the waker it was given
//! ([`FrameFeed::set_waker`]); the element's side asks [`FrameFeed::take_fresh`]
//! once a tick what the new frame needs: a present, or a new extract.
//!
//! A feed whose element is not on screen (hidden, or scrolled out of view)
//! costs the app nothing: the extract fn says so with
//! [`FrameFeed::set_shown`], and frames pushed meanwhile are neither copied
//! nor uploaded, and wake nobody. Shown again, the feed asks the producer for
//! the frame on screen ([`FrameFeed::set_resend`]).

use crate::texture::{BackendImage, TextureId, TextureRefusal};
use crate::{Painter, PixelImage};
use bevy_ecs::prelude::Resource;
use peniko::ImageSampler;
use peniko::kurbo::Affine;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// How many frames a feed takes past the one the app has yet to look at
/// before it drops them: a tick that runs late still finds the newest frame
/// uploaded, and an app that stopped ticking stops costing uploads.
const UNTAKEN_FRAMES: u32 = 2;

/// One frame as a producer hands it over: straight RGBA8, `stride` bytes
/// per row.
#[derive(Clone, Copy, Debug)]
pub struct RgbaFrame<'a> {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes per row: at least `width * 4`.
    pub stride: usize,
    /// The pixels: at least `stride * (height - 1) + width * 4` bytes.
    pub data: &'a [u8],
}

impl RgbaFrame<'_> {
    /// Whether the sizes and the data agree.
    pub fn is_valid(&self) -> bool {
        let row = self.width as usize * 4;
        self.width > 0
            && self.height > 0
            && self.stride >= row
            && self.data.len() >= self.stride * (self.height as usize - 1) + row
    }

    /// The pixels with no padding between rows.
    pub fn packed(&self) -> std::borrow::Cow<'_, [u8]> {
        let row = self.width as usize * 4;
        let rows = self.height as usize;
        if self.stride == row {
            return std::borrow::Cow::Borrowed(&self.data[..row * rows]);
        }
        let mut out = Vec::with_capacity(row * rows);
        for y in 0..rows {
            out.extend_from_slice(&self.data[y * self.stride..y * self.stride + row]);
        }
        std::borrow::Cow::Owned(out)
    }
}

/// A renderer's way of turning frames into textures it shows by id.
///
/// Called on the producer's thread, so an implementation is thread-safe and
/// does no more than one upload per call.
pub trait FrameUploader: Send + Sync + 'static {
    /// Upload `frame` into the texture shown as `id`, and present it under
    /// `stamp`. `false` when the frame could not go to the GPU; the feed
    /// keeps it as pixels instead.
    fn upload(&self, id: TextureId, frame: &RgbaFrame<'_>, stamp: u64) -> bool;
    /// Stop showing `id` and release its texture.
    fn forget(&self, id: TextureId);
}

/// The renderer's [`FrameUploader`], as a render-world resource. A GPU
/// renderer inserts it when it attaches; under a renderer without one,
/// feeds keep their frames as pixels.
#[derive(Resource, Clone)]
pub struct FrameUploads(pub Arc<dyn FrameUploader>);

/// What a frame that arrived since the last look needs from the element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fresh {
    /// Only the texture changed: present the window's frame again.
    Present,
    /// What the element paints changed (pixels, or a new size): extract the
    /// scene again.
    Extract,
}

/// The frame a feed shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedFrame {
    /// Its size in pixels.
    pub size: (u32, u32),
    /// Moves with every frame.
    pub stamp: u64,
    /// Whether it is on the GPU, rather than in the pixel image.
    pub on_gpu: bool,
}

#[derive(Default)]
struct State {
    uploader: Option<Arc<dyn FrameUploader>>,
    frame: Option<FeedFrame>,
    pixels: Option<PixelImage>,
    /// The element is not on screen: frames are dropped as they come.
    hidden: bool,
    /// A frame was dropped (hidden, or the app not looking): the one on
    /// screen is stale.
    missed: bool,
    /// Frames pushed since the app last called `take_fresh`.
    untaken: u32,
    /// Set once a texture could not show: frames go to pixels from then on.
    pixels_only: bool,
    fresh: Option<Fresh>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    resend: Option<Arc<dyn Fn() + Send + Sync>>,
}

struct Inner {
    texture: TextureId,
    stamp: AtomicU64,
    state: Mutex<State>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let uploader = self
            .state
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .uploader
            .take();
        if let Some(uploader) = uploader {
            uploader.forget(self.texture);
        }
    }
}

/// Where one producer's frames land, and how they are painted. A handle:
/// clones share one feed, and every method takes `&self`, so the producer
/// keeps a clone on its own thread. See the module docs.
#[derive(Clone)]
pub struct FrameFeed(Arc<Inner>);

impl Default for FrameFeed {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for FrameFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameFeed")
            .field("texture", &self.0.texture)
            .field("frame", &self.frame())
            .finish_non_exhaustive()
    }
}

impl FrameFeed {
    /// A feed with no frame yet.
    pub fn new() -> Self {
        Self(Arc::new(Inner {
            texture: TextureId::new(),
            stamp: AtomicU64::new(0),
            state: Mutex::new(State::default()),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The id the feed's frames are presented under on the GPU.
    pub fn texture(&self) -> TextureId {
        self.0.texture
    }

    /// Hand the feed the renderer's uploader, from an extract fn that reads
    /// the render world's [`FrameUploads`]; `None` under a renderer without
    /// one. A new uploader (the renderer brought a new device up) takes
    /// over from the next frame.
    pub fn attach(&self, uploads: Option<&FrameUploads>) {
        let mut s = self.state();
        let same = match (&s.uploader, uploads) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, &b.0),
            (None, None) => true,
            _ => false,
        };
        if !same {
            s.uploader = uploads.map(|u| u.0.clone());
        }
    }

    /// How to wake the app when a frame arrives.
    pub fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.state().waker = Some(waker);
    }

    /// How to ask the producer for the frame on screen again, for when the
    /// feed moves it from the GPU to pixels. A producer that cannot resend
    /// leaves it unset, and the next frame it pushes shows.
    pub fn set_resend(&self, resend: Arc<dyn Fn() + Send + Sync>) {
        self.state().resend = Some(resend);
    }

    /// Whether the element showing the feed is on screen, from the extract
    /// fn: `false` while it is hidden or scrolled out of view. A feed not
    /// shown drops the frames pushed into it, so a video playing out of
    /// sight decodes but is neither copied, uploaded nor painted, and wakes
    /// nobody. Shown again after it dropped one, it asks the producer to
    /// resend the frame on screen ([`Self::set_resend`]), which shows from
    /// this extract on. A feed is shown until told otherwise.
    pub fn set_shown(&self, shown: bool) {
        let resend = {
            let mut s = self.state();
            s.hidden = !shown;
            (shown && std::mem::take(&mut s.missed))
                .then(|| s.resend.clone())
                .flatten()
        };
        if let Some(resend) = resend {
            resend();
        }
    }

    /// Show `frame` from the next paint on. Call from any thread; an invalid
    /// frame is dropped, and so is every frame while the feed is not shown
    /// ([`Self::set_shown`]).
    pub fn push(&self, frame: &RgbaFrame<'_>) {
        if !frame.is_valid() {
            return;
        }
        let size = (frame.width, frame.height);
        let (uploader, mut pixels) = {
            let mut s = self.state();
            if s.hidden {
                s.missed = true;
                return;
            }
            // Frames the app has not looked at pile up while it does not
            // tick (a window the compositor does not show): past a few, they
            // are dropped, and the next look asks for the one on screen.
            if s.fresh.is_some() && s.resend.is_some() {
                if s.untaken >= UNTAKEN_FRAMES {
                    s.missed = true;
                    return;
                }
                s.untaken += 1;
            }
            let uploader = (!s.pixels_only).then(|| s.uploader.clone()).flatten();
            (uploader, s.pixels.take())
        };
        let stamp = self.0.stamp.fetch_add(1, Ordering::Relaxed) + 1;
        let on_gpu = uploader.is_some_and(|u| u.upload(self.0.texture, frame, stamp));
        if on_gpu {
            pixels = None;
        } else {
            let packed = frame.packed();
            pixels = Some(match pixels {
                Some(mut image) if (image.width(), image.height()) == size => {
                    image.write_rgba8(0, 0, size.0, size.1, &packed);
                    image
                }
                _ => PixelImage::from_rgba8(size.0, size.1, &packed),
            });
        }
        let waker = {
            let mut s = self.state();
            let before = s.frame;
            s.pixels = pixels;
            s.frame = Some(FeedFrame {
                size,
                stamp,
                on_gpu,
            });
            let needs = if on_gpu && before.is_some_and(|b| b.on_gpu && b.size == size) {
                Fresh::Present
            } else {
                Fresh::Extract
            };
            s.fresh = Some(match s.fresh {
                Some(Fresh::Extract) => Fresh::Extract,
                _ => needs,
            });
            s.waker.clone()
        };
        if let Some(wake) = waker {
            wake();
        }
    }

    /// Drop the frame: the feed shows nothing until the next push.
    pub fn clear(&self) {
        let mut s = self.state();
        if s.frame.take().is_some() {
            s.fresh = Some(Fresh::Extract);
        }
        s.pixels = None;
        s.missed = false;
        if let Some(u) = &s.uploader {
            u.forget(self.0.texture);
        }
    }

    /// The frame shown, if any.
    pub fn frame(&self) -> Option<FeedFrame> {
        self.state().frame
    }

    /// The pixels of the frame shown, when it is not on the GPU.
    pub fn pixels(&self) -> Option<PixelImage> {
        self.state().pixels.clone()
    }

    /// What arrived since the last call needs; `None` when nothing did.
    ///
    /// Frames pushed while the app went a long time without calling this
    /// are dropped rather than uploaded; the call then asks the producer to
    /// resend the frame on screen first, so what it returns covers it.
    pub fn take_fresh(&self) -> Option<Fresh> {
        let (fresh, resend) = {
            let mut s = self.state();
            s.untaken = 0;
            let resend = (!s.hidden && std::mem::take(&mut s.missed))
                .then(|| s.resend.clone())
                .flatten();
            (s.fresh.take(), resend)
        };
        let Some(resend) = resend else {
            return fresh;
        };
        resend();
        match (fresh, self.state().fresh.take()) {
            (Some(Fresh::Extract), _) | (_, Some(Fresh::Extract)) => Some(Fresh::Extract),
            (a, b) => a.or(b),
        }
    }

    /// A stamp that moves whenever what a paint draws changes in a way the
    /// scene has to be extracted again for: a new size, a move between the
    /// GPU and pixels, new pixels. A new frame on the GPU of the same size
    /// keeps it.
    pub fn revision(&self) -> u64 {
        let s = self.state();
        match (s.frame, &s.pixels) {
            (None, _) => 0,
            (Some(f), Some(p)) => p.version() ^ (u64::from(f.size.0) << 48) ^ 1,
            (Some(f), None) => (u64::from(f.size.0) << 32) | u64::from(f.size.1) | (1 << 63),
        }
    }

    /// Paint the frame with its top-left corner at the origin of
    /// `transform`, one frame pixel per unit. `Ok(false)` when there is no
    /// frame to paint.
    ///
    /// A texture the painter refuses moves the feed to pixels for good, asks
    /// the producer to resend the frame on screen, and returns the refusal;
    /// the frame shows from the next paint.
    pub fn paint(
        &self,
        painter: &mut dyn Painter,
        sampler: ImageSampler,
        transform: Affine,
    ) -> Result<bool, TextureRefusal> {
        let (frame, pixels) = {
            let s = self.state();
            (s.frame, s.pixels.clone())
        };
        let Some(frame) = frame else {
            return Ok(false);
        };
        if let Some(pixels) = pixels {
            painter.draw_pixels(&pixels, sampler, transform);
            return Ok(true);
        }
        let drawn = painter.draw_texture(
            &BackendImage {
                id: self.0.texture,
                width: frame.size.0,
                height: frame.size.1,
                fallback: None,
            },
            sampler,
            transform,
        );
        if let Err(refusal) = drawn {
            let resend = {
                let mut s = self.state();
                s.pixels_only = true;
                s.resend.clone()
            };
            if let Some(resend) = resend {
                resend();
            }
            return Err(refusal);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GlyphRun, MaskKind, Recording, Shape};
    use peniko::kurbo::{Rect, Stroke};
    use peniko::{BlendMode, BrushRef, Color, Fill, ImageBrush};
    use std::sync::atomic::AtomicUsize;

    fn frame(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        rgba.repeat((w * h) as usize)
    }

    struct Uploads {
        uploaded: AtomicUsize,
        forgot: AtomicUsize,
        accept: bool,
    }

    impl FrameUploader for Uploads {
        fn upload(&self, _: TextureId, _: &RgbaFrame<'_>, _: u64) -> bool {
            self.uploaded.fetch_add(1, Ordering::Relaxed);
            self.accept
        }
        fn forget(&self, _: TextureId) {
            self.forgot.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn uploads(accept: bool) -> (Arc<Uploads>, FrameUploads) {
        let u = Arc::new(Uploads {
            uploaded: AtomicUsize::new(0),
            forgot: AtomicUsize::new(0),
            accept,
        });
        (u.clone(), FrameUploads(u))
    }

    /// With no renderer attached a frame is kept as pixels, and asks for an
    /// extract.
    #[test]
    fn an_unattached_feed_keeps_pixels() {
        let feed = FrameFeed::new();
        assert_eq!(feed.take_fresh(), None);
        let data = frame(2, 2, [10, 20, 30, 255]);
        feed.push(&RgbaFrame {
            width: 2,
            height: 2,
            stride: 8,
            data: &data,
        });
        assert_eq!(feed.take_fresh(), Some(Fresh::Extract));
        assert_eq!(feed.take_fresh(), None);
        let f = feed.frame().unwrap();
        assert_eq!(f.size, (2, 2));
        assert!(!f.on_gpu);
        assert_eq!(feed.pixels().unwrap().pixel(1, 1), [10, 20, 30, 255]);
        let mut rec = Recording::default();
        assert_eq!(
            feed.paint(&mut rec, ImageSampler::default(), Affine::IDENTITY),
            Ok(true)
        );
    }

    /// Padding between rows is dropped, and a frame whose data is short is
    /// ignored.
    #[test]
    fn strides_are_packed_and_short_frames_dropped() {
        let feed = FrameFeed::new();
        let mut data = vec![0u8; 12 * 2];
        data[..4].copy_from_slice(&[1, 2, 3, 4]);
        data[12..16].copy_from_slice(&[5, 6, 7, 8]);
        feed.push(&RgbaFrame {
            width: 2,
            height: 2,
            stride: 12,
            data: &data,
        });
        let p = feed.pixels().unwrap();
        assert_eq!(p.pixel(0, 0), [1, 2, 3, 4]);
        assert_eq!(p.pixel(0, 1), [5, 6, 7, 8]);
        let before = feed.frame();
        feed.push(&RgbaFrame {
            width: 4,
            height: 4,
            stride: 16,
            data: &data,
        });
        assert_eq!(feed.frame(), before, "a short frame is dropped");
    }

    /// Frames go to the uploader once attached; a second frame of the same
    /// size only needs a present, and the texture is forgotten with the
    /// feed.
    #[test]
    fn an_attached_feed_uploads_and_presents() {
        let (seen, uploads) = uploads(true);
        let feed = FrameFeed::new();
        feed.attach(Some(&uploads));
        let woke = Arc::new(AtomicUsize::new(0));
        let w = woke.clone();
        feed.set_waker(Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }));
        let data = frame(4, 4, [0, 0, 0, 255]);
        let push = || {
            feed.push(&RgbaFrame {
                width: 4,
                height: 4,
                stride: 16,
                data: &data,
            });
        };
        push();
        assert_eq!(feed.take_fresh(), Some(Fresh::Extract));
        let r = feed.revision();
        push();
        assert_eq!(feed.take_fresh(), Some(Fresh::Present));
        assert_eq!(feed.revision(), r, "a frame on the GPU keeps the revision");
        assert!(feed.frame().unwrap().on_gpu);
        assert!(feed.pixels().is_none());
        assert_eq!(seen.uploaded.load(Ordering::Relaxed), 2);
        assert_eq!(woke.load(Ordering::Relaxed), 2);
        drop(feed);
        assert_eq!(seen.forgot.load(Ordering::Relaxed), 1);
    }

    /// A feed not shown drops frames: nothing is uploaded, kept or woken
    /// for them. Shown again, it asks the producer for the frame on screen,
    /// once.
    #[test]
    fn a_hidden_feed_drops_frames_until_shown() {
        let (seen, uploads) = uploads(true);
        let feed = FrameFeed::new();
        feed.attach(Some(&uploads));
        let woke = Arc::new(AtomicUsize::new(0));
        let w = woke.clone();
        feed.set_waker(Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }));
        let resent = Arc::new(AtomicUsize::new(0));
        let r = resent.clone();
        feed.set_resend(Arc::new(move || {
            r.fetch_add(1, Ordering::Relaxed);
        }));
        let data = frame(4, 4, [0, 0, 0, 255]);
        let push = || {
            feed.push(&RgbaFrame {
                width: 4,
                height: 4,
                stride: 16,
                data: &data,
            });
        };
        feed.set_shown(false);
        for _ in 0..3 {
            push();
        }
        assert_eq!(seen.uploaded.load(Ordering::Relaxed), 0, "no upload");
        assert_eq!(woke.load(Ordering::Relaxed), 0, "nobody woken");
        assert_eq!(feed.take_fresh(), None);
        assert_eq!(feed.frame(), None);
        feed.set_shown(true);
        assert_eq!(resent.load(Ordering::Relaxed), 1, "the frame is asked for");
        feed.set_shown(true);
        assert_eq!(resent.load(Ordering::Relaxed), 1, "once");
        push();
        assert_eq!(seen.uploaded.load(Ordering::Relaxed), 1);
        assert_eq!(feed.take_fresh(), Some(Fresh::Extract));
        // Hidden with nothing dropped, shown again: nothing to ask for.
        feed.set_shown(false);
        feed.set_shown(true);
        assert_eq!(resent.load(Ordering::Relaxed), 1);
    }

    /// An app that stops looking (a window the compositor does not show
    /// never ticks) stops costing uploads after a few frames; its next look
    /// asks the producer for the frame on screen.
    #[test]
    fn frames_the_app_does_not_take_stop_uploading() {
        let (seen, uploads) = uploads(true);
        let feed = FrameFeed::new();
        feed.attach(Some(&uploads));
        let resent = Arc::new(AtomicUsize::new(0));
        let r = resent.clone();
        let again = feed.clone();
        let data = frame(4, 4, [0, 0, 0, 255]);
        let resend_data = data.clone();
        feed.set_resend(Arc::new(move || {
            r.fetch_add(1, Ordering::Relaxed);
            again.push(&RgbaFrame {
                width: 4,
                height: 4,
                stride: 16,
                data: &resend_data,
            });
        }));
        let push = || {
            feed.push(&RgbaFrame {
                width: 4,
                height: 4,
                stride: 16,
                data: &data,
            });
        };
        // Taken every frame: every frame goes up.
        for _ in 0..5 {
            push();
            assert!(feed.take_fresh().is_some());
        }
        assert_eq!(seen.uploaded.load(Ordering::Relaxed), 5);
        assert_eq!(resent.load(Ordering::Relaxed), 0);
        // Not taken: the frame and two more go up, then none.
        for _ in 0..10 {
            push();
        }
        assert_eq!(
            seen.uploaded.load(Ordering::Relaxed),
            5 + 1 + UNTAKEN_FRAMES as usize
        );
        let stamp = feed.frame().unwrap().stamp;
        // The next look brings the frame on screen up first.
        assert_eq!(feed.take_fresh(), Some(Fresh::Present));
        assert_eq!(resent.load(Ordering::Relaxed), 1);
        assert!(feed.frame().unwrap().stamp > stamp);
        assert_eq!(feed.take_fresh(), None);
        push();
        assert_eq!(feed.take_fresh(), Some(Fresh::Present));
    }

    /// An uploader that refuses leaves the frame as pixels.
    #[test]
    fn a_refused_upload_keeps_pixels() {
        let (_, uploads) = uploads(false);
        let feed = FrameFeed::new();
        feed.attach(Some(&uploads));
        let data = frame(1, 1, [9, 9, 9, 255]);
        feed.push(&RgbaFrame {
            width: 1,
            height: 1,
            stride: 4,
            data: &data,
        });
        assert!(!feed.frame().unwrap().on_gpu);
        assert!(feed.pixels().is_some());
    }

    /// A painter that cannot show the texture moves the feed to pixels and
    /// asks for the frame again.
    #[test]
    fn a_refused_texture_falls_back_to_pixels() {
        /// A painter with no backend textures: the trait's own
        /// `draw_texture` runs, and refuses.
        struct NoTextures(Recording);
        impl Painter for NoTextures {
            fn fill(
                &mut self,
                style: Fill,
                transform: Affine,
                brush: BrushRef<'_>,
                brush_transform: Option<Affine>,
                shape: &Shape<'_>,
            ) {
                self.0.fill(style, transform, brush, brush_transform, shape);
            }
            fn stroke(
                &mut self,
                style: &Stroke,
                transform: Affine,
                brush: BrushRef<'_>,
                brush_transform: Option<Affine>,
                shape: &Shape<'_>,
            ) {
                self.0
                    .stroke(style, transform, brush, brush_transform, shape);
            }
            fn push_layer(
                &mut self,
                clip_style: Fill,
                blend: BlendMode,
                alpha: f32,
                transform: Affine,
                clip: &Shape<'_>,
            ) {
                self.0.push_layer(clip_style, blend, alpha, transform, clip);
            }
            fn pop_layer(&mut self) {
                self.0.pop_layer();
            }
            fn draw_masked(
                &mut self,
                kind: MaskKind,
                transform: Affine,
                region: &Shape<'_>,
                mask: &mut dyn FnMut(&mut dyn Painter),
                content: &mut dyn FnMut(&mut dyn Painter),
            ) {
                self.0.draw_masked(kind, transform, region, mask, content);
            }
            fn layer_depth(&self) -> usize {
                self.0.layer_depth()
            }
            fn draw_blurred_rounded_rect(
                &mut self,
                transform: Affine,
                rect: Rect,
                color: Color,
                radius: f64,
                std_dev: f64,
            ) {
                self.0
                    .draw_blurred_rounded_rect(transform, rect, color, radius, std_dev);
            }
            fn draw_image(&mut self, image: &ImageBrush, transform: Affine) {
                self.0.draw_image(image, transform);
            }
            fn draw_glyphs(&mut self, run: &GlyphRun<'_>) {
                self.0.draw_glyphs(run);
            }
            fn backend_id(&self) -> &'static str {
                "no-textures"
            }
            fn native(&mut self) -> &mut dyn std::any::Any {
                self
            }
        }
        let (_, uploads) = uploads(true);
        let feed = FrameFeed::new();
        feed.attach(Some(&uploads));
        let resent = Arc::new(AtomicUsize::new(0));
        let r = resent.clone();
        feed.set_resend(Arc::new(move || {
            r.fetch_add(1, Ordering::Relaxed);
        }));
        let data = frame(2, 1, [1, 1, 1, 255]);
        let push = || {
            feed.push(&RgbaFrame {
                width: 2,
                height: 1,
                stride: 8,
                data: &data,
            });
        };
        push();
        let mut painter = NoTextures(Recording::default());
        assert_eq!(
            feed.paint(&mut painter, ImageSampler::default(), Affine::IDENTITY),
            Err(TextureRefusal::Unavailable)
        );
        assert_eq!(resent.load(Ordering::Relaxed), 1);
        push();
        assert!(!feed.frame().unwrap().on_gpu, "frames go to pixels now");
        assert_eq!(
            feed.paint(&mut painter, ImageSampler::default(), Affine::IDENTITY),
            Ok(true)
        );
        feed.clear();
        assert_eq!(feed.frame(), None);
        assert_eq!(feed.revision(), 0);
        assert_eq!(
            feed.paint(&mut painter, ImageSampler::default(), Affine::IDENTITY),
            Ok(false)
        );
    }
}
