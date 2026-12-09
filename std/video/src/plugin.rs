//! The plugin: the `<video>` element, its systems, its controls, its events
//! and its script functions.
//!
//! Generic seams only. The tag registers on the shared tag registry, frames
//! reach the screen through a frame feed and the native-paint seam, the
//! functions register on the `ScriptFnRegistry`, the events travel on the
//! plugin-event bus, and the default look is a user-agent stylesheet.

use crate::controls::{self, Part, PartKind, Parts};
use crate::media::{self, Media, VideoEvent};
use crate::paint::{EXTENSION_ID, VideoPainter, extract_videos};
use crate::player::Audio;
use bevy_ecs::hierarchy::ChildOf;
use lumen_module::ModuleConfig;
use lumen_module::lumen_core::app::{App, EventLoopWaker, Plugin};
use lumen_module::lumen_core::components::{
    ImageComponent, LumenAttributes, LumenClasses, LumenId, LumenTag, StyleDirty,
};
use lumen_module::lumen_core::input::{
    ClickEvent, ClickSet, DragMoveEvent, ScrollOffset, ancestor_scroll,
};
use lumen_module::lumen_core::prelude::*;
use lumen_module::lumen_core::render_world::FrameDirty;
use lumen_module::lumen_paint::Fresh;
use lumen_module::lumen_script::{
    PluginEvent, ScriptFnAppExt, ScriptFnBody, ScriptSet, ScriptValue, push_plugin_event,
};
use std::collections::HashMap;
use std::sync::Arc;

/// The markup tag this module answers for.
pub const TAG: &str = "video";

/// The module's name, as an app declares it.
pub const NAME: &str = "lumen-video";

/// The web half's descriptor, which declares this module's functions.
pub const DESCRIPTOR: &str = include_str!("../web/lumen-addon.toml");

/// The default look: a black box with the controls across its foot. Every
/// value is a `--lumen-video-*` token, and every app stylesheet overrides
/// it.
pub const UA_CSS: &str = include_str!("../web/video.css");

/// The default size of a video before its own size is known, in logical
/// pixels: HTML's.
const DEFAULT_SIZE: (f32, f32) = (300.0, 150.0);

/// Plays video in `<video>` elements.
///
/// Ships as the bundled `lumen-video` runtime module (an app declares
/// `lumen-video = { bundled = true }` under `[dependencies]`), and works the
/// same added as an ordinary plugin.
#[derive(Clone, Copy, Debug)]
pub struct VideoPlugin {
    /// Whether videos play their sound on the system's output. A headless
    /// run never does.
    pub audio: bool,
}

impl Default for VideoPlugin {
    fn default() -> Self {
        Self { audio: true }
    }
}

impl VideoPlugin {
    /// Build from the module's `config` table: `audio` (`false` keeps every
    /// video silent).
    #[must_use]
    pub fn new(config: ModuleConfig) -> Self {
        Self {
            audio: config.bool("audio").unwrap_or(true),
        }
    }
}

/// A video's event, for Rust code that reads messages; scripts hear the
/// same events through their `on_video_*` handlers.
#[derive(bevy_ecs::message::Message, Clone, Debug, PartialEq)]
pub struct VideoMessage {
    /// The `<video>` element.
    pub entity: Entity,
    /// What happened.
    pub event: VideoEvent,
}

/// Where sound goes, decided once when the plugin is built.
#[derive(Resource, Clone, Copy)]
struct AudioOut(Audio);

/// System sets the module's systems run in.
#[derive(SystemSet, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VideoSet {
    /// New elements start loading; changed attributes apply.
    Adopt,
    /// Playback reports what happened; the controls follow.
    Sync,
}

