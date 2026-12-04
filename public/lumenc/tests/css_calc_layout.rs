// Drives the real pipeline (parse -> cascade -> spawn -> layout), which needs
// `RunOptions` / `build_headless_app`; lumenc only exposes those under
// `dev-run`.
#![cfg(feature = "dev-run")]

//! `calc()` over a token lands in layout at the folded size. Headless: no
//! window, no GPU.

use glam::Vec2;
use lumen_core::app::App;
use lumen_core::components::{LumenId, TextStyle, Transform};
use lumenc::RunOptions;
use lumenc::run::build_headless_app;

const MARKUP: &str = r#"<root>
  <row id="row" class="row">
    <tile id="a" width="40" height="40" />
    <tile id="b" width="40" height="40" />
  </row>
  <label id="label" class="label" text="Scaled" />
</root>"#;

const CSS: &str = ":root { --gap: 8px; --ui: 1.25; }
.row { padding: calc(var(--gap) * var(--ui)); gap: calc(var(--gap) / 2); }
.label { font-size: calc(13px * var(--ui)); }";

fn build() -> App {
    let dir = std::env::temp_dir().join(format!("lumenc_calc_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lumen.toml"), "[mcp]\nport = 0\n").unwrap();
    let mut opts = RunOptions::new(&dir)
        .with_parser(lumenc::default_parser())
        .with_markup(MARKUP.to_string())
        .with_css(CSS.to_string());
    opts.hot_reload = false;
    let (mut app, _window) = build_headless_app(opts).expect("build_headless_app");
    lumen_core::window::primary_viewport_mut(&mut app.world).size = Vec2::new(800.0, 400.0);
    for _ in 0..4 {
        app.tick();
    }
    let _ = std::fs::remove_dir_all(&dir);
    app
}

fn tf(app: &mut App, id: &str) -> Transform {
    let mut q = app.world.query::<(&LumenId, &Transform)>();
    q.iter(&app.world)
        .find(|(name, _)| name.0 == id)
        .map(|(_, t)| *t)
        .unwrap_or_else(|| panic!("no laid-out element with id `{id}`"))
}

#[test]
fn padding_gap_and_font_size_from_calc_land_at_the_folded_size() {
    let mut app = build();
    let row = tf(&mut app, "row");
    let a = tf(&mut app, "a");
    let b = tf(&mut app, "b");
    // padding: 8px * 1.25 = 10px on every side.
    assert_eq!(a.absolute - row.absolute, Vec2::new(10.0, 10.0));
    assert_eq!(row.size.y, 40.0 + 2.0 * 10.0);
    // gap: 8px / 2 = 4px between the tiles.
    assert_eq!(b.absolute.x - (a.absolute.x + a.size.x), 4.0);
    // font-size: 13px * 1.25 = 16.25px.
    let mut q = app.world.query::<(&LumenId, &TextStyle)>();
    let size = q
        .iter(&app.world)
        .find(|(name, _)| name.0 == "label")
        .map(|(_, t)| t.size_px)
        .expect("the label carries text");
    assert_eq!(size, 16.25);
}
