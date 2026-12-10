// Drives the real pipeline (parse -> spawn -> candela handlers -> DOM
// applier), which needs `RunOptions` / `build_headless_app`; lumenc only
// exposes those under `dev-run`.
#![cfg(feature = "dev-run")]

//! A candela handler reads its own DOM writes: an appended child is counted,
//! a set text reads back, a removed node is gone and `document::get_by_id` finds an
//! element created and appended earlier in the handler. After the tick
//! applies the writes, the tree holds each one once.

use bevy_ecs::entity::Entity;
use lumen_core::app::App;
use lumen_core::components::{LumenId, TextContent};
use lumen_core::input::{ClickEvent, PointerButton};
use lumenc::{RunOptions, build_headless_app};

const MARKUP: &str = r#"<root>
  <column id="list"><label id="first" text="Row 1"/></column>
  <button id="add" text="Add"/>
  <label id="count" bind-text="count" text="-"/>
  <label id="text" bind-text="text" text="-"/>
  <label id="found" bind-text="found" text="-"/>
  <label id="first-valid" bind-text="first_valid" text="-"/>
  <label id="after" bind-text="after" text="-"/>
  <script src="main.cdl"/>
</root>"#;

const SCRIPT: &str = r#"import "lumen.cdl";

fn on_start() {
    lumen::on("click", "add", "handle_add");
}

fn handle_add(id: any) {
    let list = document::get_by_id("list");
    let row = document::create("label");
    row.set_id("fresh");
    row.set_text("Row 2");
    list.append(row);
    signal<string>("count").set(string(list.children().len()));
    signal<string>("text").set(row.text());
    signal<string>("found").set(string(document::get_by_id("fresh").handle == row.handle));
    let first = document::get_by_id("first");
    first.remove();
    signal<string>("first_valid").set(string(first.valid()));
    signal<string>("after").set(string(list.children().len()));
}

fn main() {}
"#;

fn app_dir() -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "lumenc_dom_ryw_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("main.lmn"), MARKUP).unwrap();
    std::fs::write(src.join("main.cdl"), SCRIPT).unwrap();
    std::fs::write(
        dir.join("lumen.toml"),
        "[mcp]\nport = 0\n\n[render]\nbackend = \"cpu\"\n",
    )
    .unwrap();
    dir
}

fn ticks(app: &mut App, n: usize) {
    for _ in 0..n {
        app.tick();
    }
}

fn by_id(app: &mut App, id: &str) -> Option<Entity> {
    let mut q = app.world.query::<(Entity, &LumenId)>();
    q.iter(&app.world)
        .find(|(_, name)| name.0 == id)
        .map(|(e, _)| e)
}

fn text(app: &mut App, id: &str) -> String {
    let e = by_id(app, id).unwrap_or_else(|| panic!("no element `{id}`"));
    app.world
        .get::<TextContent>(e)
        .map(|t| t.0.clone())
        .unwrap_or_default()
}

fn click(app: &mut App, id: &str) {
    let target = by_id(app, id).unwrap_or_else(|| panic!("no element `{id}`"));
    app.world.write_message(ClickEvent {
        entity: target,
        position: glam::Vec2::ZERO,
        button: PointerButton::Primary,
        local: None,
    });
}

#[test]
fn a_candela_handler_reads_its_own_writes() {
    let dir = app_dir();
    let mut opts = RunOptions::new(&dir).with_parser(lumenc::default_parser());
    opts.hot_reload = false;
    let (mut app, _window) = build_headless_app(opts).expect("build_headless_app");
    ticks(&mut app, 4);

    click(&mut app, "add");
    ticks(&mut app, 4);

    assert_eq!(text(&mut app, "count"), "2", "the appended row is counted");
    assert_eq!(text(&mut app, "text"), "Row 2", "the set text reads back");
    assert_eq!(
        text(&mut app, "found"),
        "true",
        "get_by_id finds the created and appended label"
    );
    assert_eq!(
        text(&mut app, "first-valid"),
        "false",
        "a removed node is gone"
    );
    assert_eq!(text(&mut app, "after"), "1");

    // The tick applied each write once.
    let list = by_id(&mut app, "list").expect("#list");
    let fresh = by_id(&mut app, "fresh").expect("the created label is in the tree");
    let children: Vec<Entity> = app
        .world
        .get::<bevy_ecs::hierarchy::Children>(list)
        .map(|c| c.iter().copied().collect())
        .unwrap_or_default();
    assert_eq!(children, [fresh]);
    assert_eq!(text(&mut app, "fresh"), "Row 2");
    assert!(by_id(&mut app, "first").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// widget-garden's Add row reports the rows the list holds, the new one
/// included.
#[test]
fn widget_garden_add_row_counts_the_new_row() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/widget-garden")
        .canonicalize()
        .expect("apps/widget-garden");
    let mut opts = RunOptions::new(&dir).with_parser(lumenc::default_parser());
    opts.hot_reload = false;
    let (mut app, _window) = build_headless_app(opts).expect("build_headless_app");
    ticks(&mut app, 6);
    // Show the Lists tab, as clicking its header does.
    lumen_core::property_store::push_external_property(
        lumen_core::property_store::PropertyKey::Global(std::sync::Arc::from("active_tab")),
        lumen_core::property_store::PropertyValue::Str(std::sync::Arc::from("lists")),
    );
    ticks(&mut app, 6);

    click(&mut app, "add-todo");
    ticks(&mut app, 6);

    let list = by_id(&mut app, "todos-list").expect("#todos-list");
    let rows = app
        .world
        .get::<bevy_ecs::hierarchy::Children>(list)
        .map(|c| c.len())
        .unwrap_or(0);
    assert!(rows > 0, "Add row appended a row");
    let count = app
        .world
        .resource::<lumen_core::property_store::PropertyStore>()
        .get(&lumen_core::property_store::PropertyKey::Global(
            std::sync::Arc::from("todo_count"),
        ))
        .map(|v| format!("{v:?}"));
    assert!(
        count
            .as_deref()
            .is_some_and(|c| c.contains(&format!("{rows} rows (DOM-built)"))),
        "the label counts the {rows} rows the list holds, got {count:?}"
    );
}