impl Plugin for VideoPlugin {
    fn build(self, app: &mut App) {
        lumen_module::lumen_widget::register_widget_tag_owned(TAG);
        let audio = if self.audio && !app.is_headless() {
            Audio::Device
        } else {
            Audio::Silent
        };
        app.world.insert_resource(AudioOut(audio));
        app.add_ua_stylesheet(NAME, UA_CSS);
        message::<VideoMessage>(&mut app.world);
        message::<ClickEvent>(&mut app.world);
        message::<DragMoveEvent>(&mut app.world);
        match script_fns() {
            Ok(fns) => {
                app.add_script_fns(fns);
            }
            Err(e) => lumen_module::lumen_core::warn_line!("lumen-video: {e}"),
        }
        app.add_extract_fn(extract_videos);
        app.register_native_painter(EXTENSION_ID, VideoPainter);
        app.add_systems(
            TickStage::Systems,
            (adopt_videos, follow_attributes, release_videos)
                .chain()
                .in_set(VideoSet::Adopt)
                .before(ScriptSet::Dispatch)
                .before(ScriptSet::Ready),
        );
        app.add_systems(
            TickStage::Systems,
            (hear_controls, sync_videos)
                .chain()
                .in_set(VideoSet::Sync)
                .after(VideoSet::Adopt)
                .after(ClickSet::Producers)
                // The handler calls it raises go out this tick: an app
                // that is otherwise idle may not tick again.
                .before(ScriptSet::Dispatch)
                .before(ScriptSet::DomState),
        );
    }
}

/// Register message `T` unless something already did.
fn message<T: bevy_ecs::message::Message>(world: &mut World) {
    if !world.contains_resource::<bevy_ecs::message::Messages<T>>() {
        bevy_ecs::message::MessageRegistry::register_message::<T>(world);
    }
}

/// What the markup said, as last applied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Applied {
    src: String,
    looping: bool,
    muted: bool,
    controls: bool,
    poster: Option<String>,
}

/// A boolean attribute's value, read the way every Lumen boolean is.
fn on(value: &str) -> bool {
    matches!(value, "" | "true" | "yes" | "1")
}

impl Applied {
    fn read(attrs: Option<&LumenAttributes>) -> Self {
        let get = |n: &str| attrs.and_then(|a| a.get(n));
        let flag = |n: &str| get(n).is_some_and(on);
        Self {
            src: get("src").unwrap_or_default().to_string(),
            looping: flag("loop"),
            muted: flag("muted"),
            controls: flag("controls"),
            poster: get("poster").filter(|p| !p.is_empty()).map(str::to_string),
        }
    }
}

/// One `<video>` element: its playback, and what it last showed.
#[derive(Component, Clone)]
pub struct VideoElement {
    /// Its playback, shared with the script functions and the painter.
    pub media: Arc<Media>,
    applied: Applied,
    /// The state class the element carries, and whether it is muted.
    shown: (&'static str, bool),
}

impl VideoElement {
    /// Whether the poster shows in place of frames.
    pub fn poster_shows(&self) -> bool {
        self.applied.poster.is_some() && !self.media.started()
    }
}

/// The URI GStreamer opens for `src`, or why there is none.
fn uri_of(src: &str) -> Result<String, String> {
    if src.is_empty() {
        return Err("the <video> has no src".into());
    }
    if src.starts_with("lumen://") {
        return Err(format!(
            "{src} is inside the app's packed assets, which a video cannot play from yet; \
             ship the file beside the app"
        ));
    }
    if let Some((scheme, _)) = src.split_once("://")
        && scheme.len() > 1
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        return Ok(src.to_string());
    }
    let path = lumen_module::lumen_core::app_paths::resolve(src);
    if !path.is_file() {
        return Err(format!("the video file {} was not found", path.display()));
    }
    let gst = crate::gst::get()?;
    gst.file_uri(&path)
        .ok_or_else(|| format!("{} cannot be opened as a video", path.display()))
}

/// Elements that appeared this tick.
type NewElements<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static LumenTag,
        Option<&'static LumenId>,
        Option<&'static LumenAttributes>,
    ),
    Added<LumenTag>,
>;

/// Video elements whose attributes changed.
type ChangedAttributes<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static mut VideoElement,
        Option<&'static LumenAttributes>,
    ),
    Changed<LumenAttributes>,
>;

