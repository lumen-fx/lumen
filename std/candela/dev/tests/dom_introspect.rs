//! Proof that the candela procedural introspection API (phase 5) dispatches
//! through the host block against a published snapshot. Value maps marshal
//! back as candela `{string: T}` maps.

use lumen_candela_dev::CandelaHost;
use lumen_core::node::{DomIndex, DomRecord, NodeHandle, publish_dom_index};
use lumen_core::prelude::{Entity, World};
use lumen_script::introspect::{
    FrameInfo, IntrospectSnapshot, NodeGeometry, NodeRect, publish_frame_info,
    publish_introspection,
};
use lumen_script::{ScriptHost, ScriptValue};
use std::collections::HashMap;

fn rec(
    entity: Entity,
    tag: &str,
    id: Option<&str>,
    parent: Option<Entity>,
    children: &[Entity],
) -> DomRecord {
    DomRecord {
        entity,
        generation: entity.generation().to_bits(),
        tag: tag.to_string(),
        id: id.map(str::to_string),
        classes: vec![],
        parent,
        children: children.to_vec(),
        child_index: 0,
        sibling_count: 0,
        doc_order: 0,
    }
}

const SRC: &str = r#"
host "lumen" {
    fn node_get_by_id(id: string) -> int;
    fn node_rect(node: int) -> {string: float};
    fn node_is_visible(node: int) -> bool;
    fn node_z_index(node: int) -> int;
    fn node_component(node: int, name: string) -> {string: string};
    fn frame_info() -> {string: float};
}
fn probe_btn() { return lumen::node_get_by_id("btn"); }
fn probe_rect(h) { return lumen::node_rect(h); }
fn probe_vis(h) { return lumen::node_is_visible(h); }
fn probe_z(h) { return lumen::node_z_index(h); }
fn probe_lb(h) { return lumen::node_component(h, "LayoutBox"); }
fn probe_frame() { return lumen::frame_info(); }
fn main() {}
"#;

#[test]
fn candela_procedural_introspection_dispatches() {
    let mut w = World::new();
    let root = w.spawn_empty().id();
    let btn = w.spawn_empty().id();
    publish_dom_index(DomIndex::build(vec![
        rec(root, "root", Some("app"), None, &[btn]),
        rec(btn, "button", Some("btn"), Some(root), &[]),
    ]));
    let handle = NodeHandle::new(btn).pack();

    let mut geometry = HashMap::new();
    geometry.insert(
        handle,
        NodeGeometry {
            rect: NodeRect {
                width: 100.0,
                height: 40.0,
                ..Default::default()
            },
            visible: true,
            z_index: 5,
            ..Default::default()
        },
    );
    let mut components = HashMap::new();
    components.insert(
        handle,
        vec![(
            "LayoutBox".to_string(),
            vec![("width".to_string(), "100".to_string())],
        )],
    );
    publish_introspection(IntrospectSnapshot::new(
        geometry,
        components,
        vec!["LayoutBox".to_string()],
        vec![],
    ));
    publish_frame_info(FrameInfo {
        frame: 7,
        dt_ms: 16.0,
        dirty_count: 0,
    });

    let mut host = CandelaHost::new();
    host.load(SRC, "introspect.cdl").expect("script compiles");

    let btn_id = match host.call("probe_btn", &[]).unwrap().ret {
        Some(ScriptValue::I64(n)) => n,
        other => panic!("probe_btn returned {other:?}"),
    };
    assert!(btn_id != 0);

    // node_rect returns a {string: float} map.
    match host
        .call("probe_rect", &[ScriptValue::I64(btn_id)])
        .unwrap()
        .ret
    {
        Some(ScriptValue::Map(m)) => {
            let w = m
                .iter()
                .find(|(k, _)| k.as_str() == "width")
                .map(|(_, v)| v.clone());
            assert_eq!(
                w,
                Some(ScriptValue::F64(100.0)),
                "rect.width via candela map"
            );
        }
        other => panic!("probe_rect returned {other:?}"),
    }

    assert_eq!(
        host.call("probe_vis", &[ScriptValue::I64(btn_id)])
            .unwrap()
            .ret,
        Some(ScriptValue::Bool(true))
    );
    assert_eq!(
        host.call("probe_z", &[ScriptValue::I64(btn_id)])
            .unwrap()
            .ret,
        Some(ScriptValue::I64(5))
    );

    match host
        .call("probe_lb", &[ScriptValue::I64(btn_id)])
        .unwrap()
        .ret
    {
        Some(ScriptValue::Map(m)) => {
            let w = m
                .iter()
                .find(|(k, _)| k.as_str() == "width")
                .map(|(_, v)| v.clone());
            assert_eq!(w, Some(ScriptValue::Str("100".into())));
        }
        other => panic!("probe_lb returned {other:?}"),
    }

    match host.call("probe_frame", &[]).unwrap().ret {
        Some(ScriptValue::Map(m)) => {
            let f = m
                .iter()
                .find(|(k, _)| k.as_str() == "frame")
                .map(|(_, v)| v.clone());
            assert_eq!(f, Some(ScriptValue::F64(7.0)));
        }
        other => panic!("probe_frame returned {other:?}"),
    }

    // The same reads through the prelude: `document::` hands out `Node`
    // values and the introspection calls are methods on them.
    let mut host = CandelaHost::new();
    host.load(PRELUDE_SRC, "introspect_prelude.cdl")
        .expect("prelude script compiles");
    let mut field = |name: &str, key: &str| match host.call(name, &[]).unwrap().ret {
        Some(ScriptValue::Map(m)) => m.get(key).cloned(),
        other => panic!("{name} returned {other:?}"),
    };
    assert_eq!(field("rect", "width"), Some(ScriptValue::F64(100.0)));
    assert_eq!(
        field("layout_box", "width"),
        Some(ScriptValue::Str("100".into()))
    );
    assert!(field("entity", "index").is_some(), "entity_id has an index");
    assert_eq!(
        host.call("root_id", &[]).unwrap().ret,
        Some(ScriptValue::Str("app".into())),
        "document::root() is the root node"
    );
    assert_eq!(
        host.call("found", &[]).unwrap().ret,
        Some(ScriptValue::I64(1)),
        "document::query hands back the matching nodes"
    );
}

const PRELUDE_SRC: &str = r#"
import "lumen.cdl";
fn rect() { return document::get_by_id("btn").rect(); }
fn layout_box() { return document::get_by_id("btn").component("LayoutBox"); }
fn entity() { return document::get_by_id("btn").entity_id(); }
fn root_id() { return document::root().id(); }
fn found() { return document::query("button").len(); }
fn main() {}
"#;
