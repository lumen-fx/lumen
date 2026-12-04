//! Reads that see their own writes.
//!
//! A DOM write from a script or the C ABI is a [`ScriptCommand`] the applier
//! runs later in the tick, and a read answers from the snapshot the tick
//! published before the handlers ran. Left at that, a handler that appends a
//! child and then counts the children reads one behind. So every write a
//! reader could see is also staged here, in the app's [`AppDom`], and a read
//! answers from the snapshot with the staged writes replayed over it: the
//! tree as it will be once the applier has run, the way a browser answers.
//!
//! A staged write stays in the overlay until the snapshot carries it: the
//! applier marks the writes it ran, and the next publish of the index (and,
//! where the platform publishes one, of the node details) retires them, under
//! the same lock a read takes, so no read sees a write twice or not at all.
//! A write the applier never runs (its host dropped it) expires after a few
//! publishes.
//!
//! What the overlay answers is the tree and what is written onto its nodes:
//! structure, tag, id, classes, text, attributes and inline style. Anything a
//! restyle or a layout derives (computed style, geometry) still reads the
//! last published snapshot and catches up on the next tick. A fragment
//! instance and `set_inner_markup` build their nodes in the applier, so their
//! subtrees appear on the next tick; a clone shows its own node at once and
//! its subtree on the next tick.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use bevy_ecs::entity::Entity;
use lumen_core::node::{AppDom, DomIndex, DomRecord, dom_index_snapshot, dom_slot};

use crate::ScriptCommand;
use crate::node_query::{DomDetails, NodeDetail, dom_details_snapshot};

/// Index publishes an unapplied write survives before it is dropped. Every
/// write the applier will run, runs within the tick after it was staged, so
/// this only clears out writes nothing is going to apply.
const UNAPPLIED_PASSES: u8 = 3;

/// One app's staged writes, kept in its [`AppDom`].
#[derive(Default)]
pub(crate) struct OverlaySlot(Mutex<Overlay>);

impl OverlaySlot {
    fn lock(&self) -> MutexGuard<'_, Overlay> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Default)]
struct Overlay {
    writes: Vec<Staged>,
    /// Bumped whenever what a read would answer can change.
    version: u64,
    /// Whether this app publishes node details at all. A browser page does
    /// not, so there a write leaves the overlay once the index carries it.
    details_published: bool,
    cache: Option<Cached>,
}

struct Staged {
    op: DomOp,
    /// The applier ran it; the snapshot carries it after the next publish.
    applied: bool,
    /// The index published since it was applied carries it.
    index_current: bool,
    /// The details published since it was applied carry it.
    details_current: bool,
    /// Index publishes seen while unapplied.
    passes: u8,
}

impl Staged {
    fn index_active(&self) -> bool {
        self.op.touches_index() && !(self.applied && self.index_current)
    }

    fn details_active(&self) -> bool {
        self.op.touches_details() && !(self.applied && self.details_current)
    }

    fn retired(&self, details_published: bool) -> bool {
        if !self.applied {
            return self.passes >= UNAPPLIED_PASSES;
        }
        let index_done = !self.op.touches_index() || self.index_current;
        let details_done = !self.op.touches_details() || self.details_current || !details_published;
        index_done && details_done
    }
}

impl Overlay {
    fn retire(&mut self) {
        let published = self.details_published;
        let before = self.writes.len();
        self.writes.retain(|w| !w.retired(published));
        if self.writes.len() != before {
            self.version += 1;
        }
    }
}

struct Cached {
    version: u64,
    index: Arc<DomIndex>,
    details: Arc<DomDetails>,
    view: View,
}

/// The tree a read answers from: the published snapshot with the staged
/// writes replayed over it.
#[derive(Clone)]
pub(crate) struct View {
    /// The element tree.
    pub(crate) index: Arc<DomIndex>,
    details: Arc<DomDetails>,
    /// Node details the staged writes changed, keyed by packed handle.
    overrides: Option<Arc<HashMap<u64, NodeDetail>>>,
}

impl View {
    /// The node's details: text, attributes, inline style.
    pub(crate) fn detail(&self, handle: u64) -> Option<&NodeDetail> {
        self.overrides
            .as_ref()
            .and_then(|o| o.get(&handle))
            .or_else(|| self.details.detail(handle))
    }

