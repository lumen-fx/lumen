//! C-ABI proof of the dynamic DOM read side (ABI 0.8). Publishes a DOM
//! snapshot directly, then drives the `lumen_query` / traversal exports the
//! way a C / C++ / Python SDK would.

use lumen::*;
use lumen_core::node::{DomIndex, DomRecord, publish_dom_index};
use lumen_core::prelude::{Entity, World};
use std::ffi::CString;

/// The external DOM command bus is process-wide: the tests that push to it
/// and count what they drain take turns.
static BUS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn rec(
    entity: Entity,
    tag: &str,
    id: Option<&str>,
    classes: &[&str],
    parent: Option<Entity>,
    children: &[Entity],
) -> DomRecord {
    DomRecord {
        entity,
        generation: entity.generation().to_bits(),
        tag: tag.to_string(),
        id: id.map(str::to_string),
        classes: classes.iter().map(|s| s.to_string()).collect(),
        parent,
        children: children.to_vec(),
        child_index: 0,
        sibling_count: 0,
        doc_order: 0,
    }
}

#[test]
fn c_abi_dom_query_surface() {
    // ABI reports the bumped minor.
    assert_eq!(lumen_abi_version(), LUMEN_ABI_VERSION);
    assert_eq!((LUMEN_ABI_VERSION >> 8) & 0xFF, LUMEN_ABI_MINOR);

    // Publish: root#app > column.list > [save#save.row, cancel#cancel.row].
    let mut w = World::new();
    let root = w.spawn_empty().id();
    let column = w.spawn_empty().id();
    let save = w.spawn_empty().id();
    let cancel = w.spawn_empty().id();
    publish_dom_index(DomIndex::build(vec![
        rec(root, "root", Some("app"), &["app"], None, &[column]),
        rec(
            column,
            "column",
            None,
            &["list"],
            Some(root),
            &[save, cancel],
        ),
        rec(save, "button", Some("save"), &["row"], Some(column), &[]),
        rec(
            cancel,
            "button",
            Some("cancel"),
            &["row"],
            Some(column),
            &[],
        ),
    ]));

    let sel_save = CString::new("#save").unwrap();
    let sel_row = CString::new(".row").unwrap();
    let sel_list = CString::new(".list").unwrap();
    let id_save = CString::new("save").unwrap();
    let id_cancel = CString::new("cancel").unwrap();

    unsafe {
        // get_by_id fast path.
        let mut save_h: LumenNode = 0;
        assert_eq!(
            lumen_get_by_id(id_save.as_ptr(), &mut save_h),
            LumenStatus::Ok
        );
        assert!(save_h != 0);
        let mut cancel_h: LumenNode = 0;
        assert_eq!(
            lumen_get_by_id(id_cancel.as_ptr(), &mut cancel_h),
            LumenStatus::Ok
        );

        // query_single / query_len.
        let mut single_h: LumenNode = 0;
        assert_eq!(
            lumen_query_single(sel_save.as_ptr(), &mut single_h),
            LumenStatus::Ok
        );
        assert_eq!(single_h, save_h);

        let mut len: usize = 0;
        assert_eq!(lumen_query_len(sel_row.as_ptr(), &mut len), LumenStatus::Ok);
        assert_eq!(len, 2);

        // `.row` matches two -> single() must error.
        let mut bad: LumenNode = 0;
        assert_eq!(
            lumen_query_single(sel_row.as_ptr(), &mut bad),
            LumenStatus::ErrBadArg
        );

        // query -> list, iterate, free.
        let mut list = LumenNodeList {
            ptr: std::ptr::null_mut(),
            len: 0,
        };
        assert_eq!(lumen_query(sel_row.as_ptr(), &mut list), LumenStatus::Ok);
        assert_eq!(list.len, 2);
        let mut first: LumenNode = 0;
        assert_eq!(
            lumen_nodelist_get(
                LumenNodeList {
                    ptr: list.ptr,
                    len: list.len
                },
                0,
                &mut first
            ),
            LumenStatus::Ok
        );
        assert_eq!(first, save_h);
        lumen_nodelist_free(list);

        // Traversal.
        let mut parent: LumenNode = 0;
        assert_eq!(lumen_node_parent(save_h, &mut parent), LumenStatus::Ok);
        assert!(parent != 0);
        let mut next: LumenNode = 0;
        assert_eq!(lumen_node_next(save_h, &mut next), LumenStatus::Ok);
        assert_eq!(next, cancel_h);

        let mut kids = LumenNodeList {
            ptr: std::ptr::null_mut(),
            len: 0,
        };
        assert_eq!(lumen_node_children(parent, &mut kids), LumenStatus::Ok);
        assert_eq!(kids.len, 2);
        lumen_nodelist_free(kids);

        let mut closest: LumenNode = 0;
        assert_eq!(
            lumen_node_closest(save_h, sel_list.as_ptr(), &mut closest),
            LumenStatus::Ok
        );
        assert_eq!(closest, parent);

        // document + liveness.
        let mut doc: LumenNode = 0;
        assert_eq!(lumen_document(&mut doc), LumenStatus::Ok);
        assert!(doc != 0);
        let mut valid: std::ffi::c_int = -1;
        assert_eq!(lumen_node_valid(save_h, &mut valid), LumenStatus::Ok);
        assert_eq!(valid, 1);
        assert_eq!(lumen_node_valid(0, &mut valid), LumenStatus::Ok);
        assert_eq!(valid, 0);
    }
}

