//! Which element an entity is, and how it got one.
//!
//! Every node of a page has a path: the chain of child indices from the page
//! root, which [`lumen_html::contract::NodePath`] defines and the emitter
//! wrote onto each element as `data-lm`. The spawner walks the same IR in the
//! same order, so the same walk over the entity tree recovers the same paths,
//! and that is the whole binding: a path names one element and one entity.
//!
//! The walk runs every time the scene gains entities, which is once at boot
//! and again whenever a reconciler mounts something. It binds what it has not
//! bound yet and leaves the rest alone, so an `<if>` branch that turns on an
//! hour later adopts the markup that was prerendered for it.
//!
//! A `<for>` row keeps its entity when its key moves in the array, so the
//! walk also runs when a block's rows change order, and inside such a block
//! a bound element follows its entity: it moves to the entity's place among
//! its siblings and takes the path the entity is at now.
//!
//! Two entities of the scene stand for no element here. One is an entity
//! with no tag at all; the other is the indicator a `<checkbox>` or a
//! `<radio>` was desugared into, which the browser draws as the control
//! inside the element rather than as a child of it. Both still take their
//! index, so the caption beside the indicator is numbered the way the
//! emitter numbered it.
//!
//! What the first walk does take out of the page is a `<for>` row the app
//! does not have. A list has a length, so a row past it belongs to no one and
//! would sit in the page for as long as it is open.

use std::collections::HashMap;

use bevy_ecs::prelude::*;
use lumen_core::components::{
    InlineStyle, LumenAttributes, LumenClasses, LumenId, LumenTag, TextContent,
};
use lumen_html::attrs::{class_value, radio_attrs};
use lumen_html::contract::{DATA_LM, DATA_LM_FOREIGN, DATA_LM_PART, NodePath, PathStep};
use lumen_html::paths::walk_nodes;
use lumen_html::style::style_value;
use lumen_html::tags::{drawn_by_control, html_tag_for, part_from_class};
use lumen_primitives::RadioButton;
use lumen_scene::dom::ScriptBuilt;
use lumen_scene::routing::Anchor;
use lumen_scene::spawn::ForMarker;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Document, Element, Node};

use crate::foreign::ForeignElements;
use crate::navigation::Routes;

/// How much of the page the runtime took over rather than rebuilt.
///
/// A prerendered page should be all adoptions and no creations on load: an
/// element the walk had to build is one the emitter and the runtime disagreed
/// about. Rows and branches that appear later are creations by definition,
/// which is why the counts are read at boot and not judged after.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HydrationReport {
    /// Nodes bound to markup that was already in the page.
    pub adopted: u32,
    /// Nodes the walk built, because no element carried their path. Nodes
    /// a script built through the DOM API, such as the ones an `on_ready`
    /// creates, are not counted: a page rendered without running the app has
    /// no element for them by design.
    pub created: u32,
    /// Prerendered elements taken out of the page, because they stood for
    /// `<for>` rows the app does not have. Anything other than zero means
    /// the page was rendered from a longer list than the one running.
    pub removed: u32,
}

/// The binding between the world and the document.
///
/// Not a [`Resource`]: a [`web_sys::Element`] is a JavaScript handle and
/// neither `Send` nor `Sync`, so this lives in the world as a non-send
/// resource, the way a taffy tree does on the desktop.
pub struct NodeTable {
    document: Document,
    root: Element,
    root_entity: Entity,
    by_entity: HashMap<Entity, Element>,
    /// The native control an element is drawn by, for the entities whose
    /// tag has one. State a browser reads off the control itself is written
    /// here rather than onto the element around it.
    controls: HashMap<Entity, Element>,
    /// Which entity a node path belongs to, for resolving the element a DOM
    /// event landed on back to the entity that stands for it.
    by_path: HashMap<String, Entity>,
    /// The markup tag of every bound entity an add-on answers for.
    foreign: HashMap<Entity, std::sync::Arc<str>>,
    /// Prerendered elements no entity has claimed yet, by node path.
    unclaimed: HashMap<String, Element>,
    /// How many row slots each bound `<for>` block has, by the block's node
    /// path. A block's children are entirely the reconciler's to decide, so a
    /// prerendered row past this count belongs to no one.
    for_rows: HashMap<String, u32>,
    report: HydrationReport,
    /// True until the first walk finishes. During it, a node the page has no
    /// element for is a disagreement between the emitter and the runtime and
    /// is reported; after it, building is what mounting a row means.
    hydrating: bool,
}

