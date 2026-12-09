//! One playing video: a GStreamer `playbin` whose video comes out as RGBA
//! frames through an `appsink`, and whose audio plays on the system's own
//! output.
//!
//! GStreamer runs the pipeline on threads of its own and keeps audio and
//! video in step by its clock, so frames arrive already paced: each one
//! reaches the [`Listener`] when it is due on screen, and nothing on the
//! app's side has to time them. What the pipeline says about itself (end of
//! stream, errors, a finished seek) reaches the listener the same way.

use crate::gst::{self, Gst, Ptr};
use lumen_module::lumen_paint::RgbaFrame as Frame;
use std::ffi::{c_int, c_void};
use std::sync::Arc;

/// What the pipeline reports, besides frames.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    /// The stream played to its end.
    Ended,
    /// Playback failed; the text says why.
    Error(String),
    /// A state change or a seek finished: the pipeline is ready to report a
    /// position and a duration.
    Settled,
    /// The stream's duration changed.
    DurationChanged,
}

/// Hears a pipeline. Called on GStreamer's threads.
pub trait Listener: Send + Sync + 'static {
    /// A frame is due on screen. `preroll` is the frame a paused pipeline
    /// shows: the first one after loading or a seek.
    fn frame(&self, frame: &Frame<'_>, preroll: bool);
    /// The pipeline reports something.
    fn note(&self, note: Note);
}

/// A pipeline playing one source.
pub struct Player {
    gst: &'static Gst,
    playbin: Ptr,
    appsink: Ptr,
    bus: Ptr,
}

// SAFETY: GStreamer objects are thread-safe; every call below is one
// GStreamer documents as callable from any thread.
unsafe impl Send for Player {}
// SAFETY: as above.
unsafe impl Sync for Player {}

/// What the callbacks hold: the listener and the pipeline it hears.
struct Ctx {
    gst: &'static Gst,
    playbin: Ptr,
    listener: Arc<dyn Listener>,
}

// SAFETY: the pipeline pointer is only compared and handed to GStreamer,
// whose objects are thread-safe; the listener is `Send + Sync`.
unsafe impl Send for Ctx {}
// SAFETY: as above.
unsafe impl Sync for Ctx {}

/// Where an `audio` option sends the sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audio {
    /// The system's default output.
    Device,
    /// Nowhere: decoded and paced, never heard. A headless run, or an app
    /// that turned audio off.
    Silent,
}

