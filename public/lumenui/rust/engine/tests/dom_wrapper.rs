//! The Rust SDK `dom` wrappers marshal the dynamic DOM surface end to end:
//! query -> mutate -> read back, plus guarded `set_inner_markup` against a
//! real markup front-end. Drives a window-free headless app built through the
//! compiler wrapper (so the injected parser is present) and reads back through
//! the same `Node` handles a caller would use.

// In an app this is the published `lumenui` crate; inside the workspace the
// engine crate it re-exports stands in for it under the same name.
extern crate lumenui_engine as lumenui;

use lumenui::dom::{self, Node};
use lumenui::lumen_runtime::RunOptions;
use lumenui::lumenc::build_headless_app;
use lumenui::prelude::EcsApp;
use std::path::PathBuf;

// The DOM snapshot + external command bus are process-global; the app that
// reads and writes them runs one at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn app_dir(markup: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "lumen_sdk_dom_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("lumen.toml"), "[mcp]\nport = 0\n").unwrap();
    std::fs::write(dir.join("src").join("main.lmn"), markup).unwrap();
    dir
}

fn settle(app: &mut EcsApp) {
    for _ in 0..4 {
        app.tick();
    }
}

#[test]
fn query_mutate_read_back_through_node_handles() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = app_dir(r#"<root id="app"><column id="list" class="list"></column></root>"#);
    let opts = RunOptions::new(&dir);
    let (mut app, _window) = build_headless_app(opts).expect("build headless app");
    settle(&mut app);

    // query(".list").single() finds the column.
    let column = dom::query(".list").single().expect("one .list");
    assert!(column.is_valid());
    assert_eq!(dom::get_by_id("list"), Some(column));

    // spawn + fluent chain, then append under the column.
    let button = dom::spawn("button");
    button
        .set_id("save")
        .set_text("Save")
        .add_class("primary")
        .set_style("color", "#ff0000");
    column.append(button);
    settle(&mut app);

    // Read the mutations back through fresh handles.
    let save = dom::get_by_id("save").expect("spawned node is queryable");
    assert_eq!(save.text().as_deref(), Some("Save"));
    assert!(save.has_class("primary"));
    assert_eq!(save.style_get("color").as_deref(), Some("#ff0000"));
    assert_eq!(save.parent(), Some(column));
    assert_eq!(
        save.computed_style_of("color").as_deref(),
        Some("#ff0000"),
        "inline style resolves through computed_style"
    );

    // Traversal + introspection surface.
    assert_eq!(column.first_child(), Some(save));
    assert_eq!(column.children(), vec![save]);
    assert!(save.attrs().contains_key("id"));
    assert!(save.entity_id().is_some());
    assert!(!dom::dump_tree().is_empty());

    // outer_markup / inner_markup round-trip.
    assert!(column.outer_markup().contains("<button"));
    assert!(column.inner_markup().contains("<button"));
    assert!(
        !column.inner_markup().contains("class=\"list\""),
        "inner_markup omits the node itself"
    );
}

/// A read sees the writes made before it, before the tick applies them, and
/// once the tick has applied them the tree holds each write once.
#[test]
fn reads_see_writes_before_the_tick_applies_them() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = lumenui::lumen_script::node_query::drain_external_dom_commands();
    let dir = app_dir(r#"<root id="app"><column id="list"><label id="first"/></column></root>"#);
    let (mut app, _window) = build_headless_app(RunOptions::new(&dir)).expect("build headless app");
    settle(&mut app);

    let list = dom::get_by_id("list").expect("#list");
    let first = dom::get_by_id("first").expect("#first");
    let row = dom::spawn("label")
        .set_id("fresh")
        .set_text("Row 2")
        .add_class("toggled");
    list.append(row);
    row.toggle_class("toggled");
    assert_eq!(list.children(), vec![first, row]);
    assert_eq!(row.text().as_deref(), Some("Row 2"));
    assert_eq!(dom::get_by_id("fresh"), Some(row));
    assert!(!row.has_class("toggled"));
    first.remove();
    assert!(!first.is_valid(), "a removed node is gone at once");
    assert_eq!(list.children(), vec![row]);

    settle(&mut app);
    let fresh = dom::get_by_id("fresh").expect("the created label is in the tree");
    assert_eq!(list.children(), vec![fresh], "each write lands once");
    assert_eq!(fresh.text().as_deref(), Some("Row 2"));
    assert!(!fresh.has_class("toggled"));
    assert!(!first.is_valid());
}