    /// The element `handle` names in this view: a live element's handle or
    /// the token of one created in this tick.
    pub(crate) fn entity(&self, handle: u64) -> Option<Entity> {
        view_entity(handle).filter(|e| self.index.record(*e).is_some())
    }
}

/// The entity a handle packs, a created node's token included (a token packs
/// as an entity no live one has). `None` for the null handle.
pub(crate) fn view_entity(handle: u64) -> Option<Entity> {
    if handle == 0 {
        return None;
    }
    Entity::try_from_bits(handle)
}

/// The tree a read answers from, for the app a lookup on this thread reads.
pub(crate) fn view() -> View {
    let Some(slot) = dom_slot::<OverlaySlot>() else {
        return View {
            index: dom_index_snapshot(),
            details: dom_details_snapshot(),
            overrides: None,
        };
    };
    let mut overlay = slot.lock();
    // Read under the overlay's lock: a publish swaps the snapshot and
    // retires the writes it carries under the same lock.
    let index = dom_index_snapshot();
    let details = dom_details_snapshot();
    if overlay.writes.is_empty() {
        return View {
            index,
            details,
            overrides: None,
        };
    }
    if let Some(c) = &overlay.cache
        && c.version == overlay.version
        && Arc::ptr_eq(&c.index, &index)
        && Arc::ptr_eq(&c.details, &details)
    {
        return c.view.clone();
    }
    let view = replay(&index, &details, &overlay.writes);
    overlay.cache = Some(Cached {
        version: overlay.version,
        index,
        details,
        view: view.clone(),
    });
    view
}

/// Stage a write so reads see it before the applier runs it. Every producer
/// of DOM commands calls this beside queueing the command: the script hosts,
/// the external bus the C ABI and the SDKs push to. A command a read cannot
/// observe is ignored.
pub fn stage(cmd: &ScriptCommand) {
    let Some(op) = DomOp::from_command(cmd) else {
        return;
    };
    let slot = lumen_core::node::dom_slot_for_write::<OverlaySlot>();
    let mut overlay = slot.lock();
    overlay.writes.push(Staged {
        op,
        applied: false,
        index_current: false,
        details_current: false,
        passes: 0,
    });
    overlay.version += 1;
}

/// Mark the writes the applier is running: each command retires the first
/// staged write that matches it once the snapshot carries it.
pub fn mark_applied(dom: &AppDom, commands: &[ScriptCommand]) {
    let slot = dom.slot::<OverlaySlot>();
    let mut overlay = slot.lock();
    if overlay.writes.is_empty() {
        return;
    }
    for cmd in commands {
        let Some(op) = DomOp::from_command(cmd) else {
            continue;
        };
        if let Some(w) = overlay.writes.iter_mut().find(|w| !w.applied && w.op == op) {
            w.applied = true;
        }
    }
}

/// Publish the app's index, or confirm the published one still describes
/// the tree when `index` is `None`, and retire the writes it now carries.
/// Runs once a tick, before the handlers.
pub fn publish_index(dom: &AppDom, index: Option<DomIndex>) {
    let slot = dom.slot::<OverlaySlot>();
    let mut overlay = slot.lock();
    if let Some(index) = index {
        dom.publish_index(index);
    }
    for w in &mut overlay.writes {
        if w.applied {
            w.index_current = true;
        } else {
            w.passes = w.passes.saturating_add(1);
        }
    }
    overlay.retire();
}

/// Run a publish of the node details (`publish`, with the app's DOM entered),
/// then retire the writes the published details carry.
pub(crate) fn publish_details(publish: impl FnOnce()) {
    let slot = lumen_core::node::dom_slot_for_write::<OverlaySlot>();
    let mut overlay = slot.lock();
    publish();
    overlay.details_published = true;
    for w in &mut overlay.writes {
        if w.applied {
            w.details_current = true;
        }
    }
    overlay.retire();
}

/// A write a read can observe, in the form the overlay replays it.
#[derive(Clone, Debug, PartialEq)]
enum DomOp {
    Spawn {
        tag: String,
        token: u64,
    },
    Clone {
        source: u64,
        token: u64,
    },
    Insert {
        parent: u64,
        node: u64,
        before: u64,
    },
    Replace {
        old: u64,
        new: u64,
    },
    Remove {
        node: u64,
    },
    Text {
        node: u64,
        text: String,
    },
    Attr {
        node: u64,
        name: String,
        value: Option<String>,
    },
    ClassList {
        target_id: String,
        classes: String,
    },
    Class {
        node: u64,
        class: String,
        edit: ClassEdit,
    },
    Style {
        node: u64,
        name: String,
        value: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ClassEdit {
    Add,
    Remove,
    Toggle,
}

impl DomOp {
    fn from_command(cmd: &ScriptCommand) -> Option<Self> {
        Some(match cmd {
            ScriptCommand::Spawn { tag, reserved } => DomOp::Spawn {
                tag: tag.clone(),
                token: *reserved,
            },
            ScriptCommand::CloneNode { source, reserved } => DomOp::Clone {
                source: *source,
                token: *reserved,
            },
            ScriptCommand::Insert {
                parent,
                node,
                before,
            } => DomOp::Insert {
                parent: *parent,
                node: *node,
                before: *before,
            },
            ScriptCommand::ReplaceWith { old, new } => DomOp::Replace {
                old: *old,
                new: *new,
            },
            ScriptCommand::RemoveNode { node } => DomOp::Remove { node: *node },
            ScriptCommand::SetNodeText { node, text } => DomOp::Text {
                node: *node,
                text: text.clone(),
            },
            // `disabled` lands on a state, not on the attribute map a read
            // answers from.
            ScriptCommand::SetAttr { name, .. } | ScriptCommand::RemoveAttr { name, .. }
                if name == "disabled" =>
            {
                return None;
            }
            ScriptCommand::SetAttr { node, name, value } => DomOp::Attr {
                node: *node,
                name: name.clone(),
                value: Some(value.clone()),
            },
            ScriptCommand::RemoveAttr { node, name } => DomOp::Attr {
                node: *node,
                name: name.clone(),
                value: None,
            },
            ScriptCommand::SetClasses { target_id, classes } => DomOp::ClassList {
                target_id: target_id.clone(),
                classes: classes.clone(),
            },
            ScriptCommand::ClassAdd { node, class } => DomOp::Class {
                node: *node,
                class: class.clone(),
                edit: ClassEdit::Add,
            },
            ScriptCommand::ClassRemove { node, class } => DomOp::Class {
                node: *node,
                class: class.clone(),
                edit: ClassEdit::Remove,
            },
            ScriptCommand::ClassToggle { node, class } => DomOp::Class {
                node: *node,
                class: class.clone(),
                edit: ClassEdit::Toggle,
            },
            ScriptCommand::SetStyleProp { node, name, value } => DomOp::Style {
                node: *node,
                name: name.clone(),
                value: Some(value.clone()),
            },
            ScriptCommand::RemoveStyleProp { node, name } => DomOp::Style {
                node: *node,
                name: name.clone(),
                value: None,
            },
            _ => return None,
        })
    }

    /// Whether it changes what the index holds: the tree, a tag, an id, the
    /// classes.
    fn touches_index(&self) -> bool {
        match self {
            DomOp::Spawn { .. }
            | DomOp::Clone { .. }
            | DomOp::Insert { .. }
            | DomOp::Replace { .. }
            | DomOp::Remove { .. }
            | DomOp::ClassList { .. }
            | DomOp::Class { .. } => true,
            DomOp::Attr { name, .. } => name == "id" || name == "class",
            DomOp::Text { .. } | DomOp::Style { .. } => false,
        }
    }

    /// Whether it changes a node's details: text, attributes, inline style.
    fn touches_details(&self) -> bool {
        match self {
            DomOp::Clone { .. } | DomOp::Text { .. } | DomOp::Style { .. } => true,
            DomOp::Attr { name, .. } => name != "id" && name != "class",
            _ => false,
        }
    }
}

/// Replay `writes` over the snapshot.
fn replay(index: &Arc<DomIndex>, details: &Arc<DomDetails>, writes: &[Staged]) -> View {
    let mut tree = writes
        .iter()
        .any(Staged::index_active)
        .then(|| Tree::new(index));
    let mut overrides: HashMap<u64, NodeDetail> = HashMap::new();
    let detail_of = |overrides: &HashMap<u64, NodeDetail>, h: u64| -> NodeDetail {
        overrides
            .get(&h)
            .cloned()
            .or_else(|| details.detail(h).cloned())
            .unwrap_or_default()
    };
    for w in writes {
        if w.index_active()
            && let Some(tree) = tree.as_mut()
        {
            tree.apply(&w.op);
        }
        if !w.details_active() {
            continue;
        }
        match &w.op {
            DomOp::Clone { source, token } => {
                let copy = detail_of(&overrides, *source);
                overrides.insert(*token, copy);
            }
            DomOp::Text { node, text } => {
                let mut d = detail_of(&overrides, *node);
                d.text = Some(text.clone());
                overrides.insert(*node, d);
            }
            DomOp::Attr { node, name, value } => {
                let mut d = detail_of(&overrides, *node);
                if name == "text" {
                    d.text = value.clone();
                } else {
                    set_pair(&mut d.attributes, name, value.as_deref());
                }
                overrides.insert(*node, d);
            }
            DomOp::Style { node, name, value } => {
                let mut d = detail_of(&overrides, *node);
                set_pair(&mut d.inline_style, name, value.as_deref());
                overrides.insert(*node, d);
            }
            _ => {}
        }
    }
    View {
        index: tree.map_or_else(|| index.clone(), |t| Arc::new(t.build())),
        details: details.clone(),
        overrides: (!overrides.is_empty()).then(|| Arc::new(overrides)),
    }
}

/// Set `name` to `value` in an ordered pair list, or remove it for `None`.
fn set_pair(pairs: &mut Vec<(String, String)>, name: &str, value: Option<&str>) {
    match value {
        Some(v) => match pairs.iter_mut().find(|(k, _)| k == name) {
            Some(pair) => pair.1 = v.to_string(),
            None => pairs.push((name.to_string(), v.to_string())),
        },
        None => pairs.retain(|(k, _)| k != name),
    }
}

/// The snapshot's records, open for edits, keyed by packed handle.
struct Tree {
    records: HashMap<u64, DomRecord>,
    /// The document root the snapshot named, for `set_root_class`.
    document: Option<u64>,
}

impl Tree {
    fn new(index: &DomIndex) -> Self {
        Self {
            records: index
                .records()
                .iter()
                .map(|r| (r.entity.to_bits(), r.clone()))
                .collect(),
            document: index.document().map(Entity::to_bits),
        }
    }

    fn build(self) -> DomIndex {
        DomIndex::build(self.records.into_values().collect())
    }

    fn apply(&mut self, op: &DomOp) {
        match op {
            DomOp::Spawn { tag, token } => self.create(*token, tag.clone(), None, Vec::new()),
            DomOp::Clone { source, token } => {
                if let Some(src) = self.records.get(source) {
                    let (tag, id, classes) = (src.tag.clone(), src.id.clone(), src.classes.clone());
                    self.create(*token, tag, id, classes);
                }
            }
            DomOp::Insert {
                parent,
                node,
                before,
            } => self.insert(*parent, *node, *before),
            DomOp::Replace { old, new } => {
                if old == new || !self.records.contains_key(new) {
                    return;
                }
                let place = self.parent_of(*old).and_then(|p| {
                    let at = self.records[&p]
                        .children
                        .iter()
                        .position(|c| c.to_bits() == *old)?;
                    Some((p, at))
                });
                if let Some((parent, _)) = place {
                    if self.is_ancestor(*new, parent) {
                        return;
                    }
                    self.detach(*new);
                    // `new` may have sat before `old` among the same children.
                    if let Some(at) = self.records[&parent]
                        .children
                        .iter()
                        .position(|c| c.to_bits() == *old)
                    {
                        self.attach(parent, *new, at);
                    }
                }
                self.remove(*old);
            }
            DomOp::Remove { node } => self.remove(*node),
            DomOp::Attr { node, name, value } => {
                if let Some(rec) = self.records.get_mut(node) {
                    match name.as_str() {
                        "id" => rec.id = value.clone(),
                        "class" => rec.classes = split_classes(value.as_deref().unwrap_or("")),
                        _ => {}
                    }
                }
            }
            DomOp::ClassList { target_id, classes } => {
                let classes = split_classes(classes);
                let targets: Vec<u64> = if target_id == "<root>" {
                    self.document.into_iter().collect()
                } else {
                    self.records
                        .iter()
                        .filter(|(_, r)| r.id.as_deref() == Some(target_id.as_str()))
                        .map(|(h, _)| *h)
                        .collect()
                };
                for h in targets {
                    if let Some(rec) = self.records.get_mut(&h) {
                        rec.classes = classes.clone();
                    }
                }
            }
            DomOp::Class { node, class, edit } => {
                if let Some(rec) = self.records.get_mut(node) {
                    let present = rec.classes.iter().any(|c| c == class);
                    let want = match edit {
                        ClassEdit::Add => true,
                        ClassEdit::Remove => false,
                        ClassEdit::Toggle => !present,
                    };
                    if want && !present {
                        rec.classes.push(class.clone());
                    } else if !want && present {
                        rec.classes.retain(|c| c != class);
                    }
                }
            }
            DomOp::Text { .. } | DomOp::Style { .. } => {}
        }
    }

    /// A detached element, as the applier spawns one before an insert.
    fn create(&mut self, token: u64, tag: String, id: Option<String>, classes: Vec<String>) {
        let Some(entity) = view_entity(token) else {
            return;
        };
        self.records.insert(
            token,
            DomRecord {
                entity,
                generation: entity.generation().to_bits(),
                tag,
                id,
                classes,
                parent: None,
                children: Vec::new(),
                child_index: 0,
                sibling_count: 0,
                doc_order: 0,
            },
        );
    }

    fn parent_of(&self, node: u64) -> Option<u64> {
        self.records
            .get(&node)?
            .parent
            .map(Entity::to_bits)
            .filter(|p| self.records.contains_key(p))
    }

    /// Whether `node` is `of` or one of its ancestors.
    fn is_ancestor(&self, node: u64, of: u64) -> bool {
        // A chain longer than the tree has records is a cycle: stop there.
        let mut cur = Some(of);
        for _ in 0..=self.records.len() {
            match cur {
                Some(h) if h == node => return true,
                Some(h) => cur = self.parent_of(h),
                None => return false,
            }
        }
        false
    }

    fn detach(&mut self, node: u64) {
        if let Some(parent) = self.parent_of(node)
            && let Some(p) = self.records.get_mut(&parent)
        {
            p.children.retain(|c| c.to_bits() != node);
        }
        if let Some(rec) = self.records.get_mut(&node) {
            rec.parent = None;
        }
    }

    fn attach(&mut self, parent: u64, node: u64, at: usize) {
        let Some(entity) = self.records.get(&node).map(|r| r.entity) else {
            return;
        };
        let Some(p) = self.records.get_mut(&parent) else {
            return;
        };
        let at = at.min(p.children.len());
        p.children.insert(at, entity);
        let parent_entity = p.entity;
        if let Some(rec) = self.records.get_mut(&node) {
            rec.parent = Some(parent_entity);
        }
    }

    /// `parent.insert_before(node, before)`, or an append for `before == 0`
    /// or a `before` that is not one of `parent`'s children, as the applier
    /// does.
    fn insert(&mut self, parent: u64, node: u64, before: u64) {
        if !self.records.contains_key(&parent)
            || !self.records.contains_key(&node)
            || self.is_ancestor(node, parent)
        {
            return;
        }
        self.detach(node);
        let children = &self.records[&parent].children;
        let at = children
            .iter()
            .position(|c| before != 0 && c.to_bits() == before)
            .unwrap_or(children.len());
        self.attach(parent, node, at);
    }

    /// Remove `node` and its subtree.
    fn remove(&mut self, node: u64) {
        if !self.records.contains_key(&node) {
            return;
        }
        self.detach(node);
        let mut stack = vec![node];
        while let Some(h) = stack.pop() {
            if let Some(rec) = self.records.remove(&h) {
                stack.extend(rec.children.iter().map(|c| c.to_bits()));
            }
        }
    }
}

fn split_classes(value: &str) -> Vec<String> {
    value.split_whitespace().map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_query::{
        node_children, node_class_contains, node_get_attr, node_next, node_parent, node_style_get,
        node_text, node_valid, run_get_by_id, run_query,
    };
    use bevy_ecs::world::World;
    use lumen_core::node::NodeHandle;

    fn rec(entity: Entity, tag: &str, id: Option<&str>, parent: Option<Entity>) -> DomRecord {
        DomRecord {
            entity,
            generation: entity.generation().to_bits(),
            tag: tag.to_string(),
            id: id.map(str::to_string),
            classes: Vec::new(),
            parent,
            children: Vec::new(),
            child_index: 0,
            sibling_count: 0,
            doc_order: 0,
        }
    }

    /// `root#app > column#list > (button#save, button#cancel)`, published
    /// into a fresh DOM entered on this thread.
    struct Fixture {
        dom: AppDom,
        _scope: lumen_core::node::DomScope,
        list: u64,
        save: u64,
        cancel: u64,
        entities: [Entity; 4],
    }

    fn fixture() -> Fixture {
        let mut w = World::new();
        let [root, list, save, cancel] = [(); 4].map(|_| w.spawn_empty().id());
        let mut r = rec(root, "root", Some("app"), None);
        r.children = vec![list];
        let mut l = rec(list, "column", Some("list"), Some(root));
        l.children = vec![save, cancel];
        let dom = AppDom::default();
        let scope = dom.enter();
        publish_index(
            &dom,
            Some(DomIndex::build(vec![
                r,
                l,
                rec(save, "button", Some("save"), Some(list)),
                rec(cancel, "button", Some("cancel"), Some(list)),
            ])),
        );
        let pack = |e: Entity| NodeHandle::new(e).pack();
        Fixture {
            dom,
            _scope: scope,
            list: pack(list),
            save: pack(save),
            cancel: pack(cancel),
            entities: [root, list, save, cancel],
        }
    }

    fn spawn(tag: &str) -> u64 {
        let (handle, cmd) = crate::node_query::build_spawn(tag);
        stage(&cmd);
        handle
    }

    fn append(parent: u64, node: u64) {
        stage(&ScriptCommand::Insert {
            parent,
            node,
            before: 0,
        });
    }

    #[test]
    fn an_appended_child_is_counted_and_reads_back() {
        let f = fixture();
        let row = spawn("row");
        assert!(node_valid(row), "a created node answers at once");
        assert_eq!(node_parent(row), None, "detached until appended");
        append(f.list, row);
        stage(&ScriptCommand::SetNodeText {
            node: row,
            text: "Row 3".into(),
        });
        stage(&ScriptCommand::SetAttr {
            node: row,
            name: "class".into(),
            value: "list-row new".into(),
        });
        stage(&ScriptCommand::SetAttr {
            node: row,
            name: "data-n".into(),
            value: "3".into(),
        });
        assert_eq!(node_children(f.list), [f.save, f.cancel, row]);
        assert_eq!(node_parent(row), Some(f.list));
        assert_eq!(node_next(f.cancel), Some(row));
        assert_eq!(node_text(row).as_deref(), Some("Row 3"));
        assert!(node_class_contains(row, "new"));
        assert_eq!(node_get_attr(row, "data-n").as_deref(), Some("3"));
        assert_eq!(run_query(".list-row").unwrap().nodes, [row]);
    }

    #[test]
    fn get_by_id_finds_an_element_created_and_appended() {
        let f = fixture();
        let fresh = spawn("label");
        stage(&ScriptCommand::SetAttr {
            node: fresh,
            name: "id".into(),
            value: "fresh".into(),
        });
        append(f.list, fresh);
        assert_eq!(run_get_by_id("fresh"), Some(fresh));
        assert_eq!(node_get_attr(fresh, "id").as_deref(), Some("fresh"));
    }

    #[test]
    fn removal_reparenting_and_insert_before() {
        let f = fixture();
        stage(&ScriptCommand::RemoveNode { node: f.save });
        assert!(!node_valid(f.save));
        assert_eq!(node_children(f.list), [f.cancel]);
        assert_eq!(run_get_by_id("save"), None);

        let row = spawn("row");
        stage(&ScriptCommand::Insert {
            parent: f.list,
            node: row,
            before: f.cancel,
        });
        assert_eq!(node_children(f.list), [row, f.cancel]);
        // Moving `cancel` under `row` reparents it.
        append(row, f.cancel);
        assert_eq!(node_children(f.list), [row]);
        assert_eq!(node_parent(f.cancel), Some(row));
        // A node cannot move under its own descendant.
        append(f.cancel, row);
        assert_eq!(node_parent(row), Some(f.list));

        let swap = spawn("label");
        stage(&ScriptCommand::ReplaceWith {
            old: row,
            new: swap,
        });
        assert_eq!(node_children(f.list), [swap]);
        assert!(!node_valid(row));
        assert!(!node_valid(f.cancel), "the replaced subtree is gone");
    }

    #[test]
    fn text_class_and_style_writes_read_back() {
        let f = fixture();
        stage(&ScriptCommand::SetNodeText {
            node: f.save,
            text: "Saved".into(),
        });
        stage(&ScriptCommand::ClassAdd {
            node: f.save,
            class: "primary".into(),
        });
        stage(&ScriptCommand::ClassToggle {
            node: f.save,
            class: "busy".into(),
        });
        stage(&ScriptCommand::SetStyleProp {
            node: f.save,
            name: "color".into(),
            value: "red".into(),
        });
        stage(&ScriptCommand::SetClasses {
            target_id: "cancel".into(),
            classes: "ghost wide".into(),
        });
        assert_eq!(node_text(f.save).as_deref(), Some("Saved"));
        assert_eq!(
            node_get_attr(f.save, "class").as_deref(),
            Some("primary busy")
        );
        assert_eq!(node_style_get(f.save, "color").as_deref(), Some("red"));
        assert!(node_class_contains(f.cancel, "wide"));
        stage(&ScriptCommand::RemoveStyleProp {
            node: f.save,
            name: "color".into(),
        });
        assert_eq!(node_style_get(f.save, "color"), None);
    }

    /// A write the applier ran leaves the overlay when the next publish
    /// carries it, so a read never sees it twice: a toggle stays toggled.
    #[test]
    fn an_applied_write_retires_with_the_publish_that_carries_it() {
        let f = fixture();
        let toggle = ScriptCommand::ClassToggle {
            node: f.save,
            class: "on".into(),
        };
        stage(&toggle);
        assert!(node_class_contains(f.save, "on"));
        mark_applied(&f.dom, std::slice::from_ref(&toggle));
        assert!(
            node_class_contains(f.save, "on"),
            "applied, not yet published: the overlay still answers"
        );
        // The publish after the apply carries the class.
        let [root, list, save, cancel] = f.entities;
        let mut r = rec(root, "root", Some("app"), None);
        r.children = vec![list];
        let mut l = rec(list, "column", Some("list"), Some(root));
        l.children = vec![save, cancel];
        let mut s = rec(save, "button", Some("save"), Some(list));
        s.classes = vec!["on".into()];
        publish_index(
            &f.dom,
            Some(DomIndex::build(vec![
                r,
                l,
                s,
                rec(cancel, "button", Some("cancel"), Some(list)),
            ])),
        );
        assert!(node_class_contains(f.save, "on"), "not toggled back off");
        assert!(f.dom.slot::<OverlaySlot>().lock().writes.is_empty());
    }

    /// A staged write nothing applies expires after a few publishes.
    #[test]
    fn an_unapplied_write_expires() {
        let f = fixture();
        stage(&ScriptCommand::RemoveNode { node: f.save });
        for _ in 0..UNAPPLIED_PASSES - 1 {
            publish_index(&f.dom, None);
            assert!(!node_valid(f.save));
        }
        publish_index(&f.dom, None);
        assert!(node_valid(f.save));
    }

    /// One app's writes stay out of another app's reads.
    #[test]
    fn writes_belong_to_their_app() {
        let f = fixture();
        let other = AppDom::default();
        {
            let _b = other.enter();
            stage(&ScriptCommand::RemoveNode { node: f.save });
        }
        assert!(node_valid(f.save));
    }
}