/// Start loading each `<video>` that appeared.
fn adopt_videos(
    mut commands: Commands,
    new: NewElements,
    audio: Res<AudioOut>,
    mut unnamed: Local<u64>,
) {
    for (entity, tag, id, attrs) in &new {
        if &*tag.0 != TAG {
            continue;
        }
        let id = match id {
            Some(id) if !id.0.is_empty() => id.0.clone(),
            _ => {
                *unnamed += 1;
                format!("video-{}", *unnamed)
            }
        };
        let applied = Applied::read(attrs);
        let media = Media::new(id);
        media::register(&media);
        media.set_loop(applied.looping);
        media.set_muted(applied.muted);
        let autoplay = attrs.and_then(|a| a.get("autoplay")).is_some_and(on);
        if !applied.src.is_empty() {
            media.load(uri_of(&applied.src), audio.0);
            if autoplay {
                media.play();
            }
        }
        commands.entity(entity).insert((
            VideoElement {
                media: media.clone(),
                applied: applied.clone(),
                shown: ("", false),
            },
            // A replaced element: until its own size is known, it is
            // HTML's default.
            ImageComponent {
                source: format!("<{TAG}>"),
                natural_size: Some(glam::Vec2::new(DEFAULT_SIZE.0, DEFAULT_SIZE.1)),
            },
        ));
        commands.queue(move |world: &mut World| {
            controls::build(world, entity, applied.controls, applied.poster.as_deref());
        });
    }
}

/// Apply attributes a script changed: a new `src` loads, `loop`, `muted`,
/// `controls` and `poster` take effect.
fn follow_attributes(mut commands: Commands, mut changed: ChangedAttributes, audio: Res<AudioOut>) {
    for (entity, mut element, attrs) in &mut changed {
        let now = Applied::read(attrs);
        if now == element.applied {
            continue;
        }
        let was = std::mem::replace(&mut element.applied, now.clone());
        let media = &element.media;
        if now.looping != was.looping {
            media.set_loop(now.looping);
        }
        if now.muted != was.muted {
            media.set_muted(now.muted);
        }
        if now.src != was.src {
            if now.src.is_empty() {
                media.unload();
            } else {
                media.load(uri_of(&now.src), audio.0);
                // HTML's load runs the autoplay check again for the new
                // source.
                if attrs.and_then(|a| a.get("autoplay")).is_some_and(on) {
                    media.play();
                }
            }
        }
        if now.controls != was.controls || now.poster != was.poster {
            commands.queue(move |world: &mut World| {
                controls::build(world, entity, now.controls, now.poster.as_deref());
            });
        }
    }
}

/// Stop the playback of each element that went away.
fn release_videos(
    mut gone: RemovedComponents<VideoElement>,
    mut adopted: Local<HashMap<Entity, Arc<Media>>>,
    added: Query<(Entity, &VideoElement), Added<VideoElement>>,
) {
    for (entity, element) in &added {
        adopted.insert(entity, element.media.clone());
    }
    for entity in gone.read() {
        if let Some(media) = adopted.remove(&entity) {
            media.unload();
            media::unregister(&media);
        }
    }
}

/// The state class for where playback stands.
fn state_class(media: &Media) -> &'static str {
    if media.error().is_some() {
        "video-error"
    } else if media.ended() {
        "video-ended"
    } else if media.paused() {
        "video-paused"
    } else {
        "video-playing"
    }
}