#[test]
fn set_inner_markup_parses_and_replaces_children() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = lumenui::lumen_script::node_query::drain_external_dom_commands();
    let dir = app_dir(r#"<root id="app"><column id="host" class="host"></column></root>"#);
    let opts = RunOptions::new(&dir);
    let (mut app, _window) = build_headless_app(opts).expect("build headless app");
    settle(&mut app);

    let host = dom::query(".host").single().expect("one .host");
    // Seed a child that set_inner_markup must replace.
    let stale = dom::spawn("label").set_id("stale");
    host.append(stale);
    settle(&mut app);
    let stale: Node = dom::get_by_id("stale").expect("seed child present");

    // Guarded markup injection: the real front-end parses the fragment and
    // the applier spawns it as the host's new children.
    host.set_inner_markup(r#"<button id="injected" class="made">Hi</button>"#);
    settle(&mut app);

    assert!(!stale.is_valid(), "prior children were replaced");
    let injected = dom::get_by_id("injected").expect("parsed child spawned");
    assert_eq!(injected.parent(), Some(host));
    assert!(injected.has_class("made"));
    assert_eq!(injected.text().as_deref(), Some("Hi"));
    assert_eq!(host.children(), vec![injected]);
}

#[test]
fn window_document_history_namespaces() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = app_dir(r#"<root id="app"><column id="list" class="list"></column></root>"#);
    let opts = RunOptions::new(&dir);
    let (mut app, _window) = build_headless_app(opts).expect("build headless app");
    settle(&mut app);

    dom::window::set_title("Docs");
    dom::window::set_size(640.0, 480.0);
    settle(&mut app);
    assert_eq!(dom::window::title(), "Docs");
    assert_eq!(dom::window::size(), (640.0, 480.0));

    // Close and quit reach the window driver as requests, which a driver
    // reads after the tick that made them.
    use lumenui::lumen_core::window::primary_window;
    use lumenui::lumen_core::window_backend::{CloseAsk, CloseRequests};
    let mut requests = CloseRequests::default();
    let _ = requests.take(&app.world);
    dom::window::close();
    app.tick();
    let primary = primary_window(&mut app.world).expect("a primary window");
    assert_eq!(
        requests.take(&app.world),
        Some(CloseAsk::Windows(vec![primary]))
    );
    dom::app::quit();
    app.tick();
    assert_eq!(requests.take(&app.world), Some(CloseAsk::Quit));

    // document.root() reaches the tree; navigation + history never panic.
    assert!(dom::document::root().is_some());
    dom::window::set_href("settings");
    dom::history::back();
    dom::history::go(-1);
    settle(&mut app);
}

#[test]
fn a_node_animates_and_its_handle_controls_it() {
    use lumenui::animation::{AnimateOptions, Keyframe};
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = app_dir(r#"<root><tile id="card" width="40" height="40"/><tile/></root>"#);
    let (mut app, _window) = build_headless_app(RunOptions::new(&dir)).expect("build headless app");
    settle(&mut app);

    let card = dom::get_by_id("card").expect("the card");
    let fade = card
        .animate(
            &[
                Keyframe::new().set("opacity", "0"),
                Keyframe::new().set("opacity", "1").offset(1.0),
            ],
            &AnimateOptions {
                duration_ms: 1000.0,
                fill: "forwards".into(),
                ..AnimateOptions::default()
            },
        )
        .expect("the card animates");
    fade.pause();
    fade.set_current_time(500.0);
    settle(&mut app);
    assert_eq!(fade.play_state(), "paused");
    assert!((fade.current_time() - 500.0).abs() < 1.0);
    let opacity = app
        .world
        .query::<(
            &lumenui::prelude::LumenId,
            &lumenui::lumen_core::components::Opacity,
        )>()
        .iter(&app.world)
        .find(|(id, _)| id.0 == "card")
        .map(|(_, o)| o.0);
    assert!(
        opacity.is_some_and(|o| (o - 0.5).abs() < 0.01),
        "halfway: {opacity:?}"
    );
    fade.cancel();
    settle(&mut app);
    assert_eq!(fade.play_state(), "idle");

    let unnamed = card.next().expect("the second tile");
    assert!(
        unnamed
            .animate(
                &[Keyframe::new().set("opacity", "0")],
                &AnimateOptions::default()
            )
            .is_err(),
        "an element with no id cannot be animated"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A listener stays bound when its handle is dropped, as a bind-and-forget
/// caller expects and as the C++ and Python SDKs have it; only `off()`
/// unbinds it.
#[test]
fn a_dropped_listener_stays_bound_until_off() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = app_dir(r#"<root><button id="go" text="Go"/></root>"#);
    let (mut app, _window) = build_headless_app(RunOptions::new(&dir)).expect("build headless app");
    settle(&mut app);
    let entity = app
        .world
        .query::<(lumenui::prelude::Entity, &lumenui::prelude::LumenId)>()
        .iter(&app.world)
        .find(|(_, id)| id.0 == "go")
        .map(|(e, _)| e)
        .expect("the button");
    let click = |app: &mut EcsApp| {
        app.world.write_message(lumenui::prelude::ClickEvent {
            entity,
            position: lumenui::prelude::Vec2::ZERO,
            button: lumenui::prelude::PointerButton::Primary,
            local: None,
        });
        settle(app);
    };
    let go = dom::get_by_id("go").expect("the button");
    let dropped = Arc::new(AtomicUsize::new(0));
    let kept = Arc::new(AtomicUsize::new(0));
    {
        let dropped = dropped.clone();
        // The handle goes as soon as the statement ends.
        let _ = go.on("click", move |_| {
            dropped.fetch_add(1, Ordering::SeqCst);
        });
    }
    let listener = {
        let kept = kept.clone();
        go.on("click", move |_| {
            kept.fetch_add(1, Ordering::SeqCst);
        })
    };
    settle(&mut app);
    click(&mut app);
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        1,
        "a dropped handle still hears"
    );
    assert_eq!(kept.load(Ordering::SeqCst), 1);
    listener.off();
    settle(&mut app);
    click(&mut app);
    assert_eq!(dropped.load(Ordering::SeqCst), 2);
    assert_eq!(kept.load(Ordering::SeqCst), 1, "off() unbinds");
}
