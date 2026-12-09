//! One `<video>` element's playback: what HTML's `HTMLMediaElement` keeps
//! (paused, ended, the time, the volume, the rate), the frame on screen, and
//! the events the element still has to raise.
//!
//! A [`Media`] is shared by the element, the script functions (which reach
//! it by the element's id), the painter, and GStreamer's threads, which hand
//! it frames and notes as they come. Nothing here runs per frame on the
//! app's side: a frame lands in the texture or pixel image the painter
//! reads, and the app is woken to put it up.

use crate::player::{Audio, Listener, Note, Player};
use lumen_module::lumen_paint::{FrameFeed, RgbaFrame};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How often `timeupdate` fires while a video plays, at most: HTML's
/// browsers fire it every 15 to 250 milliseconds, and the slow end is
/// plenty for a seek bar and keeps scripts out of the frame loop.
pub const TIMEUPDATE_EVERY: Duration = Duration::from_millis(250);

/// The rates `playback_rate` accepts; the bounds browsers keep.
pub const RATE_RANGE: (f64, f64) = (0.0625, 16.0);

/// Something the element raises, in the order it happened.
#[derive(Clone, Debug, PartialEq)]
pub enum VideoEvent {
    /// Playback started or resumed.
    Play,
    /// Playback paused, by a call, the controls, or the end of the video.
    Pause,
    /// The video played to its end and does not loop.
    Ended,
    /// The playback position moved: seconds.
    TimeUpdate(f64),
    /// The duration and size are known: seconds, width, height.
    LoadedMetadata(f64, u32, u32),
    /// The video could not be loaded or played.
    Error(String),
}

impl VideoEvent {
    /// The script handler the event calls.
    pub fn handler(&self) -> &'static str {
        match self {
            VideoEvent::Play => "on_video_play",
            VideoEvent::Pause => "on_video_pause",
            VideoEvent::Ended => "on_video_ended",
            VideoEvent::TimeUpdate(_) => "on_video_timeupdate",
            VideoEvent::LoadedMetadata(..) => "on_video_loadedmetadata",
            VideoEvent::Error(_) => "on_video_error",
        }
    }
}

#[derive(Default)]
struct State {
    paused: bool,
    ended: bool,
    looping: bool,
    muted: bool,
    volume: f64,
    rate: f64,
    duration: Option<f64>,
    size: Option<(u32, u32)>,
    error: Option<String>,
    /// A seek asked for and not finished: what `current_time` reads.
    seek_to: Option<f64>,
    /// The seek waits for the pipeline to settle first.
    seek_waiting: bool,
    /// A rate set before the pipeline settled, which it has yet to take.
    rate_waiting: bool,
    /// The pipeline has prerolled at least once.
    settled: bool,
    metadata_sent: bool,
    /// Where playback was when last asked.
    last_time: f64,
    last_timeupdate: Option<Instant>,
    /// Playback or a seek has happened: the poster gives way to frames.
    started: bool,
    /// The video looped at its end and has to start over.
    restart: bool,
    /// The video ended: the pipeline, still playing at its end, has to be
    /// paused, or a seek would play on from where it lands.
    halt: bool,
    events: Vec<VideoEvent>,
    /// Counts loads, so notes from a replaced pipeline are told apart.
    generation: u64,
}

/// One element's playback.
pub struct Media {
    /// The element's id, as scripts name it.
    pub id: String,
    /// Where its frames land, and how they are painted.
    pub feed: FrameFeed,
    state: Mutex<State>,
    player: Mutex<Option<Arc<Player>>>,
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// Hears one load's pipeline; drops what a replaced one still says.
struct Ear {
    media: std::sync::Weak<Media>,
    generation: u64,
}

impl Listener for Ear {
    fn frame(&self, frame: &RgbaFrame<'_>, preroll: bool) {
        if let Some(media) = self.media.upgrade() {
            media.take_frame(self.generation, frame, preroll);
        }
    }