impl NodeTable {
    /// Bind `root_entity` to `root`, taking every prerendered element under
    /// it as a candidate for adoption.
    ///
    /// # Panics
    ///
    /// `root` is not in a document.
    pub fn adopting(root: Element, root_entity: Entity) -> Self {
        let document = root.owner_document().expect("the root is in a document");
        let mut unclaimed = HashMap::new();
        if let Some(path) = root.get_attribute(DATA_LM) {
            unclaimed.insert(path, root.clone());
        }
        if let Ok(list) = root.query_selector_all(&format!("[{DATA_LM}]")) {
            for i in 0..list.length() {
                let Some(element) = list.item(i).and_then(|n| n.dyn_into::<Element>().ok()) else {
                    continue;
                };
                if let Some(path) = element.get_attribute(DATA_LM) {
                    unclaimed.insert(path, element);
                }
            }
        }
        Self {
            document,
            root,
            root_entity,
            by_entity: HashMap::new(),
            controls: HashMap::new(),
            by_path: HashMap::new(),
            foreign: HashMap::new(),
            unclaimed,
            for_rows: HashMap::new(),
            report: HydrationReport::default(),
            hydrating: true,
        }
    }

    /// The element `entity` is, if it has been bound.
    pub fn element(&self, entity: Entity) -> Option<&Element> {
        self.by_entity.get(&entity)
    }

    /// The native control `entity`'s element is drawn by, for a
    /// `<checkbox>` or a `<radio>`, and nothing for every other tag.
    pub fn control(&self, entity: Entity) -> Option<&Element> {
        self.controls.get(&entity)
    }

    /// The markup tag of `entity`, when an add-on answers for it.
    pub fn foreign_tag(&self, entity: Entity) -> Option<&str> {
        self.foreign.get(&entity).map(|tag| &**tag)
    }

    /// The entity the element at `path` stands for.
    pub fn entity_at(&self, path: &str) -> Option<Entity> {
        self.by_path.get(path).copied()
    }

    /// What the walk has adopted and what it has built.
    pub fn report(&self) -> HydrationReport {
        self.report
    }
}

/// Everything the walk reads off an entity to build an element for it.
type NodeQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static LumenTag,
        Option<&'static LumenId>,
        Option<&'static LumenClasses>,
        Option<&'static TextContent>,
        Option<&'static LumenAttributes>,
        Option<&'static InlineStyle>,
        Option<&'static Anchor>,
        Option<&'static RadioButton>,
        Has<lumen_os_dnd::DragSource>,
    ),
>;