impl Player {
    /// Start loading `uri`, paused on its first frame.
    ///
    /// # Errors
    ///
    /// GStreamer is not installed, or lacks the elements playback needs.
    pub fn open(uri: &str, audio: Audio, listener: Arc<dyn Listener>) -> Result<Self, String> {
        let gst = gst::get()?;
        let make = |factory: &str| {
            let f = gst::cstr(factory);
            // SAFETY: a C string in, a floating reference or null out.
            let e = unsafe { (gst.element_factory_make)(f.as_ptr(), std::ptr::null()) };
            (!e.is_null()).then_some(e)
        };
        let missing = |what: &str| {
            format!(
                "GStreamer has no {what} element; install GStreamer's base plugins \
                 (gstreamer1.0-plugins-base on Debian and Ubuntu, gst-plugins-base on Arch and Fedora)"
            )
        };
        let playbin = make("playbin").ok_or_else(|| missing("playbin"))?;
        // SAFETY: the playbin is floating; this makes the reference ours.
        unsafe { (gst.object_ref_sink)(playbin) };
        let Some(appsink) = make("appsink") else {
            // SAFETY: the reference taken above.
            unsafe { (gst.object_unref)(playbin) };
            return Err(missing("appsink"));
        };
        // SAFETY: as for the playbin; the pipeline takes its own reference
        // below and this one is the player's.
        unsafe { (gst.object_ref)(appsink) };
        let caps = gst::cstr("video/x-raw,format=RGBA,pixel-aspect-ratio=1/1");
        // SAFETY: GObject property calls with each value of the property's
        // own type, the list ended by a null name.
        unsafe {
            let caps = (gst.caps_from_string)(caps.as_ptr());
            (gst.g_object_set)(
                appsink,
                c"caps".as_ptr(),
                caps,
                c"sync".as_ptr(),
                1 as c_int,
                c"max-buffers".as_ptr(),
                2 as std::ffi::c_uint,
                c"enable-last-sample".as_ptr(),
                1 as c_int,
                std::ptr::null::<c_void>(),
            );
            (gst.mini_object_unref)(caps);
            let uri = gst::cstr(uri);
            (gst.g_object_set)(
                playbin,
                c"uri".as_ptr(),
                uri.as_ptr(),
                c"video-sink".as_ptr(),
                appsink,
                std::ptr::null::<c_void>(),
            );
        }
        if audio == Audio::Silent
            && let Some(sink) = make("fakesink")
        {
            // SAFETY: as above; the playbin takes the floating reference.
            unsafe {
                (gst.g_object_set)(
                    sink,
                    c"sync".as_ptr(),
                    1 as c_int,
                    std::ptr::null::<c_void>(),
                );
                (gst.g_object_set)(
                    playbin,
                    c"audio-sink".as_ptr(),
                    sink,
                    std::ptr::null::<c_void>(),
                );
            }
        }
        let ctx = Arc::new(Ctx {
            gst,
            playbin,
            listener,
        });
        let callbacks = gst::AppSinkCallbacks {
            eos: None,
            new_preroll: Some(on_preroll),
            new_sample: Some(on_sample),
            new_event: None,
            propose_allocation: None,
            reserved: [std::ptr::null_mut(); 2],
        };
        // SAFETY: each registration holds one strong count of the context,
        // which its destroy notify gives back.
        let bus = unsafe {
            (gst.app_sink_set_callbacks)(
                appsink,
                &callbacks,
                Arc::into_raw(ctx.clone()).cast_mut().cast(),
                Some(drop_ctx),
            );
            let bus = (gst.element_get_bus)(playbin);
            (gst.bus_set_sync_handler)(
                bus,
                Some(on_message),
                Arc::into_raw(ctx).cast_mut().cast(),
                Some(drop_ctx),
            );
            bus
        };
        let player = Self {
            gst,
            playbin,
            appsink,
            bus,
        };
        player.set_state(gst::STATE_PAUSED)?;
        Ok(player)
    }

    fn set_state(&self, state: c_int) -> Result<(), String> {
        // SAFETY: a live pipeline.
        let r = unsafe { (self.gst.element_set_state)(self.playbin, state) };
        if r == gst::STATE_CHANGE_FAILURE {
            return Err("the video could not be opened".into());
        }
        Ok(())
    }

    /// Play from where it is.
    pub fn play(&self) -> Result<(), String> {
        self.set_state(gst::STATE_PLAYING)
    }

    /// Hold the frame on screen.
    pub fn pause(&self) -> Result<(), String> {
        self.set_state(gst::STATE_PAUSED)
    }

    /// Jump to `secs` and play on at `rate`. `false` when the pipeline is not
    /// ready to seek yet.
    pub fn seek(&self, secs: f64, rate: f64) -> bool {
        let at = (secs.max(0.0) * gst::SECOND) as i64;
        // SAFETY: a live pipeline.
        unsafe {
            (self.gst.element_seek)(
                self.playbin,
                rate,
                gst::FORMAT_TIME,
                gst::SEEK_FLAG_FLUSH | gst::SEEK_FLAG_ACCURATE,
                gst::SEEK_TYPE_SET,
                at,
                gst::SEEK_TYPE_NONE,
                -1,
            ) != 0
        }
    }

    /// Where playback is, in seconds; `None` before the pipeline knows.
    pub fn position(&self) -> Option<f64> {
        let mut at = 0i64;
        // SAFETY: a live pipeline and an out-pointer.
        let ok =
            unsafe { (self.gst.element_query_position)(self.playbin, gst::FORMAT_TIME, &mut at) };
        (ok != 0 && at >= 0).then(|| at as f64 / gst::SECOND)
    }

    /// How long the stream is, in seconds; `None` before the pipeline knows,
    /// and for a stream with no end.
    pub fn duration(&self) -> Option<f64> {
        let mut d = 0i64;
        // SAFETY: a live pipeline and an out-pointer.
        let ok =
            unsafe { (self.gst.element_query_duration)(self.playbin, gst::FORMAT_TIME, &mut d) };
        (ok != 0 && d >= 0).then(|| d as f64 / gst::SECOND)
    }

