//! The pixels: what the module draws scans.
//!
//! Each case draws `<qr-code>` elements on the CPU renderer offscreen, reads
//! the frame back, and hands it to a QR decoder. A symbol that decodes to the
//! value the element carries is the proof that matters; the rest checks the
//! symbol lands where the element is, in the colour its CSS gives it, and
//! follows its attributes when a script changes them.

use lumen_core::app::App;
use lumen_core::components::{
    Color, Edges, LumenAttributes, LumenTag, Style, TextStyle, Transform, Visible,
};
use lumen_qrcode::{QrCodePlugin, QrSymbol, TAG};
use lumen_render_cpu::{CpuRenderer, CpuRendererPlugin};

const W: u32 = 240;
const H: u32 = 240;

/// A `W`x`H` offscreen app on the CPU renderer with the module installed and
/// a white clear, which is the light the symbol is read against.
fn app() -> App {
    let mut app = App::new();
    app.add_plugin(CpuRendererPlugin::new(W, H));
    app.add_plugin(QrCodePlugin);
    let mut vp = lumen_core::window::primary_viewport_mut(&mut app.world);
    vp.size = glam::Vec2::new(W as f32, H as f32);
    vp.clear = Color::rgb(1.0, 1.0, 1.0);
    app
}

fn spawn_qr(
    app: &mut App,
    attrs: &[(&str, &str)],
    at: (f32, f32),
    size: (f32, f32),
    color: Color,
) -> lumen_core::prelude::Entity {
    let mut attributes = LumenAttributes::default();
    for (k, v) in attrs {
        attributes.set(k, *v);
    }
    app.world
        .spawn((
            LumenTag(TAG.into()),
            attributes,
            Style::default(),
            TextStyle {
                color,
                ..Default::default()
            },
            Transform {
                absolute: glam::Vec2::new(at.0, at.1),
                size: glam::Vec2::new(size.0, size.1),
                baseline_y: None,
            },
            Visible(true),
        ))
        .id()
}

/// Two ticks: one to encode the element, one to draw it.
fn draw(app: &mut App) -> image::RgbaImage {
    app.tick();
    app.tick();
    let window = lumen_core::window::primary_entity(&app.world).expect("a primary window");
    let pixels = app
        .render_world
        .get_non_send::<CpuRenderer>()
        .expect("the CPU renderer")
        .read_rgba8(window);
    image::RgbaImage::from_raw(W, H, pixels).expect("a whole frame")
}

/// Every QR code in `frame`, decoded.
fn decode(frame: &image::RgbaImage) -> Vec<String> {
    let gray = image::DynamicImage::ImageRgba8(frame.clone()).to_luma8();
    let mut prepared = rqrr::PreparedImage::prepare(gray);
    prepared
        .detect_grids()
        .into_iter()
        .map(|grid| grid.decode().expect("the symbol decodes").1)
        .collect()
}

#[test]
fn the_symbol_drawn_decodes_to_the_value() {
    for value in [
        "https://lumenfx.dev/docs/guides/os-integration",
        "HELLO WORLD",
        "0123456789012345678901234567890123456789",
        "Zazolc gesla jazn: unicode \u{e9}t\u{e9} \u{2713}",
    ] {
        let mut app = app();
        spawn_qr(
            &mut app,
            &[("value", value)],
            (20.0, 20.0),
            (200.0, 200.0),
            Color::rgb(0.0, 0.0, 0.0),
        );
        let frame = draw(&mut app);
        assert_eq!(decode(&frame), vec![value.to_string()], "{value}");
    }
}

#[test]
fn every_error_correction_level_scans() {
    for level in ["L", "M", "Q", "H"] {
        let mut app = app();
        spawn_qr(
            &mut app,
            &[("value", "level test"), ("error-correction", level)],
            (20.0, 20.0),
            (200.0, 200.0),
            Color::rgb(0.0, 0.0, 0.0),
        );
        let frame = draw(&mut app);
        assert_eq!(decode(&frame), vec!["level test".to_string()], "{level}");
    }
}

#[test]
fn modules_are_whole_pixels_in_the_css_colour_and_stay_in_the_box() {
    let mut app = app();
    // A box that is not a whole number of modules wide, and a dark blue.
    spawn_qr(
        &mut app,
        &[("value", "crisp"), ("quiet-zone", "2")],
        (17.0, 13.0),
        (101.0, 101.0),
        Color::rgb(0.0, 0.0, 0.5),
    );
    let frame = draw(&mut app);
    assert_eq!(decode(&frame), vec!["crisp".to_string()]);
    let mut blues = 0;
    for (x, y, p) in frame.enumerate_pixels() {
        let [r, g, b, _] = p.0;
        let inside = (17..118).contains(&x) && (13..114).contains(&y);
        if !inside {
            assert_eq!(
                [r, g, b],
                [255, 255, 255],
                "drawn outside the box at {x},{y}"
            );
            continue;
        }
        // Crisp: every pixel is the light or the dark, nothing between.
        assert!(
            [r, g, b] == [255, 255, 255] || [r, g, b] == [0, 0, 128],
            "an edge blended at {x},{y}: {r},{g},{b}"
        );
        if [r, g, b] == [0, 0, 128] {
            blues += 1;
        }
    }
    assert!(blues > 0);
}

