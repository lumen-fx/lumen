//! Host-neutral read side of the dynamic DOM API: selector queries,
//! `get_by_id`, and traversal over the per-tick [`DomIndex`] snapshot.
//!
//! Script hosts and the C-ABI all funnel
//! through these functions. Handles cross the boundary as a packed `u64`
//! ([`NodeHandle::pack`]); candela, whose value type is `i32`, interns the
//! handle into the process-global side-table instead (see
//! `lumen_core::node::intern_node`).
//!
//! Selector matching reuses the cascade matcher in `lumen-ir`; there is
//! no second selector engine. A query walks each snapshot record's
//! ancestor chain (root-first) and applies
//! [`lumen_ir::css::selector_matches`]. Sibling combinators (`+`, `~`)
//! inherit the matcher's conservative-fail behavior.

use lumen_core::node::{
    DomIndex, DomRecord, DomStates, NodeHandle, dom_index_snapshot, dom_slot, dom_slot_for_write,
    dom_states_snapshot,
};
use lumen_ir::css::AncestorInfo;

use bevy_ecs::entity::Entity;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use crate::ScriptCommand;
use crate::dom_overlay::{view, view_entity};

/// Host-neutral packed node handle. `0` is reserved for "no node".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeRef(pub u64);

impl NodeRef {
    /// The null handle (`0`), meaning "no node".
    pub const NONE: NodeRef = NodeRef(0);

    /// Wrap an entity as a packed handle.
    pub fn from_entity(entity: Entity) -> Self {
        Self(NodeHandle::new(entity).pack())
    }

    /// Decode to an entity, or `None` for the null / invalid handle or a
    /// reserved spawn token (which has no entity until command-drain).
    pub fn entity(self) -> Option<Entity> {
        if self.0 == 0 || lumen_core::node::is_reserved_token(self.0) {
            return None;
        }
        NodeHandle::unpack(self.0).map(|h| h.entity)
    }
}

impl From<Entity> for NodeRef {
    fn from(e: Entity) -> Self {
        Self::from_entity(e)
    }
}

/// Materialized query result: packed handles in document order. Mirrors
/// the Bevy-flavored `NodeQuery` consumers the host types wrap.
#[derive(Debug, Clone, Default)]
pub struct NodeQueryResult {
    /// Matched handles, document order.
    pub nodes: Vec<u64>,
}

impl NodeQueryResult {
    /// Number of matches.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the result set is empty.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// First match in document order (`first()`).
    pub fn first(&self) -> Option<u64> {
        self.nodes.first().copied()
    }

    /// Match at `index` (`nth(i)`).
    pub fn nth(&self, index: usize) -> Option<u64> {
        self.nodes.get(index).copied()
    }

    /// Exactly-one match (Bevy `single()`): the sole handle, else an error
    /// naming the count.
    pub fn single(&self) -> Result<u64, String> {
        match self.nodes.len() {
            1 => Ok(self.nodes[0]),
            n => Err(format!(
                "query.single(): expected exactly 1 match, found {n}"
            )),
        }
    }

    /// Fallible one-or-none form (`get_single()`): the sole handle, or
    /// `None` for zero or many.
    pub fn get_single(&self) -> Option<u64> {
        if self.nodes.len() == 1 {
            Some(self.nodes[0])
        } else {
            None
        }
    }

    /// All handles as a slice (`iter()` / `collect()`).
    pub fn collect(&self) -> Vec<u64> {
        self.nodes.clone()
    }
}

/// Build the matcher's subject identity for a record, threading the real
/// sibling position so `:first-child` / `:nth-child` resolve.
fn subject_info(rec: &DomRecord) -> AncestorInfo {
    AncestorInfo::new(rec.tag.clone(), rec.classes.clone(), rec.id.clone())
        .with_position(record_position(rec))
}

/// The sibling position the DOM index recorded for `rec`.
pub(crate) fn record_position(rec: &DomRecord) -> lumen_ir::css::SiblingPosition {
    lumen_ir::css::SiblingPosition::new(rec.child_index, rec.sibling_count)
}