/// Whether a node is the root of a subtree a script built, and its parent.
type BuiltQuery<'w, 's> = Query<'w, 's, (Has<ScriptBuilt>, Option<&'static ChildOf>)>;

/// Give every entity of the scene an element: the one the page already has
/// for it, or a new one.
pub fn bind_new_nodes(
    mut table: NonSendMut<NodeTable>,
    foreign: Option<NonSend<ForeignElements>>,
    routes: Res<Routes>,
    nodes: NodeQuery<'_, '_>,
    // The tree's shape: every node's children, and which subtrees a script
    // built along with every node's parent.
    (children, built): (Query<&Children>, BuiltQuery<'_, '_>),
    rows: Query<Option<Ref<'static, Children>>, With<ForMarker>>,
    added: Query<(), Added<LumenTag>>,
) {
    let moved = |kids: Option<Ref<Children>>| kids.is_some_and(|kids| kids.is_changed());
    if added.iter().next().is_none() && !rows.iter().any(moved) {
        return;
    }
    let root_entity = table.root_entity;
    let root = table.root.clone();
    // The page root is the one node whose element is known without a lookup:
    // it is the element the app was installed into.
    if !table.by_entity.contains_key(&root_entity) {
        let path = NodePath::root().to_string();
        table.unclaimed.remove(&path);
        table.report.adopted += 1;
        bind(&mut table, root_entity, path, root.clone());
    }
    bind_tree(
        &mut table,
        root_entity,
        root,
        &Scene {
            routes: &routes,
            nodes: &nodes,
            foreign: foreign.as_deref(),
            rows: &rows,
            built: &built,
        },
        &children,
    );
    if table.hydrating {
        table.hydrating = false;
        // After the walk, not before: an element is only an orphan once the
        // reconcilers have said what the page holds.
        sweep_orphan_rows(&mut table);
        let HydrationReport {
            adopted,
            created,
            removed,
        } = table.report;
        web_sys::console::info_1(&JsValue::from_str(&format!(
            "lumen: hydrated {adopted} nodes, built {created}, removed {removed}"
        )));
    }
}

/// Take out of the page every prerendered element standing for a `<for>` row
/// the app does not have.
///
/// A document rendered from a three-row list and adopted by an app holding
/// two would otherwise show the third row for as long as the page is open:
/// nothing claims it, so nothing ever takes it away.
///
/// Only rows. An `<if>` branch that is not mounted yet keeps its markup,
/// because a branch has no count to be past: the signal can turn true at any
/// point and the runtime adopts what the page already has.
fn sweep_orphan_rows(table: &mut NodeTable) {
    let orphans: Vec<String> = table
        .unclaimed
        .keys()
        .filter(|path| is_orphan_row(table, path))
        .cloned()
        .collect();
    for path in orphans {
        let Some(element) = table.unclaimed.remove(&path) else {
            continue;
        };
        element.remove();
        table.report.removed += 1;
    }
}

/// True when `path` is a row slot, or sits inside one, that its `<for>` block
/// does not have.
fn is_orphan_row(table: &NodeTable, path: &str) -> bool {
    let Ok(path) = path.parse::<NodePath>() else {
        return false;
    };
    let mut prefix = NodePath::root();
    // The first step is the page root, which `prefix` already is.
    for step in path.steps().iter().skip(1) {
        match step {
            PathStep::Child(index) => prefix = prefix.child(*index),
            PathStep::Row(index) => {
                if table
                    .for_rows
                    .get(&prefix.to_string())
                    .is_some_and(|slots| index >= slots)
                {
                    return true;
                }
                prefix = prefix.row(*index);
            }
        }
    }
    false
}

/// What the walk reads besides the tree itself.
struct Scene<'a, 'w, 's> {
    routes: &'a Routes,
    nodes: &'a NodeQuery<'w, 's>,
    foreign: Option<&'a ForeignElements>,
    /// Every `<for>` block, and its rows.
    rows: &'a Query<'w, 's, Option<Ref<'static, Children>>, With<ForMarker>>,
    /// The roots of the subtrees scripts built, and every node's parent, to
    /// tell whether a node is in one.
    built: &'a BuiltQuery<'w, 's>,
}

/// An element the walk has bound, and whether its subtree is in a `<for>`
/// block whose rows changed, where a bound element may have to follow its
/// entity.
#[derive(Clone)]
struct Bound {
    element: Element,
    moved: bool,
}

