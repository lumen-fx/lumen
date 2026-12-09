//! Video in a Lumen app: a `<video>` element that plays video files the way
//! HTML's does.
//!
//! ```lmn
//! <video id="intro" src="media/intro.webm" controls="true" poster="media/intro.png" />
//! ```
//!
//! ```candela
//! fn on_click(id: string) {
//!     if id == "replay" {
//!         video::set_current_time("intro", 0.0);
//!         video::play("intro");
//!     }
//! }
//!
//! fn on_video_ended(id: string) {
//!     lumen::signal_set("done", true);
//! }
//! ```
//!
//! The element takes HTML's attributes (`src`, `controls`, `autoplay`,
//! `loop`, `muted`, `poster`), the `video` namespace gives scripts HTML's
//! media properties as functions (`play`, `pause`, `current_time`,
//! `duration`, `volume`, `playback_rate`, ...), and the element's events
//! arrive as `on_video_play`, `on_video_pause`, `on_video_ended`,
//! `on_video_timeupdate`, `on_video_loadedmetadata` and `on_video_error`.
//! Playback runs on the decoder's own threads: frames reach the screen with
//! no script involved, and `timeupdate` fires a few times a second, not per
//! frame.
//!
//! Decoding is the platform's. On Linux the module opens the system's
//! GStreamer at run time, so the formats that play are the ones its
//! installed plugins decode; nothing is bundled. Other platforms raise
//! `error` with "video playback is not supported on <platform> yet". In a
//! web build the element is the browser's own `<video>`.
//!
//! One implementation, two link shapes, like every std module: the `cdylib`
//! is the bundled `lumen-video` module an app declares in `lumen.toml`
//! (`lumen-video = { bundled = true }` under `[dependencies]`), and the
//! `lib` is [`VideoPlugin`] for a build that installs it itself.

#![warn(missing_docs)]

mod controls;
mod gst;
pub mod media;
mod paint;
mod player;
mod plugin;

pub use controls::{Part, PartKind, Parts, clock};
pub use media::{Media, VideoEvent};
pub use paint::{EXTENSION_ID, VideoLeaf, VideoPainter, extract_videos};
pub use plugin::{
    DESCRIPTOR, NAME, TAG, UA_CSS, VideoElement, VideoMessage, VideoPlugin, VideoSet,
};

/// Whether this platform has a video backend and it opened: `Err` says why
/// not, as a `<video>`'s `error` event would.
pub fn backend_available() -> Result<(), String> {
    gst::get().map(|_| ())
}

// The module entry: the loader constructs the plugin from the app's `config`
// table, whether it opened this crate's library or found it linked in.
lumen_module::lumen_module!("lumen-video", |config: lumen_module::ModuleConfig| {
    VideoPlugin::new(config)
});