/// Root-first ancestor identities for `entity` (excluding itself).
pub(crate) fn ancestor_infos(index: &DomIndex, entity: Entity) -> Vec<AncestorInfo> {
    let mut chain: Vec<AncestorInfo> = index
        .ancestors(entity)
        .into_iter()
        .filter_map(|e| index.record(e).map(subject_info))
        .collect();
    chain.reverse();
    chain
}

/// Does `entity` match any selector in `selectors`? A state pseudo-class
/// tests the live state in `states`, for the element and each ancestor.
fn matches_any(
    index: &DomIndex,
    states: &DomStates,
    entity: Entity,
    selectors: &[lumen_ir::css::SelectorBuf],
) -> bool {
    let Some(rec) = index.record(entity) else {
        return false;
    };
    let subject = subject_info(rec).with_state(states.get(entity));
    let mut ancestors: Vec<AncestorInfo> = index
        .ancestors(entity)
        .into_iter()
        .filter_map(|e| Some(subject_info(index.record(e)?).with_state(states.get(e))))
        .collect();
    ancestors.reverse();
    selectors
        .iter()
        .any(|sel| lumen_ir::css::selector_matches(sel, &subject, &ancestors))
}

/// Run a selector query against `index`, returning matched entities in
/// document order; a state pseudo-class such as `:hover` tests `states`.
/// Errors carry the selector parse message.
pub fn query_entities(
    index: &DomIndex,
    states: &DomStates,
    selector: &str,
) -> Result<Vec<Entity>, String> {
    let selectors = lumen_ir::css::parse_selector_list(selector)?;
    let mut hits: Vec<(u32, Entity)> = Vec::new();
    for rec in index.records() {
        if matches_any(index, states, rec.entity, &selectors) {
            hits.push((rec.doc_order, rec.entity));
        }
    }
    lumen_core::order::sort_by_rank(&mut hits, |(order, _)| u64::from(*order));
    Ok(hits.into_iter().map(|(_, e)| e).collect())
}