#[test]
fn padding_moves_the_symbol_into_the_content_box() {
    let mut app = app();
    let qr = spawn_qr(
        &mut app,
        &[("value", "padded"), ("quiet-zone", "0")],
        (0.0, 0.0),
        (240.0, 240.0),
        Color::rgb(0.0, 0.0, 0.0),
    );
    app.world.entity_mut(qr).insert(Style {
        padding: Edges {
            left: 40.0,
            right: 40.0,
            top: 40.0,
            bottom: 40.0,
            ..Default::default()
        },
        ..Default::default()
    });
    let frame = draw(&mut app);
    // The finder pattern's corner is the first dark pixel, inside the
    // padding.
    let first = frame
        .enumerate_pixels()
        .find(|(_, _, p)| p.0[0] < 128)
        .map(|(x, y, _)| (x, y))
        .expect("something dark");
    assert!(first.0 >= 40 && first.1 >= 40, "{first:?}");
}

#[test]
fn changing_the_value_redraws_and_clearing_it_draws_nothing() {
    let mut app = app();
    let qr = spawn_qr(
        &mut app,
        &[("value", "first")],
        (20.0, 20.0),
        (200.0, 200.0),
        Color::rgb(0.0, 0.0, 0.0),
    );
    assert_eq!(decode(&draw(&mut app)), vec!["first".to_string()]);
    let revision = app.world.get::<QrSymbol>(qr).expect("encoded").revision;

    app.world
        .get_mut::<LumenAttributes>(qr)
        .expect("attributes")
        .set("value", "second");
    assert_eq!(decode(&draw(&mut app)), vec!["second".to_string()]);
    assert!(app.world.get::<QrSymbol>(qr).expect("encoded").revision > revision);

    // An attribute the module does not read leaves the symbol alone.
    let revision = app.world.get::<QrSymbol>(qr).expect("encoded").revision;
    app.world
        .get_mut::<LumenAttributes>(qr)
        .expect("attributes")
        .set("title", "a code");
    draw(&mut app);
    assert_eq!(
        app.world.get::<QrSymbol>(qr).expect("encoded").revision,
        revision
    );

    app.world
        .get_mut::<LumenAttributes>(qr)
        .expect("attributes")
        .set("value", "");
    let frame = draw(&mut app);
    assert!(decode(&frame).is_empty());
    assert!(frame.pixels().all(|p| p.0[..3] == [255, 255, 255]));
}

#[test]
fn a_value_too_long_for_any_symbol_draws_nothing() {
    let mut app = app();
    let long = "x".repeat(4000);
    let qr = spawn_qr(
        &mut app,
        &[("value", &long)],
        (20.0, 20.0),
        (200.0, 200.0),
        Color::rgb(0.0, 0.0, 0.0),
    );
    let frame = draw(&mut app);
    assert!(
        app.world
            .get::<QrSymbol>(qr)
            .expect("adopted")
            .symbol
            .is_none()
    );
    assert!(frame.pixels().all(|p| p.0[..3] == [255, 255, 255]));
}

#[test]
fn an_element_of_another_tag_is_left_alone() {
    let mut app = app();
    let other = app
        .world
        .spawn((
            LumenTag("div".into()),
            LumenAttributes::default(),
            Visible(true),
        ))
        .id();
    app.tick();
    assert!(app.world.get::<QrSymbol>(other).is_none());
}

/// The revision of the one `<qr-code>` leaf the last frame extracted.
fn leaf_revision(app: &mut App) -> u64 {
    let mut leaves = app
        .render_world
        .query::<&lumen_core::native::ExtractedNative>();
    let revisions: Vec<u64> = leaves
        .iter(&app.render_world)
        .map(|leaf| leaf.revision)
        .collect();
    assert_eq!(revisions.len(), 1, "one leaf");
    revisions[0]
}

#[test]
fn a_code_that_replaces_another_in_place_is_a_new_leaf() {
    let mut app = app();
    let first = spawn_qr(
        &mut app,
        &[("value", "first")],
        (20.0, 20.0),
        (200.0, 200.0),
        Color::rgb(0.0, 0.0, 0.0),
    );
    draw(&mut app);
    let before = leaf_revision(&mut app);
    // Another element, same place, same colour, another value: what a
    // conditional or a re-rendered list does. The frame diff compares the
    // leaves by revision, so the two must not share one or the old code
    // stays on screen.
    app.world.despawn(first);
    spawn_qr(
        &mut app,
        &[("value", "second")],
        (20.0, 20.0),
        (200.0, 200.0),
        Color::rgb(0.0, 0.0, 0.0),
    );
    let frame = draw(&mut app);
    assert_ne!(leaf_revision(&mut app), before);
    assert_eq!(decode(&frame), vec!["second".to_string()]);
}