    fn note(&self, note: Note) {
        if let Some(media) = self.media.upgrade() {
            media.take_note(self.generation, note);
        }
    }
}

impl Media {
    /// A video with nothing loaded: paused, at full volume and rate.
    pub fn new(id: String) -> Arc<Self> {
        let media = Arc::new(Self {
            id,
            feed: FrameFeed::new(),
            state: Mutex::new(State {
                paused: true,
                volume: 1.0,
                rate: 1.0,
                ..State::default()
            }),
            player: Mutex::new(None),
            waker: Mutex::new(None),
        });
        // A frame the painter moves from the GPU to pixels comes again from
        // the pipeline, which keeps the one on screen.
        let weak = Arc::downgrade(&media);
        media.feed.set_resend(Arc::new(move || {
            if let Some(media) = weak.upgrade() {
                media.resend();
            }
        }));
        media
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn player(&self) -> Option<Arc<Player>> {
        self.player
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// How to wake the app when something arrives.
    pub fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.feed.set_waker(waker.clone());
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
    }

    /// Whether a waker was given.
    pub fn has_waker(&self) -> bool {
        self.waker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    fn wake(&self) {
        let waker = self.waker.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(wake) = waker {
            wake();
        }
    }

    /// Load `uri`, replacing what played. `Err` is the reason it cannot
    /// play, which also goes out as an `error` event.
    pub fn load(self: &Arc<Self>, uri: Result<String, String>, audio: Audio) {
        let old = self.player.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(old);
        let generation = {
            let mut s = self.state();
            s.generation += 1;
            s.paused = true;
            s.ended = false;
            s.duration = None;
            s.size = None;
            s.error = None;
            s.seek_to = None;
            s.seek_waiting = false;
            s.settled = false;
            s.metadata_sent = false;
            s.last_time = 0.0;
            s.started = false;
            s.restart = false;
            s.rate_waiting = s.rate != 1.0;
            s.generation
        };
        self.feed.clear();
        let opened = uri.and_then(|uri| {
            let ear = Arc::new(Ear {
                media: Arc::downgrade(self),
                generation,
            });
            Player::open(&uri, audio, ear)
        });
        match opened {
            Ok(player) => {
                let (volume, muted) = {
                    let s = self.state();
                    (s.volume, s.muted)
                };
                player.set_volume(volume);
                player.set_muted(muted);
                *self.player.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(player));
            }
            Err(why) => self.fail(why),
        }
    }

    /// Unload: stop the pipeline and forget the frame.
    pub fn unload(&self) {
        let old = self.player.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(old);
        self.state().generation += 1;
        self.feed.clear();
    }

    fn fail(&self, why: String) {
        {
            let mut s = self.state();
            s.error = Some(why.clone());
            s.events.push(VideoEvent::Error(why));
        }
        self.wake();
    }

    /// Start or resume playback. From the end, it starts over.
    pub fn play(&self) {
        let Some(player) = self.player() else {
            return;
        };
        let (restart, rate) = {
            let mut s = self.state();
            if !s.paused {
                return;
            }
            s.paused = false;
            s.started = true;
            s.events.push(VideoEvent::Play);
            let restart = s.ended;
            s.ended = false;
            if restart {
                s.seek_to = Some(0.0);
            }
            (restart, s.rate)
        };
        if restart {
            player.seek(0.0, rate);
        }
        if let Err(why) = player.play() {
            self.fail(why);
        }
        self.wake();
    }

    /// Pause, holding the frame on screen.
    pub fn pause(&self) {
        let Some(player) = self.player() else {
            return;
        };
        {
            let mut s = self.state();
            if s.paused {
                return;
            }
            s.paused = true;
        }
        let _ = player.pause();
        let at = self.current_time();
        {
            let mut s = self.state();
            s.last_time = at;
            s.events.push(VideoEvent::TimeUpdate(at));
            s.events.push(VideoEvent::Pause);
        }
        self.wake();
    }

    /// Whether playback is paused.
    pub fn paused(&self) -> bool {
        self.state().paused
    }

    /// Whether the video played to its end.
    pub fn ended(&self) -> bool {
        self.state().ended
    }

    /// The playback position in seconds: where a seek is going while it
    /// runs, the end once the video ended.
    pub fn current_time(&self) -> f64 {
        let (seek, ended, duration, last) = {
            let s = self.state();
            (s.seek_to, s.ended, s.duration, s.last_time)
        };
        if let Some(t) = seek {
            return t;
        }
        if ended && let Some(d) = duration {
            return d;
        }
        let at = self.player().and_then(|p| p.position()).unwrap_or(last);
        let at = duration.map_or(at, |d| at.min(d));
        self.state().last_time = at;
        at
    }

    /// Seek to `secs`, held to the video's length.
    pub fn set_current_time(&self, secs: f64) {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        let (secs, ready, rate) = {
            let mut s = self.state();
            let secs = s.duration.map_or(secs, |d| secs.min(d));
            s.seek_to = Some(secs);
            s.started = true;
            s.ended = false;
            s.seek_waiting = !s.settled;
            (secs, s.settled, s.rate)
        };
        if ready && let Some(p) = self.player() {
            p.seek(secs, rate);
        }
        self.wake();
    }

    /// The video's length in seconds; 0 until it is known.
    pub fn duration(&self) -> f64 {
        self.state().duration.unwrap_or(0.0)
    }

    /// The frame size in pixels; `(0, 0)` until it is known.
    pub fn video_size(&self) -> (u32, u32) {
        self.state().size.unwrap_or((0, 0))
    }

    /// The output volume, `0.0` to `1.0`.
    pub fn volume(&self) -> f64 {
        self.state().volume
    }

    /// Set the output volume, held to `0.0` to `1.0`.
    pub fn set_volume(&self, volume: f64) {
        let volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.state().volume = volume;
        if let Some(p) = self.player() {
            p.set_volume(volume);
        }
    }

    /// Whether the sound is off.
    pub fn muted(&self) -> bool {
        self.state().muted
    }

    /// Turn the sound off or on.
    pub fn set_muted(&self, muted: bool) {
        self.state().muted = muted;
        if let Some(p) = self.player() {
            p.set_muted(muted);
        }
        self.wake();
    }

    /// Whether the video starts over at its end.
    pub fn set_loop(&self, looping: bool) {
        self.state().looping = looping;
    }

    /// The playback rate: 1 is normal speed.
    pub fn playback_rate(&self) -> f64 {
        self.state().rate
    }

    /// Set the playback rate, held to [`RATE_RANGE`].
    pub fn set_playback_rate(&self, rate: f64) {
        let rate = if rate.is_finite() {
            rate.clamp(RATE_RANGE.0, RATE_RANGE.1)
        } else {
            1.0
        };
        let settled = {
            let mut s = self.state();
            if s.rate == rate {
                return;
            }
            s.rate = rate;
            s.rate_waiting = !s.settled;
            s.settled
        };
        if settled {
            let at = self.current_time();
            if let Some(p) = self.player() {
                p.seek(at, rate);
            }
        }
    }

    /// Why the video cannot play, if it cannot.
    pub fn error(&self) -> Option<String> {
        self.state().error.clone()
    }

    /// Whether the poster still shows in place of frames.
    pub fn started(&self) -> bool {
        self.state().started
    }

    /// What happened since the last call.
    pub fn take(&self) -> Vec<VideoEvent> {
        std::mem::take(&mut self.state().events)
    }

    /// Do what GStreamer's threads cannot do themselves: start a looping
    /// video over, and run a seek or a rate asked for before the video was
    /// ready.
    pub fn service(&self) {
        let (restart, seek, rate, play, halt, rerate) = {
            let mut s = self.state();
            let halt = std::mem::take(&mut s.halt) && s.paused;
            let seek = (s.seek_waiting && s.settled)
                .then(|| {
                    s.seek_waiting = false;
                    s.seek_to
                })
                .flatten();
            let restart = std::mem::take(&mut s.restart);
            // A seek carries the rate; a rate on its own goes out as a seek
            // to where playback is.
            let rerate = s.rate_waiting && s.settled;
            if rerate {
                s.rate_waiting = false;
            }
            (restart, seek, s.rate, !s.paused, halt, rerate)
        };
        let Some(player) = self.player() else {
            return;
        };
        if halt {
            let _ = player.pause();
        }
        if restart {
            player.seek(0.0, rate);
            if play {
                let _ = player.play();
            }
        } else if let Some(at) = seek {
            player.seek(at, rate);
        } else if rerate {
            player.seek(self.current_time(), rate);
        }
    }

    /// Hand the feed the frame on screen again.
    fn resend(self: &Arc<Self>) {
        let generation = self.state().generation;
        if let Some(p) = self.player() {
            let ear = Ear {
                media: Arc::downgrade(self),
                generation,
            };
            p.resend_last(&ear);
        }
    }

    fn take_frame(&self, generation: u64, frame: &RgbaFrame<'_>, preroll: bool) {
        if self.state().generation != generation {
            return;
        }
        self.feed.push(frame);
        let now = Instant::now();
        let mut s = self.state();
        if s.size.is_none() {
            s.size = Some((frame.width, frame.height));
        }
        let due = s
            .last_timeupdate
            .is_none_or(|t| now.duration_since(t) >= TIMEUPDATE_EVERY);
        if !preroll && !s.paused && s.seek_to.is_none() && due {
            s.last_timeupdate = Some(now);
            s.events.push(VideoEvent::TimeUpdate(f64::NAN));
            drop(s);
            self.wake();
        }
    }

    fn take_note(&self, generation: u64, note: Note) {
        {
            let mut s = self.state();
            if s.generation != generation {
                return;
            }
            match note {
                Note::Ended if s.looping => s.restart = true,
                Note::Ended => {
                    if !s.ended {
                        s.ended = true;
                        let end = s.duration.unwrap_or(s.last_time);
                        s.last_time = end;
                        s.events.push(VideoEvent::TimeUpdate(end));
                        if !s.paused {
                            s.paused = true;
                            s.events.push(VideoEvent::Pause);
                        }
                        s.halt = true;
                        s.events.push(VideoEvent::Ended);
                    }
                }
                // A failing pipeline reports from each element it fails
                // in; the video raises the first, once, as HTML's does.
                Note::Error(_) if s.error.is_some() => {}
                Note::Error(why) => {
                    s.error = Some(why.clone());
                    s.events.push(VideoEvent::Error(why));
                }
                Note::Settled => {
                    s.settled = true;
                    if !s.seek_waiting && s.seek_to.take().is_some() {
                        // A seek finished: the time moved.
                        s.events.push(VideoEvent::TimeUpdate(f64::NAN));
                    }
                    if !s.metadata_sent {
                        s.metadata_sent = true;
                        s.events.push(VideoEvent::LoadedMetadata(f64::NAN, 0, 0));
                    }
                }
                Note::DurationChanged => s.duration = None,
            }
        }
        self.wake();
    }

    /// Fill in what an event leaves to be read on the app's thread: the
    /// position for `timeupdate`, the duration and size for
    /// `loadedmetadata`. Querying the pipeline from GStreamer's own threads
    /// can deadlock it, so the notes carry placeholders.
    pub fn complete(&self, event: VideoEvent) -> VideoEvent {
        match event {
            VideoEvent::TimeUpdate(t) if t.is_nan() => VideoEvent::TimeUpdate(self.current_time()),
            VideoEvent::LoadedMetadata(..) => {
                let d = self.refresh_duration();
                let (w, h) = self.video_size();
                VideoEvent::LoadedMetadata(d, w, h)
            }
            other => other,
        }
    }

    /// Ask the pipeline for the duration when it is not known.
    pub fn refresh_duration(&self) -> f64 {
        if let Some(d) = self.state().duration {
            return d;
        }
        let d = self.player().and_then(|p| p.duration());
        self.state().duration = d;
        d.unwrap_or(0.0)
    }
}

/// Every element's playback, by id, for the script functions.
static REGISTRY: Mutex<Option<HashMap<String, Arc<Media>>>> = Mutex::new(None);

fn registry() -> MutexGuard<'static, Option<HashMap<String, Arc<Media>>>> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Name `media` by its id.
pub fn register(media: &Arc<Media>) {
    registry()
        .get_or_insert_with(HashMap::new)
        .insert(media.id.clone(), media.clone());
}

/// Forget `media`, unless another element took its id since.
pub fn unregister(media: &Arc<Media>) {
    if let Some(map) = registry().as_mut()
        && map.get(&media.id).is_some_and(|m| Arc::ptr_eq(m, media))
    {
        map.remove(&media.id);
    }
}

/// The playback of the element with `id`.
pub fn find(id: &str) -> Option<Arc<Media>> {
    registry().as_ref()?.get(id).cloned()
}