impl Scene<'_, '_, '_> {
    /// Whether `entity` is in a subtree a script built through the DOM API.
    fn script_built(&self, mut entity: Entity) -> bool {
        while let Ok((built, parent)) = self.built.get(entity) {
            if built {
                return true;
            }
            let Some(parent) = parent else { break };
            entity = parent.parent();
        }
        false
    }

    /// Whether `entity` is a `<for>` block whose rows changed this tick.
    fn rows_moved(&self, entity: Entity) -> bool {
        self.rows
            .get(entity)
            .is_ok_and(|kids| kids.is_some_and(|kids| kids.is_changed()))
    }

    /// The markup tag of `entity`, when an add-on answers for it.
    fn foreign_tag(&self, entity: Entity) -> Option<std::sync::Arc<str>> {
        let foreign = self.foreign?;
        let (tag, ..) = self.nodes.get(entity).ok()?;
        foreign.contains(&tag.0).then(|| tag.0.clone())
    }
}

/// Bind every node under `root_entity`, depth first, along the walk both
/// halves of the web target name nodes by.
///
/// The walk does not go into an element an add-on answers for: what is inside
/// is the add-on's, so no node there is bound and none is built.
fn bind_tree(
    table: &mut NodeTable,
    root_entity: Entity,
    root: Element,
    scene: &Scene<'_, '_, '_>,
    children: &Query<&Children>,
) {
    let kids = |entity: Entity| -> &[Entity] {
        if scene.foreign_tag(entity).is_some() {
            return &[];
        }
        children.get(entity).map(|c| &**c).unwrap_or(&[])
    };
    walk_nodes(
        root_entity,
        Bound {
            moved: scene.rows_moved(root_entity),
            element: root,
        },
        kids,
        |entity| scene.rows.contains(entity),
        |entity| stands_for_element(entity, scene.nodes),
        |visit| {
            let element = bind_one(
                table,
                visit.entity,
                visit.path,
                visit.parent,
                visit.previous.map(|p| &p.element),
                scene,
            )?;
            if visit.is_for {
                // Recorded even when the block has no children at all, which
                // is a block whose list is empty and whose prerendered rows
                // are all orphans.
                table
                    .for_rows
                    .insert(visit.path.to_string(), visit.children as u32);
            }
            Some(Bound {
                element,
                moved: visit.parent.moved || scene.rows_moved(visit.entity),
            })
        },
    );
}

/// True when an entity is one the document has an element of its own for.
///
/// An entity with no tag is not, and neither is the indicator a checkbox or
/// a radio was desugared into: the browser draws that one as the control
/// inside the element, which carries no path.
fn stands_for_element(entity: Entity, nodes: &NodeQuery<'_, '_>) -> bool {
    let Ok((_, _, classes, ..)) = nodes.get(entity) else {
        return false;
    };
    !classes
        .iter()
        .flat_map(|c| c.0.iter())
        .any(|class| part_from_class(class).is_some_and(drawn_by_control))
}

/// The element for one entity: the one already bound, the prerendered one
/// that carries its path, or a new one built from the entity and inserted
/// after `previous`.
fn bind_one(
    table: &mut NodeTable,
    entity: Entity,
    path: &NodePath,
    parent: &Bound,
    previous: Option<&Element>,
    scene: &Scene<'_, '_, '_>,
) -> Option<Element> {
    let anchor = || -> Option<Node> {
        match previous {
            Some(previous) => previous.next_sibling(),
            None => first_child_slot(&parent.element).map(Node::from),
        }
    };
    if let Some(element) = table.by_entity.get(&entity).cloned() {
        if parent.moved {
            follow(table, entity, path, &element, parent, previous, anchor());
        }
        return Some(element);
    }
    let parent = &parent.element;
    let text = path.to_string();
    if let Some(element) = table.unclaimed.remove(&text) {
        table.report.adopted += 1;
        bind(table, entity, text, element.clone());
        mount_foreign(table, scene, entity, &element);
        return Some(element);
    }

    // The page was rendered from the same IR, so a node with no element
    // means the two halves disagree about the tree. It is not fatal: the
    // subtree is built from the entity instead, which is what a page emitted
    // without a prerender does for every node. A node a script built is not
    // a disagreement: the page was rendered without running the script.
    let mismatch = table.hydrating && !scene.script_built(entity);
    if mismatch {
        web_sys::console::warn_1(&JsValue::from_str(&format!(
            "lumen: no prerendered element for node {text}; building it instead"
        )));
    }
    let element = build(table, entity, &text, scene)?;
    // An element goes after the last sibling that has one, or ahead of every
    // sibling element. Ahead of, not first: an element's own text is the node
    // before its children, and it stays there. The control the parent is
    // drawn by is not a child at all, so a first child goes after it.
    if parent.insert_before(&element, anchor().as_ref()).is_err() {
        return None;
    }
    if mismatch || !table.hydrating {
        table.report.created += 1;
    }
    bind(table, entity, text, element.clone());
    mount_foreign(table, scene, entity, &element);
    Some(element)
}