/// Raise what happened, keep the classes and the controls current, and put
/// new frames up.
fn sync_videos(
    mut commands: Commands,
    mut elements: Query<(Entity, &mut VideoElement, Option<&Parts>)>,
    mut frame_dirty: Option<ResMut<FrameDirty>>,
    waker: Option<Res<EventLoopWaker>>,
    mut out: MessageWriter<VideoMessage>,
    loads: Option<Res<lumen_module::lumen_core::tick::LoadsPending>>,
) {
    for (entity, mut element, parts) in &mut elements {
        let media = element.media.clone();
        if !media.has_waker()
            && let Some(waker) = waker.as_deref()
        {
            let waker = waker.clone();
            media.set_waker(Arc::new(move || waker.wake()));
        }
        media.service();
        let events = media.take();
        let had_events = !events.is_empty();
        let poster_before = element.poster_shows();
        for event in events {
            let event = media.complete(event);
            if let VideoEvent::LoadedMetadata(_, w, h) = event
                && w > 0
                && h > 0
            {
                commands.entity(entity).insert(ImageComponent {
                    source: format!("<{TAG}>"),
                    natural_size: Some(glam::Vec2::new(w as f32, h as f32)),
                });
            }
            if let VideoEvent::Error(why) = &event {
                lumen_module::lumen_core::warn_line!(
                    "lumen-video: <video id=\"{}\">: {why}",
                    media.id
                );
            }
            raise(&media.id, &event);
            out.write(VideoMessage { entity, event });
        }
        let shown = (state_class(&media), media.muted());
        let state_moved = shown != element.shown;
        if state_moved {
            element.shown = shown;
            commands.queue(move |world: &mut World| reflect_state(world, entity, shown));
        }
        if let Some(fresh) = media.feed.take_fresh()
            && let Some(fd) = frame_dirty.as_deref_mut()
        {
            match fresh {
                Fresh::Present => fd.present = true,
                Fresh::Extract => fd.dirty = true,
            }
        }
        if (had_events || poster_before != element.poster_shows())
            && let Some(fd) = frame_dirty.as_deref_mut()
        {
            fd.dirty = true;
        }
        // Loading until the first frame or an error: a headless run that
        // waits for loads holds its frame until the video shows.
        if !element.applied.src.is_empty()
            && media.error().is_none()
            && media.video_size() == (0, 0)
            && let Some(loads) = loads.as_deref()
        {
            loads.request();
        }
        if let Some(parts) = parts
            && (had_events || state_moved)
        {
            controls::update(&mut commands, parts, &media);
        }
    }
}

