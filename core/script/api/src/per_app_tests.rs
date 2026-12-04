//! Two apps alive in one process keep their script state apart: detail
//! snapshots, focus, introspection, event bindings, prevented defaults,
//! pointer capture and pointer lock each live in the app's own
//! [`AppDom`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use lumen_core::app::App;
use lumen_core::node::AppDom;

use crate::event::{self, EventData};
use crate::introspect::{self, FrameInfo};
use crate::node_query::{self, DomDetails, NodeDetail};

/// The app's own DOM.
fn dom(app: &App) -> AppDom {
    app.world.resource::<AppDom>().clone()
}

/// A detail snapshot holding one node with `text` and an inline width.
fn details(node: u64, text: &str, width: &str) -> DomDetails {
    let detail = NodeDetail {
        text: Some(text.to_owned()),
        inline_style: vec![("width".to_owned(), width.to_owned())],
        ..Default::default()
    };
    DomDetails::new(HashMap::from([(node, detail)]), None, Default::default())
}

/// A native binding on `node` that counts its calls.
fn counting_binding(node: u64, event_type: &str) -> (u64, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let token = event::register_native_binding(
        node,
        event_type.to_owned(),
        false,
        Arc::new(move || {
            h.fetch_add(1, Ordering::Relaxed);
        }),
    );
    (token, hits)
}

fn click(node: u64) -> EventData {
    EventData {
        event_type: "click".into(),
        target: node,
        ..Default::default()
    }
}

/// Every app reads back what it published, and only that, for the same
/// node handle, with the apps' turns interleaved on one thread.
#[test]
fn interleaved_apps_read_their_own_details_focus_and_introspection() {
    let a = App::new();
    let b = App::new();
    let node = 0x1_0000_0007;

    {
        let _a = dom(&a).enter();
        node_query::publish_dom_details(details(node, "from a", "40px"));
        node_query::publish_focus(Some(node), None);
        introspect::publish_frame_info(FrameInfo {
            frame: 1,
            dt_ms: 0.0,
            dirty_count: 0,
        });
    }
    {
        let _b = dom(&b).enter();
        assert_eq!(node_query::node_text(node), None, "a's text stays in a");
        assert_eq!(node_query::focused_node(), None, "a's focus stays in a");
        assert_eq!(introspect::frame_info().frame, 0);
        node_query::publish_dom_details(details(node, "from b", "90px"));
    }
    {
        let _a = dom(&a).enter();
        assert_eq!(node_query::node_text(node).as_deref(), Some("from a"));
        assert_eq!(
            node_query::dom_details_snapshot().inline_style_of(node),
            vec![("width".to_owned(), "40px".to_owned())]
        );
        assert_eq!(node_query::focused_node(), Some(node));
        assert_eq!(introspect::frame_info().frame, 1);
    }
    let _b = dom(&b).enter();
    assert_eq!(node_query::node_text(node).as_deref(), Some("from b"));
}

/// A dispatch in one app runs only that app's bindings, and clearing one
/// app's bindings leaves the other's.
#[test]
fn bindings_belong_to_the_app_that_made_them() {
    let a = App::new();
    let b = App::new();
    // The same packed handle in both apps: entity bits collide across worlds.
    let node = 0x1_0000_0003;

    let (_, hits_a) = {
        let _a = dom(&a).enter();
        counting_binding(node, "click")
    };
    let (_, hits_b) = {
        let _b = dom(&b).enter();
        counting_binding(node, "click")
    };

    {
        let _b = dom(&b).enter();
        event::dispatch(click(node), &[], true, |_| {});
    }
    assert_eq!(
        hits_a.load(Ordering::Relaxed),
        0,
        "b's click never runs a's"
    );
    assert_eq!(hits_b.load(Ordering::Relaxed), 1);

    {
        let _a = dom(&a).enter();
        event::clear_all_bindings();
        assert!(!event::has_bindings_for("click"));
    }
    let _b = dom(&b).enter();
    assert!(
        event::has_bindings_for("click"),
        "a's reset left b's binding"
    );
    event::dispatch(click(node), &[], true, |_| {});
    assert_eq!(hits_b.load(Ordering::Relaxed), 2);
    assert_eq!(hits_a.load(Ordering::Relaxed), 0);
}