/// Move a bound element to where its entity is now, among its siblings and
/// in the path table, after the `<for>` block it is in moved its rows.
fn follow(
    table: &mut NodeTable,
    entity: Entity,
    path: &NodePath,
    element: &Element,
    parent: &Bound,
    previous: Option<&Element>,
    anchor: Option<Node>,
) {
    let in_place = match previous {
        Some(previous) => previous.next_element_sibling(),
        None => first_child_slot(&parent.element),
    };
    if in_place.as_ref() != Some(element) {
        let _ = parent.element.insert_before(element, anchor.as_ref());
    }
    let text = path.to_string();
    if table.by_path.get(&text) == Some(&entity) {
        return;
    }
    if let Some(was) = element.get_attribute(DATA_LM)
        && table.by_path.get(&was) == Some(&entity)
    {
        table.by_path.remove(&was);
    }
    let _ = element.set_attribute(DATA_LM, &text);
    table.by_path.insert(text, entity);
}

/// Hand an element an add-on answers for to the add-on, once it is bound.
fn mount_foreign(
    table: &mut NodeTable,
    scene: &Scene<'_, '_, '_>,
    entity: Entity,
    element: &Element,
) {
    let (Some(tag), Some(foreign)) = (scene.foreign_tag(entity), scene.foreign) else {
        return;
    };
    foreign.mount(&tag, element);
    table.foreign.insert(entity, tag);
}

/// The native control an element is drawn by: its first child, when that is
/// the marked one rather than a node of the tree.
///
/// Both halves write a control first and mark it, so there is nothing to
/// look up: an element whose first child is unmarked has none at all.
pub(crate) fn control_of(element: &Element) -> Option<Element> {
    let first = element.first_element_child()?;
    first.has_attribute(DATA_LM_PART).then_some(first)
}

/// The element a first child is inserted ahead of: the parent's first
/// element child, or the one after the control the parent is drawn by.
fn first_child_slot(parent: &Element) -> Option<Element> {
    match control_of(parent) {
        Some(control) => control.next_element_sibling(),
        None => parent.first_element_child(),
    }
}

/// Record the binding both ways, and the control the element is drawn by.
fn bind(table: &mut NodeTable, entity: Entity, path: String, element: Element) {
    if let Some(control) = control_of(&element) {
        table.controls.insert(entity, control);
    }
    table.by_path.insert(path, entity);
    table.by_entity.insert(entity, element);
}