    /// Set the output volume, `0.0` to `1.0`.
    pub fn set_volume(&self, volume: f64) {
        // SAFETY: a double property, given a double.
        unsafe {
            (self.gst.g_object_set)(
                self.playbin,
                c"volume".as_ptr(),
                volume.clamp(0.0, 1.0),
                std::ptr::null::<c_void>(),
            );
        }
    }

    /// Silence the output, or give it back.
    pub fn set_muted(&self, muted: bool) {
        // SAFETY: a boolean property, given a gboolean.
        unsafe {
            (self.gst.g_object_set)(
                self.playbin,
                c"mute".as_ptr(),
                c_int::from(muted),
                std::ptr::null::<c_void>(),
            );
        }
    }

    /// Hand the listener the frame on screen again, as if it had just
    /// arrived. `false` when there is none.
    pub fn resend_last(&self, listener: &dyn Listener) -> bool {
        // SAFETY: a live sink; the sample is ours to release.
        unsafe {
            let sample = (self.gst.base_sink_get_last_sample)(self.appsink);
            if sample.is_null() {
                return false;
            }
            deliver(self.gst, sample, listener, true);
            (self.gst.mini_object_unref)(sample);
        }
        true
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: the pipeline stops before the references go; stopping it
        // joins its threads, so no callback runs after this.
        unsafe {
            (self.gst.element_set_state)(self.playbin, gst::STATE_NULL);
            (self.gst.bus_set_sync_handler)(self.bus, None, std::ptr::null_mut(), None);
            (self.gst.object_unref)(self.bus);
            (self.gst.object_unref)(self.appsink);
            (self.gst.object_unref)(self.playbin);
        }
    }
}

unsafe extern "C" fn drop_ctx(ctx: Ptr) {
    // SAFETY: one of the counts `Player::open` gave out.
    drop(unsafe { Arc::from_raw(ctx.cast::<Ctx>().cast_const()) });
}

/// Map a sample's buffer and hand the frame to the listener.
///
/// # Safety
///
/// `sample` is a live `GstSample`.
unsafe fn deliver(gst: &Gst, sample: Ptr, listener: &dyn Listener, preroll: bool) -> c_int {
    // SAFETY: getters on a live sample; the structure belongs to the caps.
    unsafe {
        let caps = (gst.sample_get_caps)(sample);
        let buffer = (gst.sample_get_buffer)(sample);
        if caps.is_null() || buffer.is_null() {
            return gst::FLOW_OK;
        }
        let s = (gst.caps_get_structure)(caps, 0);
        let (mut w, mut h) = (0, 0);
        if s.is_null()
            || (gst.structure_get_int)(s, c"width".as_ptr(), &mut w) == 0
            || (gst.structure_get_int)(s, c"height".as_ptr(), &mut h) == 0
            || w <= 0
            || h <= 0
        {
            return gst::FLOW_OK;
        }
        let mut map = gst::MapInfo::default();
        if (gst.buffer_map)(buffer, &mut map, gst::MAP_READ) == 0 {
            return gst::FLOW_ERROR;
        }
        let (w, h) = (w as u32, h as u32);
        let stride = map.size / h as usize;
        if !map.data.is_null() && stride >= w as usize * 4 {
            let data = std::slice::from_raw_parts(map.data, map.size);
            listener.frame(
                &Frame {
                    width: w,
                    height: h,
                    stride,
                    data,
                },
                preroll,
            );
        }
        (gst.buffer_unmap)(buffer, &mut map);
    }
    gst::FLOW_OK
}

unsafe extern "C" fn on_sample(sink: Ptr, ctx: Ptr) -> c_int {
    // SAFETY: the context outlives the callbacks registered with it.
    let ctx = unsafe { &*ctx.cast::<Ctx>() };
    let gst = ctx.gst;
    // SAFETY: a live sink with a sample waiting.
    unsafe {
        let sample = (gst.app_sink_pull_sample)(sink);
        if sample.is_null() {
            return gst::FLOW_OK;
        }
        let r = deliver(gst, sample, &*ctx.listener, false);
        (gst.mini_object_unref)(sample);
        r
    }
}