/// Walk from `start` up the ancestor chain (including `start`) and return
/// the nearest element matching `selector` (`node.closest(sel)`).
pub fn closest_entity(
    index: &DomIndex,
    states: &DomStates,
    start: Entity,
    selector: &str,
) -> Result<Option<Entity>, String> {
    let selectors = lumen_ir::css::parse_selector_list(selector)?;
    let mut cur = Some(start);
    while let Some(e) = cur {
        if matches_any(index, states, e, &selectors) {
            return Ok(Some(e));
        }
        cur = index.parent(e);
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Entry points (what the hosts and the C-ABI call). Each reads the current
// per-tick snapshot with the writes queued since replayed over it
// (`crate::dom_overlay`), and returns packed handles.
// ---------------------------------------------------------------------------

/// `query(sel)`: run against the current tree, packed handles.
pub fn run_query(selector: &str) -> Result<NodeQueryResult, String> {
    let index = view().index;
    let nodes = query_entities(&index, &dom_states_snapshot(), selector)?
        .into_iter()
        .map(|e| NodeHandle::new(e).pack())
        .collect();
    Ok(NodeQueryResult { nodes })
}

/// `get_by_id(id)`: fast id path, packed handle or `None`.
pub fn run_get_by_id(id: &str) -> Option<u64> {
    view()
        .index
        .get_by_id(id)
        .map(|e| NodeHandle::new(e).pack())
}

/// `document()`: the root element as a packed handle.
pub fn run_document() -> Option<u64> {
    view().index.document().map(|e| NodeHandle::new(e).pack())
}

fn map_relation<F>(handle: u64, f: F) -> Option<u64>
where
    F: FnOnce(&DomIndex, Entity) -> Option<Entity>,
{
    let entity = view_entity(handle)?;
    let index = view().index;
    f(&index, entity).map(|e| NodeHandle::new(e).pack())
}

/// `node.parent()`.
pub fn node_parent(handle: u64) -> Option<u64> {
    map_relation(handle, |i, e| i.parent(e))
}

/// `node.first_child()`.
pub fn node_first_child(handle: u64) -> Option<u64> {
    map_relation(handle, |i, e| i.first_child(e))
}

/// `node.last_child()`.
pub fn node_last_child(handle: u64) -> Option<u64> {
    map_relation(handle, |i, e| i.last_child(e))
}

/// `node.next()`.
pub fn node_next(handle: u64) -> Option<u64> {
    map_relation(handle, |i, e| i.next_sibling(e))
}

/// `node.prev()`.
pub fn node_prev(handle: u64) -> Option<u64> {
    map_relation(handle, |i, e| i.prev_sibling(e))
}

/// `node.children()`: packed handles in document order.
pub fn node_children(handle: u64) -> Vec<u64> {
    let Some(entity) = view_entity(handle) else {
        return Vec::new();
    };
    view()
        .index
        .children(entity)
        .into_iter()
        .map(|e| NodeHandle::new(e).pack())
        .collect()
}

/// `node.closest(sel)`: nearest matching ancestor-or-self, packed handle.
pub fn node_closest(handle: u64, selector: &str) -> Result<Option<u64>, String> {
    let Some(entity) = view_entity(handle) else {
        return Ok(None);
    };
    let index = view().index;
    Ok(
        closest_entity(&index, &dom_states_snapshot(), entity, selector)?
            .map(|e| NodeHandle::new(e).pack()),
    )
}

/// `node.exists()` / `node_valid(h)`: whether the handle names an element
/// of the current tree: one the snapshot holds and no queued write removed,
/// or one created this tick. This is the read-side liveness check without a
/// live world.
pub fn node_valid(handle: u64) -> bool {
    view().entity(handle).is_some()
}

// ---------------------------------------------------------------------------
// Per-node detail snapshot + style context (the read-back side of the
// mutation API: text / attrs / inline / computed style). DomIndex carries
// tag / id / classes / hierarchy; text, generic attributes, and inline
// style live here, published each tick alongside the stylesheet + media so
// `computed_style` can re-run the cascade host-side without a live world.
// ---------------------------------------------------------------------------

/// Per-node detail carried in the snapshot, keyed by packed handle.
#[derive(Debug, Clone, Default)]
pub struct NodeDetail {
    /// The node's text content, if any.
    pub text: Option<String>,
    /// Generic attribute map (attrs with no typed component).
    pub attributes: Vec<(String, String)>,
    /// Inline-style overrides (`element.style`), ordered.
    pub inline_style: Vec<(String, String)>,
    /// Styling attributes from the node's markup, ordered. They rank
    /// above every stylesheet rule and below `inline_style`.
    pub markup_style: Vec<(String, String)>,
}

/// Snapshot of per-node details plus the cascade inputs `computed_style`
/// needs. Rebuilt and published by the runtime each tick.
#[derive(Default)]
pub struct DomDetails {
    nodes: HashMap<u64, NodeDetail>,
    sheet: Option<Arc<lumen_ir::css::Stylesheet>>,
    media: lumen_ir::css::MediaContext,
}

impl DomDetails {
    /// Build from a packed-handle-keyed detail map plus the live stylesheet
    /// and media context.
    pub fn new(
        nodes: HashMap<u64, NodeDetail>,
        sheet: Option<Arc<lumen_ir::css::Stylesheet>>,
        media: lumen_ir::css::MediaContext,
    ) -> Self {
        Self {
            nodes,
            sheet,
            media,
        }
    }

    pub(crate) fn detail(&self, handle: u64) -> Option<&NodeDetail> {
        self.nodes.get(&handle)
    }

    /// The live stylesheet the cascade re-resolver reads, if published.
    pub fn sheet(&self) -> Option<&Arc<lumen_ir::css::Stylesheet>> {
        self.sheet.as_ref()
    }

    /// The media context the cascade resolves `@media` against.
    pub fn media(&self) -> lumen_ir::css::MediaContext {
        self.media
    }

    /// The inline-style overrides published for `handle`, if any.
    pub fn inline_style_of(&self, handle: u64) -> Vec<(String, String)> {
        self.detail(handle)
            .map(|d| d.inline_style.clone())
            .unwrap_or_default()
    }

    /// The generic attribute map published for `handle`, if any.
    pub fn attributes_of(&self, handle: u64) -> Vec<(String, String)> {
        self.detail(handle)
            .map(|d| d.attributes.clone())
            .unwrap_or_default()
    }
}

/// The app's published detail snapshot, one per [`lumen_core::node::AppDom`].
#[derive(Default)]
struct DetailsSlot(RwLock<Arc<DomDetails>>);

/// Publish a freshly-built detail snapshot for cross-thread readers. The
/// runtime calls this each tick from the same system that publishes the
/// [`DomIndex`], with the app's DOM entered, so it lands in that app's
/// [`lumen_core::node::AppDom`]. The writes the details now carry leave the
/// read overlay.
pub fn publish_dom_details(details: DomDetails) {
    crate::dom_overlay::publish_details(|| {
        let slot = dom_slot_for_write::<DetailsSlot>();
        if let Ok(mut g) = slot.0.write() {
            *g = Arc::new(details);
        }
    });
}

/// Confirm the published detail snapshot still describes the tree, on a
/// tick the runtime found nothing to republish: the writes applied since
/// the last publish changed nothing it holds, and leave the read overlay.
pub fn confirm_dom_details() {
    crate::dom_overlay::publish_details(|| {});
}

/// Read the current detail snapshot (cheap `Arc` clone) of the app a lookup
/// on this thread reads; empty when there is none.
pub fn dom_details_snapshot() -> Arc<DomDetails> {
    dom_slot::<DetailsSlot>()
        .and_then(|slot| slot.0.read().ok().map(|g| g.clone()))
        .unwrap_or_else(|| Arc::new(DomDetails::default()))
}

/// `node.text()`: the node's current text content, or `None`.
pub fn node_text(handle: u64) -> Option<String> {
    view().detail(handle).and_then(|d| d.text.clone())
}

/// `node.get_attr(name)`. KNOWN attrs resolve from the index (`id`,
/// `class`, `text`); everything else from the generic attribute map.
pub fn node_get_attr(handle: u64, name: &str) -> Option<String> {
    match name {
        "id" => {
            let entity = view_entity(handle)?;
            view().index.record(entity).and_then(|r| r.id.clone())
        }
        "class" => {
            let entity = view_entity(handle)?;
            let classes = view().index.record(entity).map(|r| r.classes.clone())?;
            if classes.is_empty() {
                None
            } else {
                Some(classes.join(" "))
            }
        }
        "text" => node_text(handle),
        _ => view().detail(handle).and_then(|d| {
            d.attributes
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        }),
    }
}

/// The generic attribute map (attrs with no typed component) published for
/// `handle`, ordered. Backs the introspection `attrs()` getter.
pub fn attributes_of_handle(handle: u64) -> Vec<(String, String)> {
    view()
        .detail(handle)
        .map(|d| d.attributes.clone())
        .unwrap_or_default()
}

/// The inline-style overrides (`element.style`) of `handle`, ordered.
pub fn inline_style_of_handle(handle: u64) -> Vec<(String, String)> {
    view()
        .detail(handle)
        .map(|d| d.inline_style.clone())
        .unwrap_or_default()
}

/// `node.id()`: the node's stable id, or `None`.
pub fn node_id(handle: u64) -> Option<String> {
    node_get_attr(handle, "id")
}

/// `node.class_list().contains(class)`.
pub fn node_class_contains(handle: u64, class: &str) -> bool {
    let Some(entity) = view_entity(handle) else {
        return false;
    };
    view()
        .index
        .record(entity)
        .map(|r| r.classes.iter().any(|c| c == class))
        .unwrap_or(false)
}

/// `node.style_get(prop)`: the inline-style override for `prop`, or `None`.
pub fn node_style_get(handle: u64, property: &str) -> Option<String> {
    view().detail(handle).and_then(|d| {
        d.inline_style
            .iter()
            .find(|(k, _)| k == property)
            .map(|(_, v)| v.clone())
    })
}

/// `node.computed_style(prop)`: the value of `prop` after the full cascade
/// (stylesheet + inherited + inline). Reflects the last published tick:
/// a write issued this tick shows in `style_get` at once and here on the
/// next tick, after the restyle. Returns `None` for an unmodeled property or
/// an unknown node.
pub fn node_computed_style(handle: u64, property: &str) -> Option<String> {
    lumen_ir::css::computed_property(&resolved_attributes(handle), property)
}

/// The fully-cascaded [`Attributes`](lumen_ir::layout_ir::Attributes) for
/// `handle`: the element resolved from scratch the way a restyle resolves
/// it, from its tag, classes and id, its place in the live tree, and its own
/// markup and inline-style declarations, which outrank every rule. Shared by
/// `computed_style(prop)` and the full-map `computed_style()` introspection
/// getter. Reflects the last committed tick.
pub fn resolved_attributes(handle: u64) -> lumen_ir::layout_ir::Attributes {
    let details = dom_details_snapshot();
    // The element's own declarations: its markup's, then its inline
    // style's, so the inline tier wins.
    let declarations = |handle: u64| -> Vec<(String, String)> {
        details
            .detail(handle)
            .map(|d| {
                d.markup_style
                    .iter()
                    .chain(&d.inline_style)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    };
    let resolved = NodeRef(handle).entity().and_then(|entity| {
        let sheet = details.sheet.as_ref()?;
        let index = dom_index_snapshot();
        let rec = index.record(entity)?;
        let subject = subject_info(rec).with_declarations(declarations(handle));
        // An ancestor's own declarations reach this element through what
        // it inherits.
        let mut ancestors: Vec<AncestorInfo> = index
            .ancestors(entity)
            .into_iter()
            .filter_map(|e| {
                let info = subject_info(index.record(e)?);
                Some(info.with_declarations(declarations(NodeHandle::new(e).pack())))
            })
            .collect();
        ancestors.reverse();
        Some(lumen_ir::css::resolve_element(
            &subject,
            sheet,
            &details.media,
            &ancestors,
        ))
    });
    // Without a stylesheet, or for a node not in the index, the element's
    // own declarations are all there is.
    resolved.unwrap_or_else(|| {
        let mut attrs = lumen_ir::layout_ir::Attributes::default();
        for (prop, value) in declarations(handle) {
            let _ = lumen_ir::css::apply_inline_declaration(&prop, &value, &mut attrs);
        }
        attrs
    })
}

// ---------------------------------------------------------------------------
// Focus / hover mirror for `document.focused()` / `document.hovered()`.
// The runtime publishes the current targets each tick; hosts read them as
// packed handles.
// ---------------------------------------------------------------------------

/// The app's focused and hovered elements (packed handles).
#[derive(Default)]
struct FocusSlot(RwLock<(Option<u64>, Option<u64>)>);

/// The published focus and hover targets of the app a lookup on this thread
/// reads.
fn focus_state() -> (Option<u64>, Option<u64>) {
    dom_slot::<FocusSlot>()
        .and_then(|slot| slot.0.read().ok().map(|g| *g))
        .unwrap_or_default()
}

/// Publish the current focus / hover targets (packed handles). The runtime
/// calls this each tick, with the app's DOM entered.
pub fn publish_focus(focused: Option<u64>, hovered: Option<u64>) {
    let slot = dom_slot_for_write::<FocusSlot>();
    if let Ok(mut g) = slot.0.write() {
        *g = (focused, hovered);
    }
}

/// `document.focused()`: the focused node handle, or `None`.
pub fn focused_node() -> Option<u64> {
    focus_state().0
}

/// `document.hovered()`: the innermost node under the pointer (packed
/// handle), or `None`. Its ancestors count as hovered for `:hover`, but
/// this names the hit target alone, like `event.target`.
pub fn hovered_node() -> Option<u64> {
    focus_state().1
}

// ---------------------------------------------------------------------------
// External DOM command bus. Fire-and-forget mutation commands issued from
// outside a script tick (the C-ABI, the Rust SDK) queue here; the runtime
// drains them into `ScriptCommandEvent` each tick so they flow through the
// same applier as script-issued mutations. Script hosts push into their
// own per-host sink and do not use this bus.
// ---------------------------------------------------------------------------

static DOM_CMD_QUEUE: OnceLock<Mutex<Vec<ScriptCommand>>> = OnceLock::new();

fn dom_cmd_queue() -> &'static Mutex<Vec<ScriptCommand>> {
    DOM_CMD_QUEUE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Enqueue a mutation command from a non-script surface (C-ABI / SDK).
/// Returns `false` only if the process-global lock is poisoned.
pub fn push_external_dom_command(cmd: ScriptCommand) -> bool {
    crate::dom_overlay::stage(&cmd);
    match dom_cmd_queue().lock() {
        Ok(mut q) => {
            q.push(cmd);
            true
        }
        Err(_) => false,
    }
}

/// Whether external DOM commands are queued that no tick has drained yet:
/// ones pushed after this tick's drain, by a system the schedule ran after
/// it.
pub fn external_dom_commands_pending() -> bool {
    dom_cmd_queue().lock().is_ok_and(|q| !q.is_empty())
}

/// Drain all queued external DOM commands (FIFO). Called by the runtime
/// once per tick.
pub fn drain_external_dom_commands() -> Vec<ScriptCommand> {
    dom_cmd_queue()
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Host-neutral mutation builders. Each mints any reserved token and returns
// the ScriptCommand for the caller to push into its sink (script hosts) or
// the external bus (C-ABI / SDK). The returned handle is what the fluent
// chain keeps addressing.
// ---------------------------------------------------------------------------

/// `create(tag)`: mint a reserved token and the backing [`ScriptCommand`].
/// Returns `(handle, command)`; the handle is valid for the whole tick.
pub fn build_spawn(tag: &str) -> (u64, ScriptCommand) {
    let reserved = lumen_core::node::reserve_node_token();
    (
        reserved,
        ScriptCommand::Spawn {
            tag: tag.to_string(),
            reserved,
        },
    )
}

/// `source.clone_deep()`: mint a reserved token for the clone root and the
/// backing [`ScriptCommand`].
pub fn build_clone(source: u64) -> (u64, ScriptCommand) {
    let reserved = lumen_core::node::reserve_node_token();
    (reserved, ScriptCommand::CloneNode { source, reserved })
}

/// Instantiate the fragment `key`: mint a reserved token for the instance
/// root and the backing [`ScriptCommand`]. `args` binds parameters,
/// `children` fills slots with nodes that already exist.
pub fn build_spawn_fragment(
    key: &str,
    args: Vec<(String, String)>,
    children: Vec<(String, u64)>,
) -> (u64, ScriptCommand) {
    let reserved = lumen_core::node::reserve_node_token();
    (
        reserved,
        ScriptCommand::SpawnFragment {
            key: key.to_string(),
            args,
            children,
            reserved,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::world::World;
    use lumen_core::node::{DomRecord, publish_dom_index};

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

    fn fixture() -> (DomIndex, Entity, Entity, Entity, Entity) {
        let mut w = World::new();
        let root = w.spawn_empty().id();
        let card = w.spawn_empty().id();
        let save = w.spawn_empty().id();
        let cancel = w.spawn_empty().id();
        let idx = DomIndex::build(vec![
            rec(root, "root", Some("app"), &["app"], None, &[card]),
            rec(card, "div", None, &["card"], Some(root), &[save, cancel]),
            rec(save, "button", Some("save"), &["row"], Some(card), &[]),
            rec(cancel, "button", Some("cancel"), &["row"], Some(card), &[]),
        ]);
        (idx, root, card, save, cancel)
    }

    /// A state pseudo-class tests the live state, on the subject and on each
    /// ancestor a selector steps through; with no state recorded nothing is
    /// in one.
    #[test]
    fn a_state_pseudo_class_follows_the_live_state() {
        use lumen_core::node::ElementState as S;
        let (idx, root, card, save, cancel) = fixture();
        for sel in [":hover", ":focus", ":active", ":checked", ":disabled"] {
            assert!(
                query_entities(&idx, &DomStates::default(), sel)
                    .unwrap()
                    .is_empty(),
                "{sel} matches nothing while nothing is in that state"
            );
        }
        let states = DomStates::new([
            (root, S::HOVER),
            (card, S::HOVER),
            (save, S::HOVER | S::ACTIVE),
            (cancel, S::FOCUS | S::FOCUS_VISIBLE),
        ]);
        let query = |sel: &str| query_entities(&idx, &states, sel).unwrap();
        assert_eq!(query(":hover"), [root, card, save]);
        assert_eq!(query(".card:hover > :active"), [save]);
        assert_eq!(query(":focus"), [cancel]);
        assert_eq!(query(":focus-visible"), [cancel]);
        assert_eq!(query("button:not(:hover)"), [cancel]);
        assert_eq!(
            closest_entity(&idx, &states, cancel, ":hover").unwrap(),
            Some(card)
        );
    }

    #[test]
    fn query_by_id_class_and_descendant() {
        let (idx, _root, _card, save, cancel) = fixture();
        assert_eq!(
            query_entities(&idx, &DomStates::default(), "#save").unwrap(),
            vec![save]
        );
        assert_eq!(
            query_entities(&idx, &DomStates::default(), ".row").unwrap(),
            vec![save, cancel]
        );
        assert_eq!(
            query_entities(&idx, &DomStates::default(), ".card button").unwrap(),
            vec![save, cancel]
        );
        assert_eq!(
            query_entities(&idx, &DomStates::default(), ".card > .row").unwrap(),
            vec![save, cancel]
        );
        assert!(
            query_entities(&idx, &DomStates::default(), ".nope")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn closest_walks_up() {
        let (idx, root, card, save, _cancel) = fixture();
        assert_eq!(
            closest_entity(&idx, &DomStates::default(), save, ".card").unwrap(),
            Some(card)
        );
        assert_eq!(
            closest_entity(&idx, &DomStates::default(), save, ".app").unwrap(),
            Some(root)
        );
        assert_eq!(
            closest_entity(&idx, &DomStates::default(), save, ".row").unwrap(),
            Some(save)
        );
        assert_eq!(
            closest_entity(&idx, &DomStates::default(), save, ".none").unwrap(),
            None
        );
    }

    #[test]
    fn snapshot_entry_points_and_liveness() {
        let _dom = lumen_core::node::AppDom::default().enter();
        let (idx, root, card, save, cancel) = fixture();
        publish_dom_index(idx);
        let q = run_query(".row").unwrap();
        assert_eq!(q.len(), 2);
        assert!(q.single().is_err());
        let one = run_query("#save").unwrap();
        assert_eq!(one.single().unwrap(), NodeHandle::new(save).pack());
        assert_eq!(
            run_get_by_id("cancel"),
            Some(NodeHandle::new(cancel).pack())
        );
        assert_eq!(run_document(), Some(NodeHandle::new(root).pack()));
        let save_h = NodeHandle::new(save).pack();
        assert_eq!(node_next(save_h), Some(NodeHandle::new(cancel).pack()));
        assert_eq!(node_parent(save_h), Some(NodeHandle::new(card).pack()));
        assert_eq!(node_children(NodeHandle::new(card).pack()).len(), 2);
        assert_eq!(
            node_closest(save_h, ".app").unwrap(),
            Some(NodeHandle::new(root).pack())
        );
        assert!(node_valid(save_h));
        assert!(!node_valid(0));
    }
}