/// Build the element an entity should be, with everything the entity already
/// says about it. The projection systems keep it in step from here.
fn build(
    table: &NodeTable,
    entity: Entity,
    path: &str,
    scene: &Scene<'_, '_, '_>,
) -> Option<Element> {
    let routes = scene.routes;
    let (tag, id, classes, text, attributes, style, anchor, radio, drag_source) =
        scene.nodes.get(entity).ok()?;
    let foreign = scene.foreign.and_then(|f| f.get(&tag.0));
    let html = match (html_tag_for(&tag.0), foreign) {
        (Some(html), _) => html,
        (None, Some(foreign)) => lumen_html::HtmlTag {
            name: "",
            fixed: &[],
            void: foreign.void,
            control: None,
        },
        (None, None) => return None,
    };
    let element = table
        .document
        .create_element(foreign.map_or(html.name, |f| f.html.as_str()))
        .ok()?;
    for (name, value) in html.fixed {
        let _ = element.set_attribute(name, value);
    }
    if foreign.is_some() {
        let _ = element.set_attribute(DATA_LM_FOREIGN, &tag.0);
    }
    let classes = classes.iter().flat_map(|c| c.0.iter()).map(|c| &**c);
    let _ = element.set_attribute("class", &class_value(&tag.0, classes));
    if let Some(id) = id {
        let _ = element.set_attribute("id", &id.0);
    }
    // Where an anchor points is the one thing a link is, and the entity
    // carries it as a page rather than as an address. Without it the browser
    // has no link at all: no pointer, nothing to open in a tab or copy,
    // nothing for Enter to activate, and nothing in the tab order. The
    // address is the emitter's own, so a link this mounts and one the build
    // wrote for the same page are the same link.
    if let Some(anchor) = anchor {
        let _ = element.set_attribute("href", &routes.address_of(&anchor.0));
    }
    if let Some(attributes) = attributes {
        for (name, value) in &attributes.0 {
            let _ = element.set_attribute(name, value);
        }
    }
    if let Some(style) = style {
        let _ = element.set_attribute("style", &style_value(&style.0));
    }
    // An in-app drag source is one the browser drags. Its payload is read
    // off the entity when the drag starts.
    if drag_source {
        let _ = element.set_attribute("draggable", "true");
    }
    // The control the browser draws the element with, ahead of everything
    // else inside it, which is where the emitter writes it. What it shows is
    // the projection systems' from here.
    if let Some(control) = html.control
        && let Ok(node) = table.document.create_element(control.name)
    {
        for (name, value) in control.attributes() {
            let _ = node.set_attribute(name, value);
        }
        // Without its group every radio mounted here is a group of its own.
        if let Some(radio) = radio {
            for (name, value) in radio_attrs(&radio.group, &radio.value) {
                let _ = node.set_attribute(name, &value);
            }
        }
        let _ = element.append_child(&node);
    }
    // Text goes in before any child element, which is where the emitter puts
    // it and so where the projection expects to find it.
    if let Some(text) = text.filter(|t| !t.0.is_empty() && !html.void) {
        let node = table.document.create_text_node(&text.0);
        let _ = element.append_child(&node);
    }
    let _ = element.set_attribute(DATA_LM, path);
    // Children of their own get bound by the walk that called this; nothing
    // to do here beyond leaving room for them.
    Some(element)
}

/// Take out of the page every element whose entity is gone.
///
/// This is what unmounts an `<if mode="render">` branch and a `<for>` row the
/// reconciler dropped: the entity goes, and the element goes with it.
///
/// An element an add-on answers for is handed back to the add-on first, so it
/// can let go of whatever it built inside.
pub fn release_dead_nodes(
    mut table: NonSendMut<NodeTable>,
    foreign: Option<NonSend<ForeignElements>>,
    mut removed: RemovedComponents<LumenTag>,
) {
    for entity in removed.read() {
        table.controls.remove(&entity);
        let tag = table.foreign.remove(&entity);
        let Some(element) = table.by_entity.remove(&entity) else {
            continue;
        };
        if let (Some(tag), Some(foreign)) = (tag, foreign.as_deref()) {
            foreign.unmount(&tag, &element);
        }
        // A kept row may have taken over the path while it moved.
        if let Some(path) = element.get_attribute(DATA_LM)
            && table.by_path.get(&path) == Some(&entity)
        {
            table.by_path.remove(&path);
        }
        element.remove();
    }
}