/// Host bindings, too: one host's reset in one app drops only that app's.
#[test]
fn clearing_host_bindings_stays_in_its_app() {
    let a = App::new();
    let b = App::new();
    let node = 0x1_0000_0004;
    for app in [&a, &b] {
        let _dom = dom(app).enter();
        event::register_host_binding(event::mint_event_token(), node, "click".into(), false);
    }
    {
        let _a = dom(&a).enter();
        event::clear_host_bindings();
        assert!(!event::has_bindings_for("click"));
    }
    let _b = dom(&b).enter();
    assert!(event::has_bindings_for("click"));
}

/// A dispatch pass in one app clears only that app's prevented defaults.
#[test]
fn prevented_defaults_belong_to_their_app() {
    let a = App::new();
    let b = App::new();
    let node = 0x1_0000_0005;
    {
        let _a = dom(&a).enter();
        event::mark_default_prevented("click", node);
    }
    {
        let _b = dom(&b).enter();
        assert!(!event::is_default_prevented("click", node));
        event::clear_prevented_defaults();
    }
    let _a = dom(&a).enter();
    assert!(
        event::is_default_prevented("click", node),
        "b's dispatch pass left a's prevent_default in place"
    );
}

/// Pointer capture and pointer lock in one app do not reach the other.
#[test]
fn pointer_capture_and_lock_belong_to_their_app() {
    let a = App::new();
    let b = App::new();
    let node = 0x1_0000_0006;
    {
        let _a = dom(&a).enter();
        event::pointer_capture_down(1);
        assert!(event::set_pointer_capture(node, 1));
        assert_eq!(
            event::take_pointer_capture_change(1),
            Some((None, Some(node)))
        );
        event::request_pointer_lock(node);
        event::set_pointer_lock_element(Some(node));
    }
    {
        let _b = dom(&b).enter();
        assert!(!event::any_pointer_capture());
        assert!(!event::has_pointer_capture(node, 1));
        assert_eq!(event::active_pointer_capture(1), None);
        assert!(event::take_pointer_lock_asks().is_empty());
        assert_eq!(event::pointer_lock_element(), 0);
        event::clear_pointer_captures();
    }
    let _a = dom(&a).enter();
    assert_eq!(event::active_pointer_capture(1), Some(node));
    assert_eq!(event::take_pointer_lock_asks(), vec![Some(node)]);
    assert_eq!(event::pointer_lock_element(), node);
}

/// Two apps ticking on two threads at once, each binding and dispatching on
/// the same handle many times over, only ever run their own handler.
#[test]
fn apps_on_two_threads_keep_their_bindings_apart() {
    let node = 0x1_0000_0008;
    let start = Arc::new(Barrier::new(2));
    let run = |name: &'static str| {
        let start = start.clone();
        std::thread::spawn(move || {
            let mut app = App::new();
            app.tick();
            let (_, hits) = counting_binding(node, "click");
            node_query::publish_dom_details(details(node, name, "1px"));
            start.wait();
            for _ in 0..200 {
                app.tick();
                event::dispatch(click(node), &[], true, |_| {});
                assert_eq!(node_query::node_text(node).as_deref(), Some(name));
            }
            hits.load(Ordering::Relaxed)
        })
    };
    let a = run("a");
    let b = run("b");
    assert_eq!(a.join().expect("app a"), 200);
    assert_eq!(b.join().expect("app b"), 200);
}

/// With several apps alive and none installed on the thread, a read answers
/// empty and a write reaches no app.
#[test]
fn a_thread_with_no_app_installed_reads_no_app() {
    let a = App::new();
    let b = App::new();
    let node = 0x1_0000_0009;
    {
        let _a = dom(&a).enter();
        counting_binding(node, "click");
        node_query::publish_dom_details(details(node, "a", "1px"));
    }
    std::thread::spawn(move || {
        assert!(!event::has_bindings_for("click"));
        assert_eq!(node_query::node_text(node), None);
        event::clear_all_bindings();
    })
    .join()
    .expect("the bare thread");
    let _a = dom(&a).enter();
    assert!(
        event::has_bindings_for("click"),
        "the bare thread's reset reached no app"
    );
    drop(b);
}
