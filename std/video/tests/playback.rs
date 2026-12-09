//! `<video>` end to end: a clip decoded by the platform's media framework,
//! its frames on the CPU and GPU renderers, seeking, the properties scripts
//! read and the events they hear.
//!
//! The clip, `tests/fixtures/colors.ogv`, is two seconds of Theora video at
//! 64 x 48 and ten frames a second with a quiet Vorbis tone: half a second
//! each of red, green, blue and white. It was made for these tests and is
//! dedicated to the public domain (CC0):
//!
//! ```sh
//! ffmpeg -f lavfi -i color=c=red:s=64x48:r=10:d=0.5 -f lavfi -i color=c=lime:s=64x48:r=10:d=0.5 \
//!   -f lavfi -i color=c=blue:s=64x48:r=10:d=0.5 -f lavfi -i color=c=white:s=64x48:r=10:d=0.5 \
//!   -f lavfi -i sine=frequency=440:sample_rate=22050:duration=2 \
//!   -filter_complex "[0:v][1:v][2:v][3:v]concat=n=4:v=1:a=0[v]" -map "[v]" -map 4:a \
//!   -c:v libtheora -q:v 6 -g 5 -c:a libvorbis -q:a 0 -ac 1 colors.ogv
//! ```
//!
//! Theora and Vorbis in Ogg decode with GStreamer's base plugins alone, which
//! is what CI installs on Linux. On a platform with no video backend the
//! element raises `error` saying so, and that is what these tests check
//! there.

use bevy_ecs::message::Messages;
use lumen_core::app::App;
use lumen_core::components::{
    Color, LumenAttributes, LumenClasses, LumenId, LumenTag, Transform, Visible,
};
use lumen_render_cpu::{CpuRenderer, CpuRendererPlugin};
use lumen_video::{VideoEvent, VideoMessage, VideoPlugin, media};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const W: u32 = 96;
const H: u32 = 72;

/// How long one step may take before a test gives up.
const PATIENCE: Duration = Duration::from_secs(30);

/// Videos are registered process-wide by id, so these run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn clip() -> String {
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/colors.ogv").to_string()
}

fn cpu_app() -> App {
    let mut app = App::new();
    app.add_plugin(CpuRendererPlugin::new(W, H));
    app.add_plugin(VideoPlugin { audio: false });
    let mut vp = lumen_core::window::primary_viewport_mut(&mut app.world);
    vp.size = glam::Vec2::new(W as f32, H as f32);
    vp.clear = Color::rgb(0.0, 0.0, 0.0);
    app
}

fn spawn_video(app: &mut App, id: &str, attrs: &[(&str, &str)]) -> bevy_ecs::entity::Entity {
    let mut a = LumenAttributes::default();
    for (k, v) in attrs {
        a.set(k, *v);
    }
    app.world
        .spawn((
            LumenTag(lumen_video::TAG.into()),
            LumenId(id.into()),
            a,
            Transform {
                absolute: glam::Vec2::ZERO,
                size: glam::Vec2::new(W as f32, H as f32),
                baseline_y: None,
            },
            Visible(true),
        ))
        .id()
}

fn read_back(app: &App) -> Vec<u8> {
    let target = lumen_core::window::primary_entity(&app.world).expect("a primary window");
    app.render_world
        .get_non_send::<CpuRenderer>()
        .expect("renderer")
        .read_rgba8(target)
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 3] {
    let i = ((y * W + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2]]
}

/// Whether `got` is close to `want`: Theora's colour conversion and the
/// scaler move a solid colour by a few steps.
fn near(got: [u8; 3], want: [u8; 3]) -> bool {
    got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 40)
}

fn events(app: &mut App, seen: &mut Vec<VideoEvent>) {
    seen.extend(
        app.world
            .resource_mut::<Messages<VideoMessage>>()
            .drain()
            .map(|m| m.event),
    );
}

