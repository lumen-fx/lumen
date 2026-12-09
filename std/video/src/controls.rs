//! The parts a `<video>` draws for itself: the poster, and the controls a
//! `controls` attribute asks for.
//!
//! Each part is an ordinary element (a button, a row, a label, an image)
//! built inside the video and kept out of the document scripts walk, so the
//! app's stylesheet themes it by class like anything else. The user-agent
//! stylesheet in `web/video.css` gives the defaults, every value a
//! `--lumen-video-*` token.
//!
//! | Class | Part |
//! | --- | --- |
//! | `video-poster` | The poster image, until playback or a seek starts. |
//! | `video-controls` | The bar across the foot of the video. |
//! | `video-play` | The play / pause button. |
//! | `video-seek` | The seek track; a click or a drag on it seeks. |
//! | `video-seek-fill` | The played part of the track. |
//! | `video-time` | The position and the length, `m:ss / m:ss`. |
//! | `video-mute` | The mute button. |

use crate::media::Media;
use bevy_ecs::hierarchy::Children;
use lumen_module::lumen_core::components::{
    DomHidden, InlineStyle, LumenClasses, StyleDirty, TextContent,
};
use lumen_module::lumen_core::prelude::*;
use lumen_module::lumen_ir::layout_ir::{Attributes, Element};
use lumen_module::lumen_scene::spawn::{Placeholders, spawn_subtree};

/// Which part an element is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartKind {
    /// The play / pause button.
    Play,
    /// The mute button.
    Mute,
    /// The seek track or its fill.
    Seek,
}

/// Marks an element one of a video's controls.
#[derive(Component, Clone, Copy, Debug)]
pub struct Part {
    /// The video it controls.
    pub video: Entity,
    /// Which part it is.
    pub kind: PartKind,
    /// For the seek bar's fill, the track it sits in.
    pub track: Option<Entity>,
}

/// A video's parts, on the video's entity.
#[derive(Component, Clone, Debug, Default)]
pub struct Parts {
    /// The poster image.
    pub poster: Option<Entity>,
    /// The controls bar.
    pub bar: Option<Entity>,
    /// The play button.
    pub play: Option<Entity>,
    /// The mute button.
    pub mute: Option<Entity>,
    /// The seek bar's fill.
    pub fill: Option<Entity>,
    /// The time label.
    pub time: Option<Entity>,
}

/// A label for a control, translated when the app's catalogue has the key.
fn text(key: &str, fallback: &str) -> String {
    lumen_module::lumen_core::i18n::try_translate(key).unwrap_or_else(|| fallback.to_string())
}

fn element(tag: &str, class: &str) -> Element {
    Element {
        tag: tag.to_string(),
        attrs: Box::new(Attributes {
            classes: vec![class.to_string()],
            ..Attributes::default()
        }),
        ..Element::default()
    }
}

fn with_text(mut el: Element, value: String) -> Element {
    el.attrs.text = Some(value);
    el
}

/// `secs` as `m:ss`, or `h:mm:ss` from an hour on.
pub fn clock(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.floor() as u64
    } else {
        0
    };
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn subtree(world: &World, root: Entity) -> Vec<Entity> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(e) = stack.pop() {
        out.push(e);
        if let Some(kids) = world.get::<Children>(e) {
            stack.extend(kids.iter());
        }
    }
    out
}

fn has_class(world: &World, e: Entity, class: &str) -> bool {
    world
        .get::<LumenClasses>(e)
        .is_some_and(|l| l.0.iter().any(|c| &**c == class))
}