/// Keep a leaving element in the page while a CSS animation its leaving
/// started runs on it: the browser plays the exit the `leaving` class gives
/// it, and the element goes once that animation has finished.
///
/// The browser lists an element's running animations in
/// `getAnimations()`; one with an end (not `infinite`) that has not finished
/// holds the element. Read every tick a leaving element is on the page,
/// after its class reaches it, so an animation the class starts is seen the
/// tick it starts.
pub fn hold_leaving_while_animating(
    table: NonSend<NodeTable>,
    mut commands: Commands,
    leaving: Query<
        (Entity, Has<lumen_scene::style_sheet::HoldRemoval>),
        With<lumen_scene::style_sheet::Leaving>,
    >,
) {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::JsValue;
    // Read through reflection: `getAnimations` is behind web-sys's unstable
    // APIs, and every browser the target supports has it.
    let get = |of: &JsValue, key: &str| js_sys::Reflect::get(of, &key.into()).ok();
    let call = |of: &JsValue, method: &str| {
        get(of, method)
            .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
            .and_then(|f| f.call0(of).ok())
    };
    for (entity, held) in &leaving {
        let Some(element) = table.by_entity.get(&entity) else {
            continue;
        };
        let running = call(element.as_ref(), "getAnimations")
            .and_then(|list| list.dyn_into::<js_sys::Array>().ok())
            .is_some_and(|list| {
                list.iter().any(|animation| {
                    let finished = get(&animation, "playState")
                        .and_then(|s| s.as_string())
                        .is_some_and(|s| s == "finished");
                    let ends = get(&animation, "effect")
                        .and_then(|effect| call(&effect, "getComputedTiming"))
                        .and_then(|timing| get(&timing, "endTime"))
                        .and_then(|end| end.as_f64())
                        .is_some_and(f64::is_finite);
                    !finished && ends
                })
            });
        match (running, held) {
            (true, false) => {
                commands
                    .entity(entity)
                    .try_insert(lumen_scene::style_sheet::HoldRemoval);
            }
            (false, true) => {
                commands
                    .entity(entity)
                    .try_remove::<lumen_scene::style_sheet::HoldRemoval>();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy_ecs::system::RunSystemOnce;

    use super::{Entity, LumenClasses, LumenTag, NodeQuery, World, stands_for_element};

    /// Spawn a node the way the scene spawner does: a tag, and the classes
    /// the parser put on it.
    fn node(world: &mut World, tag: &str, classes: &[&str]) -> Entity {
        world
            .spawn((
                LumenTag(tag.into()),
                LumenClasses(classes.iter().map(|c| (*c).into()).collect()),
            ))
            .id()
    }

    /// Ask the binding walk's own predicate about `entity`, through the
    /// query the walk runs with.
    fn stands_for(world: &mut World, entity: Entity) -> bool {
        world
            .run_system_once(move |nodes: NodeQuery| stands_for_element(entity, &nodes))
            .unwrap()
    }

    #[test]
    fn a_tagged_node_stands_for_an_element() {
        let mut world = World::new();
        let tile = node(&mut world, "tile", &["card"]);
        assert!(stands_for(&mut world, tile));
    }

    #[test]
    fn an_entity_with_no_tag_stands_for_nothing() {
        let mut world = World::new();
        let bare = world.spawn_empty().id();
        assert!(!stands_for(&mut world, bare));
    }

    /// The indicator the parser synthesized is the control the browser
    /// draws inside the checkbox, so the document has no element of its own
    /// for it. The caption beside it does stand for one.
    #[test]
    fn an_indicator_drawn_as_a_control_stands_for_nothing() {
        let mut world = World::new();
        let box_tile = node(&mut world, "tile", &["lm-tile", "checkbox-box"]);
        let dot = node(&mut world, "tile", &["lm-tile", "radio-dot"]);
        let caption = node(&mut world, "label", &["lm-label", "checkbox-label"]);
        assert!(!stands_for(&mut world, box_tile));
        assert!(!stands_for(&mut world, dot));
        assert!(stands_for(&mut world, caption));
    }

    /// A `<progress>` keeps its fill as an element: the track takes
    /// children, so nothing about it is drawn by a control.
    #[test]
    fn a_progress_fill_stands_for_an_element() {
        let mut world = World::new();
        let fill = node(&mut world, "tile", &["lm-tile", "progress-fill"]);
        assert!(stands_for(&mut world, fill));
    }
}
