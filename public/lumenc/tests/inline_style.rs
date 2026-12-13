// Drives the real pipeline (parse -> cascade -> spawn -> layout), which needs
// `RunOptions` / `build_headless_app`; lumenc only exposes those under
// `dev-run`.
#![cfg(feature = "dev-run")]

//! The `style` attribute is an element's inline style, as in HTML: its
//! declarations win over every stylesheet rule, a script's `element.style`
//! starts from them, and a restyle keeps them on top. The typography role
//! is `type-role`.

use bevy_ecs::entity::Entity;
use glam::Vec2;
use lumen_core::app::App;
use lumen_core::components::{Display, InlineStyle, LumenId, Style, TextStyle, Transform};
use lumen_core::property_store::PropertyStore;
use lumenc::RunOptions;
use lumenc::run::build_headless_app;

fn build(markup: &str, css: &str, script: Option<&str>) -> App {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "lumenc_inline_style_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("main.lmn"), markup).unwrap();
    std::fs::write(src.join("main.css"), css).unwrap();
    if let Some(script) = script {
        std::fs::write(src.join("main.cdl"), script).unwrap();
    }
    std::fs::write(
        dir.join("lumen.toml"),
        "[mcp]\nport = 0\n\n[render]\nbackend = \"cpu\"\n",
    )
    .unwrap();
    let mut opts = RunOptions::new(&dir).with_parser(lumenc::default_parser());
    opts.hot_reload = false;
    let (mut app, _window) = build_headless_app(opts).expect("build_headless_app");
    lumen_core::window::primary_viewport_mut(&mut app.world).size = Vec2::new(600.0, 400.0);
    ticks(&mut app, 4);
    let _ = std::fs::remove_dir_all(&dir);
    app
}

fn ticks(app: &mut App, n: usize) {
    for _ in 0..n {
        app.tick();
    }
}

fn by_id(app: &mut App, id: &str) -> Entity {
    let mut q = app.world.query::<(Entity, &LumenId)>();
    q.iter(&app.world)
        .find(|(_, name)| name.0 == id)
        .map(|(e, _)| e)
        .unwrap_or_else(|| panic!("no element `{id}`"))
}

fn width(app: &mut App, id: &str) -> f32 {
    let e = by_id(app, id);
    app.world.get::<Transform>(e).expect("laid out").size.x
}

/// `style="display: none"` hides any element, and an element beside it
/// stays shown.
#[test]
fn display_none_in_style_hides_an_element() {
    let mut app = build(
        r#"<root>
  <tile id="gone" width="40" height="40" style="display: none"/>
  <tile id="kept" width="40" height="40"/>
</root>"#,
        "",
        None,
    );
    let display = |app: &mut App, id: &str| {
        let e = by_id(app, id);
        app.world.get::<Style>(e).map(|s| s.display)
    };
    assert_eq!(display(&mut app, "gone"), Some(Display::None));
    assert_ne!(display(&mut app, "kept"), Some(Display::None));
}

/// An inline declaration beats a stylesheet rule of any specificity and the
/// element's own styling attribute, and still does after a class change
/// re-resolves the element.
#[test]
fn inline_style_beats_the_stylesheet_and_survives_a_restyle() {
    let mut app = build(
        r#"<root>
  <row>
    <tile id="t" class="wide" height="20" width="300" style="width: 40px"/>
  </row>
  <script src="main.cdl"/>
</root>"#,
        "#t.wide { width: 200px; } .wider { width: 250px; }",
        Some(
            r#"import "lumen.cdl";
fn on_ready() {
    let t = document::get_by_id("t");
    signal<string>("seen").set(t.style_get("width"));
    t.add_class("wider");
}
fn main() {}
"#,
        ),
    );
    ticks(&mut app, 2);
    assert_eq!(width(&mut app, "t"), 40.0, "inline wins after a restyle");
    assert_eq!(
        app.world
            .resource::<PropertyStore>()
            .get_global_str("seen")
            .as_deref(),
        Some("40px"),
        "element.style reads the declaration the markup wrote"
    );
    let e = by_id(&mut app, "t");
    let inline = app.world.get::<InlineStyle>(e).expect("inline style");
    assert_eq!(inline.get("width"), Some("40px"));
}

/// A script writing `element.style` lands beside the markup's declarations:
/// its value replaces the one the markup wrote for the same property, and
/// the markup's others stay.
#[test]
fn a_script_writes_the_same_inline_style_the_markup_wrote() {
    let mut app = build(
        r#"<root>
  <row>
    <tile id="t" style="width: 40px; height: 30px"/>
  </row>
  <script src="main.cdl"/>
</root>"#,
        "",
        Some(
            r#"import "lumen.cdl";
fn on_ready() {
    document::get_by_id("t").set_style("width", "70px");
}
fn main() {}
"#,
        ),
    );
    ticks(&mut app, 2);
    let e = by_id(&mut app, "t");
    let size = app.world.get::<Transform>(e).expect("laid out").size;
    assert_eq!(size, Vec2::new(70.0, 30.0));
}

/// `type-role` sizes an element's text from the role it names, and an
/// authored `font-size` still wins over it.
#[test]
fn type_role_sets_the_font_size() {
    let mut app = build(
        r#"<root>
  <label id="title" type-role="title-lg" text="Settings"/>
  <label id="sized" type-role="title-lg" font-size="9" text="Small"/>
</root>"#,
        "",
        None,
    );
    let size = |app: &mut App, id: &str| {
        let e = by_id(app, id);
        app.world.get::<TextStyle>(e).map(|t| t.size_px)
    };
    assert_eq!(size(&mut app, "title"), Some(22.0));
    assert_eq!(size(&mut app, "sized"), Some(9.0));
}