/// Build `video`'s poster and controls afresh, replacing the ones it had.
pub fn build(world: &mut World, video: Entity, controls: bool, poster: Option<&str>) {
    if world.get_entity(video).is_err() {
        return;
    }
    if let Some(old) = world.get::<Parts>(video).cloned() {
        for e in [old.poster, old.bar].into_iter().flatten() {
            if let Ok(e) = world.get_entity_mut(e) {
                e.despawn();
            }
        }
    }
    let mut parts = Parts::default();
    if let Some(src) = poster {
        let mut img = element("image", "video-poster");
        img.attrs.src = Some(src.to_string());
        let e = spawn_subtree(world, &img, Some(video), Placeholders::Resolved);
        world.entity_mut(e).insert((DomHidden, StyleDirty));
        parts.poster = Some(e);
    }
    if controls {
        let mut track = element("row", "video-seek");
        track.children = vec![element("div", "video-seek-fill")];
        let mut bar = element("row", "video-controls");
        bar.children = vec![
            with_text(
                element("button", "video-play"),
                text("lumen-video-play", "Play"),
            ),
            track,
            with_text(
                element("label", "video-time"),
                clock(0.0) + " / " + &clock(0.0),
            ),
            with_text(
                element("button", "video-mute"),
                text("lumen-video-mute", "Mute"),
            ),
        ];
        let root = spawn_subtree(world, &bar, Some(video), Placeholders::Resolved);
        parts.bar = Some(root);
        let mut track_e = None;
        let all = subtree(world, root);
        for &e in &all {
            if has_class(world, e, "video-seek") {
                track_e = Some(e);
            }
        }
        for e in all {
            let kind = if has_class(world, e, "video-play") {
                parts.play = Some(e);
                Some(PartKind::Play)
            } else if has_class(world, e, "video-mute") {
                parts.mute = Some(e);
                Some(PartKind::Mute)
            } else if has_class(world, e, "video-seek") {
                Some(PartKind::Seek)
            } else if has_class(world, e, "video-seek-fill") {
                parts.fill = Some(e);
                Some(PartKind::Seek)
            } else {
                if has_class(world, e, "video-time") {
                    parts.time = Some(e);
                }
                None
            };
            let mut ent = world.entity_mut(e);
            ent.insert((DomHidden, StyleDirty));
            if let Some(kind) = kind {
                ent.insert(Part {
                    video,
                    kind,
                    track: track_e,
                });
            }
        }
    }
    world.entity_mut(video).insert(parts.clone());
    let media = world
        .get::<crate::plugin::VideoElement>(video)
        .map(|v| v.media.clone());
    if let Some(media) = media {
        apply(world, &parts, &Shown::of(&media));
    }
}

/// What the controls show.
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    playing: bool,
    muted: bool,
    time: String,
    fill: String,
    poster: bool,
}

impl Shown {
    fn of(media: &Media) -> Self {
        let at = media.current_time();
        let d = media.refresh_duration();
        let fill = if d > 0.0 {
            (at / d).clamp(0.0, 1.0) * 100.0
        } else {
            0.0
        };
        Self {
            playing: !media.paused(),
            muted: media.muted(),
            time: format!("{} / {}", clock(at), clock(d)),
            fill: format!("{fill:.1}%"),
            poster: !media.started(),
        }
    }
}

/// Bring `parts` up to date with `media`.
pub fn update(commands: &mut Commands, parts: &Parts, media: &Media) {
    let shown = Shown::of(media);
    let parts = parts.clone();
    commands.queue(move |world: &mut World| apply(world, &parts, &shown));
}

fn set_text(world: &mut World, e: Option<Entity>, value: String) {
    if let Some(e) = e
        && world.get::<TextContent>(e).is_none_or(|t| t.0 != value)
        && let Ok(mut ent) = world.get_entity_mut(e)
    {
        ent.insert(TextContent(value));
    }
}

fn apply(world: &mut World, parts: &Parts, shown: &Shown) {
    let play = if shown.playing {
        text("lumen-video-pause", "Pause")
    } else {
        text("lumen-video-play", "Play")
    };
    set_text(world, parts.play, play);
    let mute = if shown.muted {
        text("lumen-video-unmute", "Unmute")
    } else {
        text("lumen-video-mute", "Mute")
    };
    set_text(world, parts.mute, mute);
    set_text(world, parts.time, shown.time.clone());
    if let Some(fill) = parts.fill
        && let Ok(mut e) = world.get_entity_mut(fill)
    {
        let mut style = e.take::<InlineStyle>().unwrap_or_default();
        style.set("width", shown.fill.clone());
        e.insert((style, StyleDirty));
    }
    if let Some(poster) = parts.poster
        && let Ok(mut e) = world.get_entity_mut(poster)
    {
        let mut style = e.take::<InlineStyle>().unwrap_or_default();
        if shown.poster {
            let _ = style.remove("display");
        } else {
            style.set("display", "none");
        }
        e.insert((style, StyleDirty));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_read_like_a_player_s() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(9.9), "0:09");
        assert_eq!(clock(75.0), "1:15");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(clock(f64::NAN), "0:00");
        assert_eq!(clock(-3.0), "0:00");
    }
}