unsafe extern "C" fn on_preroll(sink: Ptr, ctx: Ptr) -> c_int {
    // SAFETY: as in `on_sample`.
    let ctx = unsafe { &*ctx.cast::<Ctx>() };
    let gst = ctx.gst;
    // SAFETY: a live sink with a preroll sample waiting.
    unsafe {
        let sample = (gst.app_sink_pull_preroll)(sink);
        if sample.is_null() {
            return gst::FLOW_OK;
        }
        let r = deliver(gst, sample, &*ctx.listener, true);
        (gst.mini_object_unref)(sample);
        r
    }
}

unsafe extern "C" fn on_message(_bus: Ptr, msg: Ptr, ctx: Ptr) -> c_int {
    // SAFETY: as in `on_sample`.
    let ctx = unsafe { &*ctx.cast::<Ctx>() };
    // SAFETY: a live message.
    let kind = unsafe { Gst::message_type(msg) };
    let note = match kind {
        gst::MESSAGE_EOS => Some(Note::Ended),
        // SAFETY: an error message.
        gst::MESSAGE_ERROR => Some(Note::Error(unsafe { ctx.gst.error_text(msg) })),
        gst::MESSAGE_ASYNC_DONE => Some(Note::Settled),
        gst::MESSAGE_DURATION_CHANGED => Some(Note::DurationChanged),
        gst::MESSAGE_STATE_CHANGED
            // SAFETY: a live message.
            if unsafe { Gst::message_src(msg) } == ctx.playbin =>
        {
            let (mut old, mut new, mut pending) = (0, 0, 0);
            // SAFETY: a state-changed message and three out-pointers.
            unsafe { (ctx.gst.message_parse_state_changed)(msg, &mut old, &mut new, &mut pending) };
            (new == gst::STATE_PLAYING).then_some(Note::Settled)
        }
        _ => None,
    };
    if let Some(note) = note {
        ctx.listener.note(note);
    }
    // A sync handler that drops a message owns it, and every message holds
    // a reference to the element that posted it: one left alive keeps the
    // whole pipeline alive after the player is gone.
    // SAFETY: the message is ours on the drop path, released once.
    unsafe { (ctx.gst.mini_object_unref)(msg) };
    gst::BUS_DROP
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Quiet;

    impl Listener for Quiet {
        fn frame(&self, _: &Frame<'_>, _: bool) {}
        fn note(&self, _: Note) {}
    }

    /// The references a GObject holds: the count after its class pointer.
    ///
    /// # Safety
    ///
    /// `object` is a live GObject.
    unsafe fn ref_count(object: Ptr) -> u32 {
        // SAFETY: `GObject` starts with a `GTypeInstance` (one pointer)
        // and then its reference count, in every GLib 2.x release.
        unsafe {
            (*object
                .cast::<u8>()
                .add(std::mem::size_of::<Ptr>())
                .cast::<std::sync::atomic::AtomicU32>())
            .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    /// A player that played and went away leaves nothing holding its
    /// pipeline: the messages the pipeline posted are released, so the
    /// pipeline, its bus and its threads are freed with the player.
    #[test]
    fn a_dropped_player_releases_its_pipeline() {
        let Ok(gst) = gst::get() else {
            return;
        };
        let clip = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/colors.ogv");
        let uri = gst
            .file_uri(std::path::Path::new(clip))
            .expect("a file URI");
        let player = Player::open(&uri, Audio::Silent, Arc::new(Quiet)).expect("the clip opens");
        player.play().expect("it plays");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while player.position().is_none_or(|t| t < 0.3) {
            assert!(
                std::time::Instant::now() < deadline,
                "the clip never played"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let playbin = player.playbin;
        // SAFETY: a live pipeline; this reference is the test's own.
        unsafe { (gst.object_ref)(playbin) };
        drop(player);
        // SAFETY: still alive through the test's reference.
        let left = unsafe { ref_count(playbin) };
        // SAFETY: the test's reference, given back.
        unsafe { (gst.object_unref)(playbin) };
        assert_eq!(left, 1, "only the test still holds the pipeline");
    }
}