/// The write side over the C-ABI: a `create` -> `append` -> `set_attr` chain
/// queues the right commands on the external DOM bus (in issue order) for
/// the runtime to drain. No app runs here, so we assert the queued commands
/// rather than the applied tree (the applied path is covered by the
/// headless runtime test).
#[test]
fn c_abi_dom_mutation_round_trip() {
    use lumen_script::ScriptCommand;
    let _bus = BUS.lock().unwrap_or_else(|e| e.into_inner());
    // Clear anything a prior test left on the bus.
    let _ = lumen_script::node_query::drain_external_dom_commands();

    let tag = CString::new("button").unwrap();
    let name = CString::new("role").unwrap();
    let value = CString::new("submit").unwrap();

    let parent: LumenNode = 42; // stand-in parent handle
    let mut child: LumenNode = 0;
    unsafe {
        assert_eq!(
            lumen_document_create(tag.as_ptr(), &mut child),
            LumenStatus::Ok
        );
        assert!(child != 0, "create returns a reserved handle synchronously");
        assert_eq!(lumen_node_append(parent, child), LumenStatus::Ok);
        assert_eq!(
            lumen_node_set_attr(child, name.as_ptr(), value.as_ptr()),
            LumenStatus::Ok
        );
    }

    let cmds = lumen_script::node_query::drain_external_dom_commands();
    assert_eq!(cmds.len(), 3, "create + append + set_attr");
    assert!(
        matches!(&cmds[0], ScriptCommand::Spawn { tag, reserved } if tag == "button" && *reserved == child)
    );
    assert!(
        matches!(&cmds[1], ScriptCommand::Insert { parent: p, node, before } if *p == parent && *node == child && *before == 0)
    );
    assert!(
        matches!(&cmds[2], ScriptCommand::SetAttr { node, name, value } if *node == child && name == "role" && value == "submit")
    );

    // The ABI advertises the write-side minor.
    assert_eq!((lumen_abi_version() >> 8) & 0xFF, LUMEN_ABI_MINOR);
}

/// Reads over the C ABI see the writes queued before them: an appended
/// child is counted, its text reads back, a removed node is gone, and
/// `lumen_get_by_id` finds an element created and appended a call earlier.
#[test]
fn c_abi_reads_see_queued_writes() {
    let _bus = BUS.lock().unwrap_or_else(|e| e.into_inner());
    let dom = lumen_core::node::AppDom::default();
    let _dom = dom.enter();
    let mut w = World::new();
    let root = w.spawn_empty().id();
    let column = w.spawn_empty().id();
    let save = w.spawn_empty().id();
    dom.publish_index(DomIndex::build(vec![
        rec(root, "root", Some("app"), &["app"], None, &[column]),
        rec(
            column,
            "column",
            Some("list"),
            &["list"],
            Some(root),
            &[save],
        ),
        rec(save, "button", Some("save"), &["row"], Some(column), &[]),
    ]));
    let column_h = lumen_core::node::NodeHandle::new(column).pack();
    let save_h = lumen_core::node::NodeHandle::new(save).pack();

    let children = |node: LumenNode| -> Vec<LumenNode> {
        unsafe {
            let mut list = std::mem::zeroed::<LumenNodeList>();
            assert_eq!(lumen_node_children(node, &mut list), LumenStatus::Ok);
            let out = (0..list.len).map(|i| *list.ptr.add(i)).collect();
            lumen_nodelist_free(list);
            out
        }
    };
    let attr = |node: LumenNode, key: &str| -> Option<String> {
        unsafe {
            let mut list = std::mem::zeroed::<LumenKVList>();
            assert_eq!(lumen_node_attrs(node, &mut list), LumenStatus::Ok);
            let found = (0..list.len).find_map(|i| {
                let kv = &*list.ptr.add(i);
                let k = std::ffi::CStr::from_ptr(kv.key).to_str().unwrap();
                (k == key).then(|| {
                    std::ffi::CStr::from_ptr(kv.value)
                        .to_str()
                        .unwrap()
                        .to_string()
                })
            });
            lumen_kvlist_free(list);
            found
        }
    };

    let tag = CString::new("label").unwrap();
    let id = CString::new("id").unwrap();
    let fresh = CString::new("fresh").unwrap();
    let text = CString::new("Row 2").unwrap();
    unsafe {
        let mut row: LumenNode = 0;
        assert_eq!(
            lumen_document_create(tag.as_ptr(), &mut row),
            LumenStatus::Ok
        );
        assert_eq!(
            lumen_node_set_attr(row, id.as_ptr(), fresh.as_ptr()),
            LumenStatus::Ok
        );
        assert_eq!(lumen_node_append(column_h, row), LumenStatus::Ok);
        assert_eq!(lumen_node_set_text(row, text.as_ptr()), LumenStatus::Ok);

        assert_eq!(children(column_h), [save_h, row]);
        assert_eq!(attr(row, "text").as_deref(), Some("Row 2"));
        let mut found: LumenNode = 0;
        assert_eq!(lumen_get_by_id(fresh.as_ptr(), &mut found), LumenStatus::Ok);
        assert_eq!(found, row);

        assert_eq!(lumen_node_remove(save_h), LumenStatus::Ok);
        let mut valid: std::ffi::c_int = -1;
        assert_eq!(lumen_node_valid(save_h, &mut valid), LumenStatus::Ok);
        assert_eq!(valid, 0, "a removed node is gone at once");
        assert_eq!(children(column_h), [row]);
    }
    // Leave nothing on the process-wide bus for the other tests.
    let _ = lumen_script::node_query::drain_external_dom_commands();
}
