//! `<video>` on the GPU renderer: frames go up as a texture the renderer
//! shows in place, and a seek shows on screen. Skips itself, saying why, on a
//! machine with no GPU adapter, like every GPU suite in the tree; a software
//! adapter (lavapipe) runs it.

#![cfg(target_os = "linux")]

use lumen_core::app::App;
use lumen_core::components::{Color, LumenAttributes, LumenId, LumenTag, Transform, Visible};
use lumen_render_wgpu::{WgpuRenderer, WgpuRendererPlugin};
use lumen_video::{VideoPlugin, media};
use std::time::{Duration, Instant};

const W: u32 = 96;
const H: u32 = 72;
const PATIENCE: Duration = Duration::from_secs(60);

fn read_back(app: &App) -> Vec<u8> {
    app.render_world
        .get_non_send::<WgpuRenderer>()
        .expect("renderer")
        .read_rgba8(lumen_core::window::primary_entity(&app.world).expect("a primary window"))
        .expect("readback")
}

fn centre(app: &App) -> [u8; 3] {
    let p = read_back(app);
    let i = (((H / 2) * W + W / 2) * 4) as usize;
    [p[i], p[i + 1], p[i + 2]]
}

fn near(got: [u8; 3], want: [u8; 3]) -> bool {
    got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 40)
}

fn tick_until(app: &mut App, what: &str, mut check: impl FnMut(&mut App) -> bool) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        app.tick();
        if check(app) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn frames_reach_the_screen_as_a_texture() {
    if let Err(why) = WgpuRenderer::new_offscreen(bevy_ecs::entity::Entity::PLACEHOLDER, 4, 4) {
        eprintln!("skipping: no GPU adapter: {why}");
        return;
    }
    let mut app = App::new();
    app.add_plugin(WgpuRendererPlugin::new(W, H));
    app.add_plugin(VideoPlugin { audio: false });
    {
        let mut vp = lumen_core::window::primary_viewport_mut(&mut app.world);
        vp.size = glam::Vec2::new(W as f32, H as f32);
        vp.clear = Color::rgb(0.0, 0.0, 0.0);
    }
    let mut attrs = LumenAttributes::default();
    attrs.set(
        "src",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/colors.ogv"),
    );
    app.world.spawn((
        LumenTag(lumen_video::TAG.into()),
        LumenId("gpu".into()),
        attrs,
        Transform {
            absolute: glam::Vec2::ZERO,
            size: glam::Vec2::new(W as f32, H as f32),
            baseline_y: None,
        },
        Visible(true),
    ));
    tick_until(&mut app, "the first frame", |app| {
        near(centre(app), [255, 0, 0])
    });
    let m = media::find("gpu").expect("registered");
    // The first frame can land before the renderer's uploader reaches the
    // feed; every frame after it goes to the GPU.
    m.set_current_time(1.25);
    tick_until(&mut app, "the blue frame", |app| {
        near(centre(app), [0, 0, 255])
    });
    assert!(
        m.feed.frame().unwrap().on_gpu,
        "the frame went up as a texture"
    );
    assert!(
        m.feed.pixels().is_none(),
        "a frame on the GPU keeps no pixels"
    );
    m.set_current_time(1.75);
    tick_until(&mut app, "the white frame", |app| {
        near(centre(app), [255, 255, 255])
    });
}