/// Put `class` on the element, in place of the state class it had, with
/// `video-muted` beside it while the sound is off.
fn reflect_state(world: &mut World, entity: Entity, (class, muted): (&'static str, bool)) {
    let Ok(mut e) = world.get_entity_mut(entity) else {
        return;
    };
    let mut classes = e.take::<LumenClasses>().unwrap_or_default();
    classes.0.retain(|c| {
        !matches!(
            &**c,
            "video-playing" | "video-paused" | "video-ended" | "video-error" | "video-muted"
        )
    });
    classes.0.push(class.into());
    if muted {
        classes.0.push("video-muted".into());
    }
    e.insert((classes, StyleDirty));
}

/// Call the script's handler for `event`.
fn raise(id: &str, event: &VideoEvent) {
    let args = match event {
        VideoEvent::TimeUpdate(t) => vec![ScriptValue::F64(*t)],
        VideoEvent::LoadedMetadata(d, w, h) => vec![
            ScriptValue::F64(*d),
            ScriptValue::I64(i64::from(*w)),
            ScriptValue::I64(i64::from(*h)),
        ],
        VideoEvent::Error(why) => vec![ScriptValue::Str(why.clone())],
        VideoEvent::Play | VideoEvent::Pause | VideoEvent::Ended => Vec::new(),
    };
    let handler = event.handler().to_string();
    push_plugin_event(PluginEvent::Call {
        event: handler.clone(),
        key: id.to_string(),
        fallback: handler,
        args,
    });
}

/// Answer the controls: the play button, the mute button, and the seek bar.
///
/// A click presses a button or seeks; a drag only scrubs the seek bar. The
/// buttons ignore the pointer moving while it is held on them, as a
/// browser's do, so a hand that shifts mid-press does not toggle them once
/// per move.
fn hear_controls(
    mut clicks: MessageReader<ClickEvent>,
    mut drags: MessageReader<DragMoveEvent>,
    parts: Query<&Part>,
    videos: Query<&VideoElement>,
    transforms: Query<&lumen_module::lumen_core::components::Transform>,
    parents: Query<&ChildOf>,
    scrolls: Query<&ScrollOffset>,
) {
    let mut hits: Vec<(Entity, glam::Vec2, Option<glam::Vec2>, bool)> = clicks
        .read()
        .map(|c| (c.entity, c.position, c.local, false))
        .collect();
    hits.extend(drags.read().map(|d| (d.entity, d.position, None, true)));
    for (target, position, local, dragged) in hits {
        let Ok(part) = parts.get(target) else {
            continue;
        };
        let Ok(video) = videos.get(part.video) else {
            continue;
        };
        let media = &video.media;
        match part.kind {
            PartKind::Play if !dragged => {
                if media.paused() {
                    media.play();
                } else {
                    media.pause();
                }
            }
            PartKind::Mute if !dragged => media.set_muted(!media.muted()),
            PartKind::Play | PartKind::Mute => {}
            PartKind::Seek => {
                let track = part.track.unwrap_or(target);
                let Ok(placed) = transforms.get(track) else {
                    continue;
                };
                // The track's box where it shows: its laid-out place moved
                // by every scrolled ancestor, as the hit test sees it.
                let left = placed.absolute.x - ancestor_scroll(track, &parents, &scrolls).x;
                let x = match local {
                    Some(l) if track == target => l.x,
                    _ => position.x - left,
                };
                let fraction = (x / placed.size.x.max(1.0)).clamp(0.0, 1.0);
                media.set_current_time(f64::from(fraction) * media.refresh_duration());
            }
        }
    }
}

/// The `video` namespace, with the signatures the web half declares.
fn script_fns() -> Result<Vec<lumen_module::lumen_script::ScriptFn>, String> {
    fn with<T>(
        cx: &lumen_module::lumen_script::ScriptFnCx<'_>,
        f: impl FnOnce(&Media) -> T,
    ) -> Option<T> {
        media::find(&cx.str_arg(0)).map(|m| f(&m))
    }
    let float = |f: fn(&Media) -> f64| -> ScriptFnBody {
        Arc::new(move |cx| Ok(ScriptValue::F64(with(cx, f).unwrap_or(0.0))))
    };
    let set_float = |f: fn(&Media, f64)| -> ScriptFnBody {
        Arc::new(move |cx| {
            let v = cx.float_arg(1);
            with(cx, |m| f(m, v));
            Ok(ScriptValue::Unit)
        })
    };
    let flag = |f: fn(&Media) -> bool, none: bool| -> ScriptFnBody {
        Arc::new(move |cx| Ok(ScriptValue::Bool(with(cx, f).unwrap_or(none))))
    };
    let act = |f: fn(&Media)| -> ScriptFnBody {
        Arc::new(move |cx| {
            with(cx, f);
            Ok(ScriptValue::Unit)
        })
    };
    let bodies: Vec<(String, ScriptFnBody)> = vec![
        ("play".into(), act(Media::play)),
        ("pause".into(), act(Media::pause)),
        ("paused".into(), flag(Media::paused, true)),
        ("ended".into(), flag(Media::ended, false)),
        ("current_time".into(), float(Media::current_time)),
        (
            "set_current_time".into(),
            set_float(Media::set_current_time),
        ),
        ("duration".into(), float(Media::refresh_duration)),
        ("volume".into(), float(Media::volume)),
        ("set_volume".into(), set_float(Media::set_volume)),
        ("muted".into(), flag(Media::muted, false)),
        (
            "set_muted".into(),
            Arc::new(|cx| {
                let v = cx.bool_arg(1);
                with(cx, |m| m.set_muted(v));
                Ok(ScriptValue::Unit)
            }),
        ),
        ("playback_rate".into(), float(Media::playback_rate)),
        (
            "set_playback_rate".into(),
            set_float(Media::set_playback_rate),
        ),
        (
            "video_width".into(),
            Arc::new(|cx| {
                Ok(ScriptValue::I64(
                    with(cx, |m| i64::from(m.video_size().0)).unwrap_or(0),
                ))
            }),
        ),
        (
            "video_height".into(),
            Arc::new(|cx| {
                Ok(ScriptValue::I64(
                    with(cx, |m| i64::from(m.video_size().1)).unwrap_or(0),
                ))
            }),
        ),
        (
            "error".into(),
            Arc::new(|cx| {
                Ok(ScriptValue::Str(
                    with(cx, Media::error).flatten().unwrap_or_default(),
                ))
            }),
        ),
    ];
    lumen_module::web_half_fns(NAME, DESCRIPTOR, bodies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_module::lumen_script::ScriptNs;

    /// One surface on every target: the desktop half registers exactly the
    /// functions the web half declares, with the same signatures.
    #[test]
    fn the_desktop_functions_are_the_web_half_s() {
        let addon =
            lumen_module::describe_web_half(NAME, DESCRIPTOR).expect("the descriptor reads");
        let fns = script_fns().expect("every function has a body");
        assert_eq!(fns.len(), addon.functions.len());
        for (native, declared) in fns.iter().zip(&addon.functions) {
            assert_eq!(native.name, declared.name);
            assert_eq!(native.ns, ScriptNs::Named(addon.namespace.clone()));
        }
        assert_eq!(addon.elements.len(), 1);
        assert_eq!(addon.elements[0].tag, TAG);
        assert_eq!(addon.elements[0].html, "video");
    }

    /// A video no element answers for reads as empty, and calls on it do
    /// nothing.
    #[test]
    fn calls_on_an_unknown_video_answer_empty() {
        let fns = script_fns().unwrap();
        let call = |name: &str, args: &[ScriptValue]| {
            let f = fns.iter().find(|f| f.name == name).unwrap();
            let mut out = Vec::new();
            (f.body)(&mut lumen_module::lumen_script::ScriptFnCx::new(
                args, &mut out,
            ))
            .unwrap()
        };
        let none = ScriptValue::Str("no-such-video".into());
        let one = std::slice::from_ref(&none);
        assert_eq!(call("paused", one), ScriptValue::Bool(true));
        assert_eq!(call("ended", one), ScriptValue::Bool(false));
        assert_eq!(call("current_time", one), ScriptValue::F64(0.0));
        assert_eq!(call("duration", one), ScriptValue::F64(0.0));
        assert_eq!(call("video_width", one), ScriptValue::I64(0));
        assert_eq!(call("error", one), ScriptValue::Str(String::new()));
        assert_eq!(call("play", one), ScriptValue::Unit);
        assert_eq!(
            call("set_volume", &[none.clone(), ScriptValue::F64(0.5)]),
            ScriptValue::Unit
        );
        assert_eq!(
            call("set_muted", &[none, ScriptValue::Bool(true)]),
            ScriptValue::Unit
        );
    }

    /// `src` resolves the way HTML's does: URLs as written, paths against the
    /// app, and a missing file is an error naming it.
    #[test]
    fn sources_resolve_or_say_why_not() {
        assert_eq!(
            uri_of("https://example.com/a.webm").as_deref(),
            Ok("https://example.com/a.webm")
        );
        assert!(uri_of("").unwrap_err().contains("no src"));
        assert!(
            uri_of("lumen://app/a.webm")
                .unwrap_err()
                .contains("packed assets")
        );
        assert!(
            uri_of("/no/such/dir/clip.ogv")
                .unwrap_err()
                .contains("/no/such/dir/clip.ogv")
        );
    }

    /// The control bar clips what does not fit, so a narrow video keeps
    /// its controls inside its box.
    #[test]
    fn the_control_bar_clips_to_the_video() {
        let start = UA_CSS.find(".video-controls {").expect("the bar's rule");
        let rule = &UA_CSS[start..start + UA_CSS[start..].find('}').unwrap()];
        assert!(rule.contains("overflow: hidden;"), "{rule}");
    }

    /// Boolean attributes are on when written, off when absent or `false`.
    #[test]
    fn attributes_read_like_html_booleans() {
        let mut attrs = LumenAttributes::default();
        attrs.set("src", "a.ogv");
        attrs.set("loop", "");
        attrs.set("muted", "false");
        attrs.set("controls", "maybe");
        attrs.set("poster", "p.png");
        let a = Applied::read(Some(&attrs));
        assert_eq!(a.src, "a.ogv");
        assert!(a.looping);
        assert!(!a.muted);
        assert!(!a.controls);
        assert_eq!(a.poster.as_deref(), Some("p.png"));
        assert_eq!(Applied::read(None), Applied::default());
    }
}