/// Tick until `check` holds, up to [`PATIENCE`].
fn tick_until(
    app: &mut App,
    what: &str,
    seen: &mut Vec<VideoEvent>,
    mut check: impl FnMut(&mut App, &[VideoEvent]) -> bool,
) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        app.tick();
        events(app, seen);
        if check(app, seen) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}; events: {seen:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn has(seen: &[VideoEvent], f: impl Fn(&VideoEvent) -> bool) -> bool {
    seen.iter().any(f)
}

/// The colour at the centre of the frame on screen.
fn centre(app: &App) -> [u8; 3] {
    pixel(&read_back(app), W / 2, H / 2)
}

#[cfg(target_os = "linux")]
#[test]
fn a_clip_loads_seeks_and_draws_its_frames() {
    let _serial = serial();
    let mut app = cpu_app();
    let e = spawn_video(&mut app, "clip", &[("src", &clip())]);
    let mut seen = Vec::new();
    tick_until(&mut app, "loadedmetadata", &mut seen, |_, s| {
        has(s, |e| matches!(e, VideoEvent::LoadedMetadata(..)))
    });
    let meta = seen
        .iter()
        .find_map(|e| match e {
            VideoEvent::LoadedMetadata(d, w, h) => Some((*d, *w, *h)),
            _ => None,
        })
        .unwrap();
    assert!((meta.0 - 2.0).abs() < 0.05, "duration {meta:?}");
    assert_eq!((meta.1, meta.2), (64, 48));
    let m = media::find("clip").expect("registered by id");
    assert!(m.paused());
    assert_eq!(m.video_size(), (64, 48));
    assert!(
        app.world
            .get::<LumenClasses>(e)
            .unwrap()
            .has("video-paused"),
        "the state shows as a class"
    );
    // The first frame shows once loaded: red.
    tick_until(&mut app, "the first frame", &mut seen, |app, _| {
        near(centre(app), [255, 0, 0])
    });
    // Each seek lands on that quarter's colour, without playing.
    for (at, want) in [
        (0.75, [0, 255, 0]),
        (1.25, [0, 0, 255]),
        (1.75, [255, 255, 255]),
        (0.25, [255, 0, 0]),
    ] {
        m.set_current_time(at);
        assert_eq!(m.current_time(), at, "a seek in flight reads its target");
        tick_until(
            &mut app,
            &format!("the frame at {at}s"),
            &mut seen,
            |app, _| near(centre(app), want),
        );
        assert!(m.paused(), "seeking does not play");
    }
    // A seek past the end is held to the length.
    m.set_current_time(99.0);
    assert!((m.current_time() - 2.0).abs() < 0.05);
    app.world.despawn(e);
    app.tick();
    assert!(
        media::find("clip").is_none(),
        "a removed element's video goes"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn playback_raises_its_events_and_ends() {
    let _serial = serial();
    let mut app = cpu_app();
    let _e = spawn_video(&mut app, "events", &[("src", &clip()), ("autoplay", "")]);
    app.tick();
    let m = media::find("events").unwrap();
    m.set_playback_rate(4.0);
    assert_eq!(m.playback_rate(), 4.0);
    m.set_volume(3.0);
    assert_eq!(m.volume(), 1.0, "volume is held to 0..1");
    m.set_muted(true);
    assert!(m.muted());
    let mut seen = Vec::new();
    tick_until(&mut app, "ended", &mut seen, |_, s| {
        has(s, |e| *e == VideoEvent::Ended)
    });
    let play = seen
        .iter()
        .position(|e| *e == VideoEvent::Play)
        .expect("play");
    let pause = seen
        .iter()
        .rposition(|e| *e == VideoEvent::Pause)
        .expect("pause at the end");
    let ended = seen.iter().position(|e| *e == VideoEvent::Ended).unwrap();
    assert!(
        play < pause && pause < ended,
        "play, then pause and ended: {seen:?}"
    );
    let updates: Vec<f64> = seen
        .iter()
        .filter_map(|e| match e {
            VideoEvent::TimeUpdate(t) => Some(*t),
            _ => None,
        })
        .collect();
    assert!(!updates.is_empty(), "timeupdate fired");
    // Ten frames a second for two seconds is twenty frames; timeupdate is
    // held to a few a second, not one per frame.
    assert!(updates.len() < 20, "timeupdate is throttled: {updates:?}");
    assert!(m.ended());
    assert!(m.paused());
    assert!((m.current_time() - 2.0).abs() < 0.05);
    // A seek after the end lands and stays paused: the clip does not play
    // on to a second end.
    seen.clear();
    m.set_current_time(1.25);
    tick_until(&mut app, "the frame after the end", &mut seen, |app, _| {
        near(centre(app), [0, 0, 255])
    });
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_millis(600) {
        app.tick();
        events(&mut app, &mut seen);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!has(&seen, |e| *e == VideoEvent::Ended), "{seen:?}");
    assert!(m.paused() && !m.ended());
    assert!(near(centre(&app), [0, 0, 255]));
    // Playing again starts over.
    seen.clear();
    m.play();
    assert!(!m.ended());
    tick_until(&mut app, "the second play", &mut seen, |_, s| {
        has(s, |e| *e == VideoEvent::Play)
    });
    m.pause();
    tick_until(&mut app, "pause", &mut seen, |_, s| {
        has(s, |e| *e == VideoEvent::Pause)
    });
    assert!(m.current_time() < 1.9, "it started over");
}

#[cfg(target_os = "linux")]
#[test]
fn a_looping_video_does_not_end() {
    let _serial = serial();
    let mut app = cpu_app();
    let _e = spawn_video(
        &mut app,
        "looping",
        &[("src", &clip()), ("autoplay", ""), ("loop", "")],
    );
    app.tick();
    let m = media::find("looping").unwrap();
    m.set_playback_rate(8.0);
    let mut seen = Vec::new();
    let start = Instant::now();
    // At eight times speed the clip is a quarter of a second; a second of
    // playback goes round it several times.
    while start.elapsed() < Duration::from_millis(1200) {
        app.tick();
        events(&mut app, &mut seen);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!has(&seen, |e| *e == VideoEvent::Ended), "{seen:?}");
    assert!(!m.paused());
}

#[cfg(target_os = "linux")]
#[test]
fn a_hidden_video_plays_on_without_taking_frames() {
    let _serial = serial();
    let mut app = cpu_app();
    let e = spawn_video(&mut app, "hidden", &[("src", &clip()), ("autoplay", "")]);
    app.world.entity_mut(e).insert(Visible(false));
    app.tick();
    let m = media::find("hidden").unwrap();
    let mut seen = Vec::new();
    tick_until(&mut app, "playback", &mut seen, |_, _| {
        m.current_time() > 0.3
    });
    let before = m.feed.frame().map(|f| f.stamp);
    tick_until(&mut app, "more playback", &mut seen, |_, _| {
        m.current_time() > 0.8
    });
    assert_eq!(
        m.feed.frame().map(|f| f.stamp),
        before,
        "frames played out of sight are not taken"
    );
    assert!(has(&seen, |e| matches!(e, VideoEvent::TimeUpdate(_))));
    m.pause();
    m.set_current_time(1.25);
    // The seek's frame lands while the video is out of sight, and is
    // dropped.
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_millis(500) {
        app.tick();
        events(&mut app, &mut seen);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(m.feed.frame().map(|f| f.stamp), before);
    // Shown again, the frame it is on shows.
    app.world.entity_mut(e).insert(Visible(true));
    tick_until(&mut app, "the blue frame", &mut seen, |app, _| {
        near(centre(app), [0, 0, 255])
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_missing_file_raises_error() {
    let _serial = serial();
    let mut app = cpu_app();
    let e = spawn_video(&mut app, "missing", &[("src", "/no/such/clip.ogv")]);
    let mut seen = Vec::new();
    tick_until(&mut app, "error", &mut seen, |_, s| {
        has(s, |e| matches!(e, VideoEvent::Error(_)))
    });
    let m = media::find("missing").unwrap();
    assert!(m.error().unwrap().contains("/no/such/clip.ogv"));
    tick_until(&mut app, "the error class", &mut seen, |app, _| {
        app.world.get::<LumenClasses>(e).unwrap().has("video-error")
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_new_src_loads_the_new_video() {
    let _serial = serial();
    let mut app = cpu_app();
    let e = spawn_video(&mut app, "swap", &[("src", "/no/such/clip.ogv")]);
    let mut seen = Vec::new();
    tick_until(&mut app, "error", &mut seen, |_, s| {
        has(s, |e| matches!(e, VideoEvent::Error(_)))
    });
    app.world
        .get_mut::<LumenAttributes>(e)
        .unwrap()
        .set("src", clip());
    seen.clear();
    tick_until(&mut app, "the new video's metadata", &mut seen, |_, s| {
        has(s, |e| matches!(e, VideoEvent::LoadedMetadata(..)))
    });
    assert!(media::find("swap").unwrap().error().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn the_controls_play_mute_and_seek() {
    use lumen_core::input::{ClickEvent, PointerButton};
    let _serial = serial();
    let mut app = cpu_app();
    let e = spawn_video(
        &mut app,
        "controls",
        &[("src", &clip()), ("controls", "true")],
    );
    let mut seen = Vec::new();
    tick_until(&mut app, "loadedmetadata", &mut seen, |_, s| {
        has(s, |e| matches!(e, VideoEvent::LoadedMetadata(..)))
    });
    let parts = app
        .world
        .get::<lumen_video::Parts>(e)
        .expect("controls built")
        .clone();
    let m = media::find("controls").unwrap();
    let click = |app: &mut App, entity, x: f32| {
        app.world.write_message(ClickEvent {
            entity,
            position: glam::Vec2::new(x, 0.0),
            button: PointerButton::Primary,
            local: None,
        });
    };
    // Mute toggles the sound and the button's label.
    click(&mut app, parts.mute.unwrap(), 0.0);
    tick_until(&mut app, "muted", &mut seen, |app, _| {
        app.world.get::<LumenClasses>(e).unwrap().has("video-muted")
    });
    assert!(m.muted());
    tick_until(&mut app, "the unmute label", &mut seen, |app, _| {
        app.world
            .get::<lumen_core::components::TextContent>(parts.mute.unwrap())
            .is_some_and(|t| t.0 == "Unmute")
    });
    // A click three quarters along the track seeks to 1.5s: white.
    let fill = parts.fill.unwrap();
    let track = app
        .world
        .get::<bevy_ecs::hierarchy::ChildOf>(fill)
        .unwrap()
        .parent();
    app.world.entity_mut(track).insert(Transform {
        absolute: glam::Vec2::new(10.0, 0.0),
        size: glam::Vec2::new(40.0, 6.0),
        baseline_y: None,
    });
    click(&mut app, fill, 40.0);
    tick_until(&mut app, "the seek", &mut seen, |app, _| {
        near(centre(app), [255, 255, 255])
    });
    assert!(
        (m.current_time() - 1.5).abs() < 0.11,
        "{}",
        m.current_time()
    );
    // Play starts it; the button then reads Pause.
    click(&mut app, parts.play.unwrap(), 0.0);
    tick_until(&mut app, "play", &mut seen, |_, s| {
        has(s, |e| *e == VideoEvent::Play)
    });
    assert!(!m.paused());
    tick_until(&mut app, "the pause label", &mut seen, |app, _| {
        app.world
            .get::<lumen_core::components::TextContent>(parts.play.unwrap())
            .is_some_and(|t| t.0 == "Pause")
    });
    click(&mut app, parts.play.unwrap(), 0.0);
    tick_until(&mut app, "pause", &mut seen, |_, s| {
        has(s, |e| *e == VideoEvent::Pause)
    });
    assert!(m.paused());
}

/// A rate set before the video has loaded is the rate it plays at, not
/// only the rate it reports: the two-second clip at four times speed ends
/// in about half a second of playing.
#[cfg(target_os = "linux")]
#[test]
fn a_rate_set_before_loading_is_the_rate_it_plays_at() {
    let _serial = serial();
    let mut app = cpu_app();
    let _e = spawn_video(
        &mut app,
        "early-rate",
        &[("src", &clip()), ("autoplay", "")],
    );
    app.tick();
    let m = media::find("early-rate").unwrap();
    m.set_playback_rate(4.0);
    let mut seen = Vec::new();
    tick_until(&mut app, "play", &mut seen, |_, s| {
        has(s, |e| *e == VideoEvent::Play)
    });
    let started = Instant::now();
    tick_until(&mut app, "ended", &mut seen, |_, s| {
        has(s, |e| *e == VideoEvent::Ended)
    });
    let took = started.elapsed();
    assert!(
        took < Duration::from_millis(1400),
        "the clip played at normal speed: {took:?}"
    );
}

/// A new `src` on an `autoplay` video plays, as HTML's load does.
#[cfg(target_os = "linux")]
#[test]
fn autoplay_plays_a_new_src() {
    let _serial = serial();
    let mut app = cpu_app();
    let e = spawn_video(
        &mut app,
        "autoplay-swap",
        &[("src", "/no/such/clip.ogv"), ("autoplay", "")],
    );
    let mut seen = Vec::new();
    tick_until(&mut app, "error", &mut seen, |_, s| {
        has(s, |e| matches!(e, VideoEvent::Error(_)))
    });
    app.world
        .get_mut::<LumenAttributes>(e)
        .unwrap()
        .set("src", clip());
    seen.clear();
    tick_until(&mut app, "the new video playing", &mut seen, |_, s| {
        has(s, |e| *e == VideoEvent::Play)
    });
    assert!(!media::find("autoplay-swap").unwrap().paused());
}

/// The controls of a spawned `controls` video, once it has loaded.
#[cfg(target_os = "linux")]
fn loaded_with_controls(app: &mut App, id: &str) -> (bevy_ecs::entity::Entity, lumen_video::Parts) {
    let e = spawn_video(app, id, &[("src", &clip()), ("controls", "true")]);
    let mut seen = Vec::new();
    tick_until(app, "loadedmetadata", &mut seen, |_, s| {
        has(s, |e| matches!(e, VideoEvent::LoadedMetadata(..)))
    });
    let parts = app
        .world
        .get::<lumen_video::Parts>(e)
        .expect("controls built")
        .clone();
    (e, parts)
}

/// A pointer that moves while held on the play or mute button does not
/// toggle it once per move.
#[cfg(target_os = "linux")]
#[test]
fn a_drag_over_the_buttons_does_not_toggle_them() {
    use lumen_core::input::DragMoveEvent;
    let _serial = serial();
    let mut app = cpu_app();
    let (_e, parts) = loaded_with_controls(&mut app, "drag-buttons");
    let m = media::find("drag-buttons").unwrap();
    for button in [parts.play.unwrap(), parts.mute.unwrap()] {
        for x in 0..5 {
            app.world.write_message(DragMoveEvent {
                entity: button,
                position: glam::Vec2::new(x as f32, 0.0),
                delta: glam::Vec2::new(1.0, 0.0),
            });
            app.tick();
        }
    }
    let mut seen = Vec::new();
    for _ in 0..10 {
        app.tick();
        events(&mut app, &mut seen);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(m.paused(), "the drag played the video");
    assert!(!m.muted(), "the drag muted the video");
    assert!(!has(&seen, |e| *e == VideoEvent::Play), "{seen:?}");
}

/// A click on the seek bar inside a scrolled container seeks to where the
/// bar shows, not to where it sat before the scroll.
#[cfg(target_os = "linux")]
#[test]
fn the_seek_bar_follows_scrolling() {
    use lumen_core::input::{ClickEvent, PointerButton, ScrollOffset};
    let _serial = serial();
    let mut app = cpu_app();
    let (e, parts) = loaded_with_controls(&mut app, "scrolled-seek");
    let m = media::find("scrolled-seek").unwrap();
    let fill = parts.fill.unwrap();
    let track = app
        .world
        .get::<bevy_ecs::hierarchy::ChildOf>(fill)
        .unwrap()
        .parent();
    app.world.entity_mut(track).insert(Transform {
        absolute: glam::Vec2::new(10.0, 0.0),
        size: glam::Vec2::new(40.0, 6.0),
        baseline_y: None,
    });
    // The video's content scrolled 20 pixels left: the track shows from
    // x = -10, so x = 20 is three quarters along it.
    app.world
        .entity_mut(e)
        .insert(ScrollOffset(glam::Vec2::new(20.0, 0.0)));
    app.world.write_message(ClickEvent {
        entity: track,
        position: glam::Vec2::new(20.0, 0.0),
        button: PointerButton::Primary,
        local: None,
    });
    let mut seen = Vec::new();
    tick_until(&mut app, "the seek", &mut seen, |_, _| {
        m.current_time() > 0.0
    });
    assert!(
        (m.current_time() - 1.5).abs() < 0.11,
        "seeked to {}",
        m.current_time()
    );
}

/// `opacity` fades the frame, and `border-radius` rounds it, as they do an
/// image.
#[cfg(target_os = "linux")]
#[test]
fn opacity_and_border_radius_reach_the_frame() {
    use lumen_core::components::{Opacity, Visuals};
    let _serial = serial();
    let mut app = cpu_app();
    let e = spawn_video(&mut app, "faded", &[("src", &clip())]);
    app.world.entity_mut(e).insert((
        Opacity(0.5),
        Visuals {
            radius: 30.0,
            ..Visuals::default()
        },
    ));
    let mut seen = Vec::new();
    // Red at half strength over the black clear colour.
    tick_until(&mut app, "the faded first frame", &mut seen, |app, _| {
        near(centre(app), [128, 0, 0])
    });
    let corner = pixel(&read_back(&app), 1, 1);
    assert!(
        near(corner, [0, 0, 0]),
        "the corner outside the radius shows the frame: {corner:?}"
    );
}

/// A file that is not a video raises `error` once, however many of the
/// decoder's parts fail on it.
#[cfg(target_os = "linux")]
#[test]
fn a_file_that_is_not_a_video_raises_one_error() {
    let _serial = serial();
    let dir = std::env::temp_dir().join(format!("lumen-video-garbage-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("garbage.ogv");
    let noise: Vec<u8> = (0..20_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(&path, noise).unwrap();
    let mut app = cpu_app();
    let _e = spawn_video(
        &mut app,
        "garbage",
        &[("src", path.to_str().unwrap()), ("autoplay", "")],
    );
    let mut seen = Vec::new();
    tick_until(&mut app, "error", &mut seen, |_, s| {
        has(s, |e| matches!(e, VideoEvent::Error(_)))
    });
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_millis(500) {
        app.tick();
        events(&mut app, &mut seen);
        std::thread::sleep(Duration::from_millis(10));
    }
    let errors = seen
        .iter()
        .filter(|e| matches!(e, VideoEvent::Error(_)))
        .count();
    assert_eq!(errors, 1, "{seen:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the video raises reaches the script dispatch of the same tick: an
/// app that is otherwise idle does not tick again to deliver it.
#[cfg(target_os = "linux")]
#[test]
fn handler_calls_go_out_in_the_tick_that_raised_them() {
    use bevy_ecs::prelude::{IntoScheduleConfigs, ResMut, Resource};
    use lumen_core::plugin_events::{QueuedEvent, drain_plugin_events};
    use lumen_core::tick::TickStage;
    use lumen_script::{PluginEvent, ScriptSet};
    #[derive(Resource, Default)]
    struct Heard(Vec<String>);
    let _serial = serial();
    let mut app = cpu_app();
    app.world.init_resource::<Heard>();
    app.add_systems(
        TickStage::Systems,
        (|mut heard: ResMut<Heard>| {
            for queued in drain_plugin_events() {
                if let QueuedEvent::Value(v) = queued
                    && let Some(PluginEvent::Call { event, key, .. }) =
                        v.downcast_ref::<PluginEvent>()
                {
                    heard.0.push(format!("{event} {key}"));
                }
            }
        })
        .in_set(ScriptSet::Dispatch),
    );
    drain_plugin_events();
    let _e = spawn_video(&mut app, "same-tick", &[("src", "/no/such/clip.ogv")]);
    app.tick();
    assert!(
        app.world
            .resource::<Heard>()
            .0
            .iter()
            .any(|h| h == "on_video_error same-tick"),
        "{:?}",
        app.world.resource::<Heard>().0
    );
}

/// A platform with no video backend says so through the element.
#[cfg(not(target_os = "linux"))]
#[test]
fn an_unsupported_platform_raises_error() {
    let _serial = serial();
    let mut app = cpu_app();
    let _e = spawn_video(&mut app, "none", &[("src", &clip())]);
    let mut seen = Vec::new();
    tick_until(&mut app, "error", &mut seen, |_, s| {
        has(
            s,
            |e| matches!(e, VideoEvent::Error(m) if m.contains("not supported")),
        )
    });
}
