// Boots a real app through `build_headless_app` / `RunOptions`, which lumenc
// only exposes under the `dev-run` feature.
#![cfg(feature = "dev-run")]

//! CSS `zoom` on the root scales the whole UI inside a window that keeps its
//! size: layout solves against the window divided by the zoom, paint draws
//! at the window's ratio times it, `@media` still sees the unzoomed width,
//! and a pointer converted from the window's pixels lands on the element
//! painted there. Runs on the CPU renderer.

use bevy_ecs::entity::Entity;
use bevy_ecs::message::Messages;
use glam::Vec2;
use lumen_core::components::{LumenClasses, Transform};
use lumen_core::input::{
    ClickEvent, Hovered, PointerButton, PointerMoved, PointerPressed, PointerReleased, PointerState,
};
use lumen_core::prelude::{App, Color, LumenId};
use lumen_core::window::{WindowViewport, primary_entity, primary_viewport, primary_viewport_mut};
use lumen_render_cpu::{CpuRenderer, CpuRendererPlugin};
use lumenc::{RunOptions, build_headless_app};

const W: u32 = 200;
const H: u32 = 100;

const MARKUP: &str = r#"<root>
  <row id="bar">
    <tile id="a"/>
    <tile id="b"/>
  </row>
</root>"#;

const CSS: &str = r#"
root { padding: 0; align: start; }
#bar { gap: 0; align: start; }
#a, #b { width: 40px; height: 20px; }
#a { bg: #ff0000; }
#b { bg: #0000ff; }
:root.big { zoom: 2; }
:root.half { zoom: 50%; }
:root.slow { transition: zoom 400ms linear; }
@media (min-width: 150px) { #b { bg: #00ff00; } }
"#;

fn boot(tag: &str) -> App {
    let dir = std::env::temp_dir().join(format!("lumen-css-zoom-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp app dir");
    std::fs::write(dir.join("lumen.toml"), "[mcp]\nport = 0\n").expect("write lumen.toml");
    let mut opts = RunOptions::new(&dir).with_markup(MARKUP).with_css(CSS);
    opts.hot_reload = false;
    opts.size = (W, H);
    let (mut app, _window) = build_headless_app(opts).expect("build headless app");
    app.add_plugin(CpuRendererPlugin::new(W, H));
    {
        let vp = &mut *primary_viewport_mut(&mut app.world);
        vp.size = Vec2::new(W as f32, H as f32);
        vp.scale_factor = 1.0;
        vp.clear = Color::rgb(0.0, 0.0, 0.0);
    }
    settle(&mut app);
    let _ = std::fs::remove_dir_all(&dir);
    app
}

fn settle(app: &mut App) {
    for _ in 0..6 {
        app.tick();
    }
}

fn set_root_classes(app: &mut App, classes: &[&str]) {
    let root = app.world.resource::<lumen_scene::spawn::DocumentRoot>().0;
    app.world.entity_mut(root).insert(LumenClasses(
        classes.iter().map(|c| std::sync::Arc::from(*c)).collect(),
    ));
    settle(app);
}

fn by_id(app: &mut App, id: &str) -> Entity {
    let mut q = app.world.query::<(Entity, &LumenId)>();
    q.iter(&app.world)
        .find(|(_, name)| name.0 == id)
        .map(|(e, _)| e)
        .unwrap_or_else(|| panic!("no element {id}"))
}

fn rect(app: &mut App, id: &str) -> Transform {
    let e = by_id(app, id);
    *app.world.get::<Transform>(e).expect("laid out")
}

fn root_size(app: &App) -> Vec2 {
    let root = app.world.resource::<lumen_scene::spawn::DocumentRoot>().0;
    app.world
        .get::<Transform>(root)
        .expect("root laid out")
        .size
}

fn viewport(app: &App) -> WindowViewport {
    primary_viewport(&app.world)
        .expect("a primary window")
        .clone()
}

/// The frame's pixel at physical `(x, y)`.
fn pixel(app: &App, x: u32, y: u32) -> [u8; 3] {
    let pixels = app
        .render_world
        .get_non_send::<CpuRenderer>()
        .expect("cpu renderer")
        .read_rgba8(primary_entity(&app.world).expect("a primary window"));
    let i = ((y * W + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2]]
}

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLACK: [u8; 3] = [0, 0, 0];

#[test]
fn root_zoom_halves_the_layout_viewport_and_doubles_what_paints() {
    let mut app = boot("layout");
    assert_eq!(root_size(&app), Vec2::new(200.0, 100.0));
    assert_eq!(pixel(&app, 30, 10), RED);
    assert_eq!(
        pixel(&app, 70, 10),
        GREEN,
        "the media query matches at 200px"
    );
    assert_eq!(pixel(&app, 90, 10), BLACK);

    set_root_classes(&mut app, &["big"]);
    let vp = viewport(&app);
    assert_eq!(vp.zoom, 2.0);
    assert_eq!(
        vp.size,
        Vec2::new(200.0, 100.0),
        "the window keeps its size"
    );
    assert_eq!(vp.physical_size(), (W, H), "and its frame");
    assert_eq!(vp.layout_size(), Vec2::new(100.0, 50.0));
    assert_eq!(vp.paint_scale(), 2.0);
    assert_eq!(
        root_size(&app),
        Vec2::new(100.0, 50.0),
        "layout solves at half"
    );
    let b = rect(&mut app, "b");
    assert_eq!(
        (b.absolute, b.size),
        (Vec2::new(40.0, 0.0), Vec2::new(40.0, 20.0))
    );
    // `#a` covers physical 0..80 x 0..40, `#b` 80..160.
    assert_eq!(pixel(&app, 70, 30), RED, "a box paints at twice its size");
    assert_eq!(
        pixel(&app, 150, 30),
        GREEN,
        "@media still sees the unzoomed 200px window"
    );
    assert_eq!(pixel(&app, 170, 30), BLACK);
    assert_eq!(pixel(&app, 70, 50), BLACK);

    set_root_classes(&mut app, &["half"]);
    assert_eq!(viewport(&app).layout_size(), Vec2::new(400.0, 200.0));
    assert_eq!(root_size(&app), Vec2::new(400.0, 200.0));
    assert_eq!(pixel(&app, 15, 5), RED);
    assert_eq!(pixel(&app, 25, 5), GREEN);

    set_root_classes(&mut app, &[]);
    assert_eq!(viewport(&app).zoom, 1.0);
    assert_eq!(root_size(&app), Vec2::new(200.0, 100.0));
    assert_eq!(pixel(&app, 70, 10), GREEN);
}

fn pointer_at(app: &mut App, p: Vec2) {
    app.world.resource_mut::<PointerState>().position = Some(p);
    app.world.write_message(PointerMoved {
        position: p,
        local: None,
        pointer: Default::default(),
    });
    app.tick();
    app.tick();
}

fn click_at(app: &mut App, p: Vec2) -> Vec<Entity> {
    pointer_at(app, p);
    app.world.resource_mut::<PointerState>().primary_down = true;
    app.world.write_message(PointerPressed {
        position: p,
        button: PointerButton::Primary,
        local: None,
        pointer: Default::default(),
    });
    app.tick();
    app.world.resource_mut::<PointerState>().primary_down = false;
    app.world.write_message(PointerReleased {
        position: p,
        button: PointerButton::Primary,
        local: None,
        pointer: Default::default(),
    });
    app.tick();
    app.world
        .resource::<Messages<ClickEvent>>()
        .iter_current_update_messages()
        .map(|c| c.entity)
        .collect()
}

#[test]
fn a_pointer_at_zoom_2_hits_the_element_painted_under_it() {
    let mut app = boot("hit");
    set_root_classes(&mut app, &["big"]);
    let (a, b) = (by_id(&mut app, "a"), by_id(&mut app, "b"));
    // Window pixel 100 shows `#b` (CSS 40..80 drawn at 80..160); the window
    // backend converts it through the paint scale to CSS pixel 50.
    let physical = Vec2::new(100.0, 10.0);
    assert_eq!(pixel(&app, 100, 10), GREEN, "`#b` paints there");
    let at = viewport(&app).physical_to_layout(physical);
    assert_eq!(at, Vec2::new(50.0, 5.0));
    pointer_at(&mut app, at);
    assert!(
        app.world.get::<Hovered>(b).is_some(),
        "`#b` takes the hover"
    );
    assert!(app.world.get::<Hovered>(a).is_none());
    let clicked = click_at(&mut app, at);
    assert!(clicked.contains(&b), "the click reaches `#b`: {clicked:?}");
    assert!(!clicked.contains(&a));
}

#[test]
fn zoom_transitions_without_resizing_the_window() {
    let mut app = boot("transition");
    set_root_classes(&mut app, &["slow"]);
    set_root_classes(&mut app, &["slow", "big"]);
    std::thread::sleep(std::time::Duration::from_millis(60));
    app.tick();
    let mid = viewport(&app);
    assert!(
        mid.zoom > 1.0 && mid.zoom < 2.0,
        "part way through the tween: {}",
        mid.zoom
    );
    assert_eq!(mid.size, Vec2::new(200.0, 100.0));
    let width = root_size(&app).x;
    assert!(width < 200.0 && width > 100.0, "layout follows: {width}");
    std::thread::sleep(std::time::Duration::from_millis(450));
    settle(&mut app);
    assert_eq!(viewport(&app).zoom, 2.0);
    assert_eq!(root_size(&app), Vec2::new(100.0, 50.0));
}
