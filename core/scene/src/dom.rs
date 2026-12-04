//! The dynamic DOM: the tree a script reads, and the mutations it issues.
//!
//! A script reaches the scene through two channels, and both are here because
//! neither knows anything about the platform underneath. The read side is
//! [`build_dom_index`], which republishes the live tree each tick so a
//! `query()` from a handler sees this tick's nodes. The write side is a pair:
//! [`collect_dom_commands`] gathers this tick's mutations in issue order, and
//! [`apply_dom_commands`] materializes them against the world.
//!
//! Script-issued mutations arrive as
//! [`ScriptCommandEvent`](lumen_script::runtime::ScriptCommandEvent)s; C-ABI
//! and SDK mutations arrive on the process-global external DOM bus
//! ([`lumen_script::node_query::drain_external_dom_commands`]). Both funnel
//! into one FIFO pass so a fluent chain's `spawn` plus its queued mutations
//! apply together, keyed by the reserved token the host minted synchronously.
//!
//! Structure edits reuse the same spawn / despawn / hierarchy path the
//! `<for>` reconciler uses, so layout, style and paint stay consistent. A
//! class, id, disabled or inline-style change marks the element
//! [`StyleDirty`](lumen_core::components::StyleDirty), and a structure edit
//! marks the element whose children changed, since what it changes is that
//! element's subtree: the nodes that came, and the siblings whose place
//! among the children moved. That is what a host with a cascade of its own
//! listens on. A host whose platform resolves CSS itself, such as a browser
//! page, has nothing reading it.

use std::collections::HashMap;

use bevy_ecs::hierarchy::{ChildOf, Children};
use bevy_ecs::message::{Message, Messages};
use bevy_ecs::prelude::*;
use lumen_core::components::{
    DirtyLayout, Disabled, DropHovered, InlineStyle, LumenAttributes, LumenClasses, LumenId,
    LumenTag, Selected, StyleDirty, TextContent, TextInput, Toggleable,
};
use lumen_core::input::{ClickSet, FocusVisible, Focused, HoverWithin, PointerState};
use lumen_core::node::{
    AppDom, DomIndex, DomRecord, DomStates, ElementState, NodeHandle, is_reserved_token,
};
use lumen_core::prelude::{App, TickStage};
use lumen_core::property_store::PropertyStore;
use lumen_core::render_world::AnimationsActive;
use lumen_core::window::{QuitRequest, Window, WindowRequest, primary_window};
use lumen_core::window_backend::{RedrawScheduler, WindowApply, is_window_size};
use lumen_ir::fragment::FragmentTable;
use lumen_ir::interpolate::Scope;
use lumen_ir::layout_ir::Element;
use lumen_script::event::{register_host_binding, unregister_binding};
use lumen_script::node_query::{drain_external_dom_commands, external_dom_commands_pending};
use lumen_script::runtime::{ScriptCommandEvent, register_script_commands};
use lumen_script::{
    EventHosts, PendingDomEvents, ScriptCommand, ScriptSet, deliver_custom_events,
    deliver_input_events, deliver_state_events, queue_custom_events, queue_pointer_and_key_events,
    queue_state_events,
};

use crate::fragments::{
    FragmentFault, FragmentInstance, FragmentLibrary, SlotPlaceholder, bind_args, instance_body,
    report_once,
};
use crate::source_parser::RuntimeParser;
use crate::spawn::Placeholders;

/// Install the dynamic DOM pipeline on `app`.
///
/// One call for every host, because the pieces only work as a set: the index
/// has to be published before anything reads it, the collector has to run
/// after every producer of commands, and the applier has to run after the
/// collector. A host that installed two of the three would have a `query()`
/// that answers about last tick, or a `mount()` that never lands.
///
/// The read publish runs before the handlers so a query issued from one sees
/// this tick's tree, and before the key dispatch for the same reason.
pub fn install_dom(app: &mut App) {
    // The collector reads `ScriptCommandEvent`. The script plugin registers
    // that message only when a host is installed, so an app with no script
    // must self-register it here or the reader fails parameter validation.
    register_script_commands(&mut app.world);
    app.world.init_resource::<PendingDomCommands>();
    app.add_systems(
        TickStage::Systems,
        build_dom_index
            .before(ScriptSet::Dispatch)
            .before(lumen_input::dispatch_focused_keys),
    );
    // The live states a query's `:hover` and the other state pseudo-classes
    // test, published on the same terms as the index, after the hit test
    // has placed this tick's hover.
    app.add_systems(
        TickStage::Systems,
        build_dom_states
            .after(lumen_input::hit_test)
            .before(ScriptSet::Dispatch)
            .before(lumen_input::dispatch_focused_keys),
    );
    // `pointer_state()`, published from what the input layer keeps, which a
    // window and a page both maintain. Before anything that runs a handler,
    // so a read from one sees this tick's pointer.
    app.add_systems(
        TickStage::Systems,
        lumen_script::introspect::publish_pointer_state
            .before(ScriptSet::Dispatch)
            .before(ScriptSet::DomInput)
            .before(ScriptSet::DomState)
            .before(lumen_input::dispatch_focused_keys),
    );
    app.add_systems(
        TickStage::Systems,
        collect_dom_commands
            .after(ScriptSet::Tick)
            .after(ScriptSet::Dispatch)
            .after(ScriptSet::Ready)
            // A component the build left a marker for builds its subtree
            // when it is filled, and that subtree lands on the same tick.
            .after(ScriptSet::Fill)
            .after(ScriptSet::DomInput)
            .after(ScriptSet::DomState),
    );
    // Before the window apply step, so a `window.set_size` from this tick's
    // handlers reaches the window on the same tick.
    app.add_systems(
        TickStage::Systems,
        apply_dom_commands
            .after(collect_dom_commands)
            .before(WindowApply),
    );
    // A mutation pushed after the collector ran waits on the bus for the next
    // tick's; this asks for that tick, which a loop that parks once a tick
    // leaves nothing behind would otherwise never run.
    app.add_systems(TickStage::A11ySync, request_tick_for_queued_dom_commands);
    // The handlers bound with `on(type, handler)`, for an app with a script
    // and for one queried and driven over the C ABI alike.
    install_dom_events(app);
}

/// Deliver DOM events to the handlers bound with `on(type, handler)`: turn the
/// input messages into DOM events and run capture -> target -> bubble
/// propagation over the binding registry, once per event. A handler runs
/// natively (the C ABI, the SDKs) or in the script host that bound it; each
/// host joins through [`lumen_script::register_event_host`] when it installs.
///
/// The same on every platform: the desktop's window backend and a page's
/// event listeners write the same input messages, and these read them.
///
/// Ordered after the input producers and the snapshot build, and before
/// [`collect_dom_commands`], so a handler's queued DOM mutations apply this
/// same tick. Before [`navigate_on_anchor_click`](crate::routing::navigate_on_anchor_click),
/// so a `prevent_default` on a link click is seen before the anchor-navigation
/// executor runs.
fn install_dom_events(app: &mut App) {
    lumen_script::register_dom_event_messages(&mut app.world);
    app.world.init_resource::<PendingDomEvents>();
    app.world.init_resource::<EventHosts>();
    // The drag events follow this tick's pointer events, read after the drag
    // session wrote them, so a `dragstart` handler's `set_data` reaches the
    // session before the drag next moves. On a page the browser runs the
    // drag, and the page's listeners queue its events themselves.
    #[cfg(not(target_arch = "wasm32"))]
    let queue = (
        queue_pointer_and_key_events,
        lumen_script::queue_drag_events.after(lumen_os_dnd::DndSet),
    )
        .chain();
    #[cfg(target_arch = "wasm32")]
    let queue = queue_pointer_and_key_events;
    app.add_systems(
        TickStage::Systems,
        (queue, deliver_input_events)
            .chain()
            .in_set(ScriptSet::DomInput)
            .after(build_dom_index)
            .after(ClickSet::Producers)
            .after(lumen_input::dispatch_focused_keys)
            .before(crate::routing::navigate_on_anchor_click),
    );
    app.add_systems(
        TickStage::Systems,
        (queue_state_events, deliver_state_events)
            .chain()
            .in_set(ScriptSet::DomState)
            .after(build_dom_index)
            // `input` is derived from the edit stream, so this reads the
            // messages the text mutator writes. Anchored on the shared set
            // label, so an edit applied this tick raises `input` on the same
            // tick, in one fixed order. Inert when no text plugin is
            // installed (empty set).
            .after(lumen_core::text_events::TextEditSet::Apply),
    );
    // A popover that opened or closed this tick hears `beforetoggle` and
    // `toggle` with the state events. A page's browser raises its own.
    #[cfg(not(target_arch = "wasm32"))]
    app.add_systems(
        TickStage::Systems,
        lumen_script::dom_events::queue_toggle_events
            .in_set(ScriptSet::DomState)
            .after(queue_state_events)
            .after(lumen_primitives::report_popover_toggles)
            .before(deliver_state_events),
    );
    // Pointer-lock asks from scripts and the C ABI reach the input layer
    // before it decides this tick's lock. A page has no such layer.
    #[cfg(not(target_arch = "wasm32"))]
    app.add_systems(
        TickStage::Systems,
        lumen_script::dom_events::forward_pointer_lock_asks
            .before(lumen_input::pointer_lock::grant_pointer_lock),
    );
    // A module's own events, and the ones a render backend translates from
    // its platform (a page's CSS animation events), after the state events
    // so a handler hears a control's `change` before the custom event the
    // control's owner raised about it.
    app.add_systems(
        TickStage::Systems,
        (queue_custom_events, deliver_custom_events)
            .chain()
            .in_set(ScriptSet::DomState)
            .after(deliver_state_events),
    );
}

/// Rebuild the [`DomIndex`] snapshot from the live tree and publish it into
/// the app's [`AppDom`] for the readers that hold no world (script hosts, the
/// C-ABI). The writes the index now carries leave the read overlay
/// ([`lumen_script::dom_overlay`]).
///
/// Every spawned element carries a [`LumenTag`], so the query walks all
/// selector-reachable entities; a parent or child that is not itself tagged,
/// such as the window root, is dropped from the element tree.
///
/// Runs every tick and rebuilds only on one that changed what the index
/// holds: a tag, an id, the classes, the tree's shape, or an element hidden
/// from the DOM, coming or going. Rebuilding walks every element, which an
/// idle tick of a large tree has no reason to pay.
#[allow(clippy::type_complexity)]
pub fn build_dom_index(
    query: Query<
        (
            Entity,
            &LumenTag,
            Option<&LumenClasses>,
            Option<&LumenId>,
            Option<&ChildOf>,
            Option<&Children>,
        ),
        Without<lumen_core::components::DomHidden>,
    >,
    tree: Query<(Option<&ChildOf>, Option<&Children>)>,
    changed: Query<
        (),
        Or<(
            Changed<LumenTag>,
            Changed<LumenClasses>,
            Changed<LumenId>,
            Changed<ChildOf>,
            Changed<Children>,
            Changed<lumen_core::components::DomHidden>,
        )>,
    >,
    mut removed: (
        RemovedComponents<LumenTag>,
        RemovedComponents<LumenClasses>,
        RemovedComponents<LumenId>,
        RemovedComponents<ChildOf>,
        RemovedComponents<Children>,
        RemovedComponents<lumen_core::components::DomHidden>,
    ),
    dom: Res<AppDom>,
    mut built: Local<bool>,
) {
    use std::collections::HashSet;
    // Every reader is drained, so a removal is seen on one tick only.
    let removals = removed.0.read().count()
        + removed.1.read().count()
        + removed.2.read().count()
        + removed.3.read().count()
        + removed.4.read().count()
        + removed.5.read().count();
    if *built && removals == 0 && changed.is_empty() {
        // The published index still holds: the writes applied since it was
        // built changed nothing in it.
        lumen_script::dom_overlay::publish_index(&dom, None);
        return;
    }
    *built = true;
    let indexed: HashSet<u64> = query.iter().map(|(e, ..)| e.to_bits()).collect();
    let is_indexed = |e: Entity| indexed.contains(&e.to_bits());
    let mut records: Vec<DomRecord> = Vec::with_capacity(indexed.len());
    for (entity, tag, classes, id, child_of, children) in query.iter() {
        // An element hidden from the DOM between two elements (a widget's
        // own structure around content the app wrote) is passed through:
        // the element above it is the parent, the elements below it are
        // children, as if it were not there. A hidden subtree with nothing
        // indexed above it stays out entirely.
        let mut parent = child_of.map(ChildOf::parent);
        while let Some(p) = parent
            && !is_indexed(p)
        {
            parent = tree.get(p).ok().and_then(|(c, _)| c).map(ChildOf::parent);
        }
        let mut kids: Vec<Entity> = Vec::new();
        if let Some(children) = children {
            let mut stack: Vec<Entity> = children.iter().rev().collect();
            while let Some(k) = stack.pop() {
                if is_indexed(k) {
                    kids.push(k);
                } else if let Ok((_, Some(grand))) = tree.get(k) {
                    stack.extend(grand.iter().rev());
                }
            }
        }
        records.push(DomRecord {
            entity,
            generation: entity.generation().to_bits(),
            tag: tag.0.to_string(),
            id: id.map(|i| i.0.clone()),
            classes: classes
                .map(|c| c.0.iter().map(|s| s.to_string()).collect())
                .unwrap_or_default(),
            parent,
            children: kids,
            child_index: 0,
            sibling_count: 0,
            doc_order: 0,
        });
    }
    lumen_script::dom_overlay::publish_index(&dom, Some(DomIndex::build(records)));
}

/// The marker `:active` reads: the press chain on the desktop. A page's
/// browser keeps `:active` for its own styling, and the input layer runs no
/// press chain there, so a page's query reads the press target alone.
#[cfg(not(target_arch = "wasm32"))]
type ActiveMarker = lumen_core::input::PressWithin;
#[cfg(target_arch = "wasm32")]
type ActiveMarker = lumen_core::input::Pressed;

/// The state markers [`build_dom_states`] reads, one per state
/// pseudo-class.
type StateMarkers = (
    Has<HoverWithin>,
    Has<Focused>,
    Has<FocusVisible>,
    Has<ActiveMarker>,
    Has<Disabled>,
    Option<&'static Toggleable>,
    Has<Selected>,
    Has<DropHovered>,
);

/// Publish the live state of every element in one, for a query's state
/// pseudo-classes: the hover chain for `:hover`, the focus for `:focus` and
/// `:focus-visible`, the press chain for `:active`, and the markers and
/// toggle state the rest test. `:active` reads as the press tint does: a
/// press dragged off its element leaves it.
///
/// Rebuilds only on a tick where a marker came, went or a toggle flipped, or
/// the primary button changed, which `:active` reads.
#[allow(clippy::type_complexity)]
pub fn build_dom_states(
    marked: Query<
        (Entity, StateMarkers),
        Or<(
            With<HoverWithin>,
            With<Focused>,
            With<ActiveMarker>,
            With<Disabled>,
            With<Toggleable>,
            With<Selected>,
            With<DropHovered>,
        )>,
    >,
    changed: Query<
        (),
        Or<(
            Added<HoverWithin>,
            Added<Focused>,
            Added<FocusVisible>,
            Added<ActiveMarker>,
            Added<Disabled>,
            Changed<Toggleable>,
            Added<Selected>,
            Added<DropHovered>,
        )>,
    >,
    mut removed: (
        RemovedComponents<HoverWithin>,
        RemovedComponents<Focused>,
        RemovedComponents<FocusVisible>,
        RemovedComponents<ActiveMarker>,
        RemovedComponents<Disabled>,
        RemovedComponents<Toggleable>,
        RemovedComponents<Selected>,
        RemovedComponents<DropHovered>,
    ),
    pointer: Option<Res<PointerState>>,
    dom: Res<AppDom>,
    mut last_primary_down: Local<Option<bool>>,
) {
    let removals = removed.0.read().count()
        + removed.1.read().count()
        + removed.2.read().count()
        + removed.3.read().count()
        + removed.4.read().count()
        + removed.5.read().count()
        + removed.6.read().count()
        + removed.7.read().count();
    let primary_down = pointer.is_some_and(|p| p.primary_down);
    let first = last_primary_down.is_none();
    let button_moved = *last_primary_down != Some(primary_down);
    *last_primary_down = Some(primary_down);
    if !first && removals == 0 && changed.is_empty() && !button_moved {
        return;
    }
    let states = marked.iter().map(
        |(entity, (hover, focus, visible, pressed, disabled, toggle, selected, over))| {
            let mut s = ElementState::empty();
            s.set(ElementState::HOVER, hover);
            s.set(ElementState::FOCUS, focus);
            s.set(ElementState::FOCUS_VISIBLE, focus && visible);
            s.set(ElementState::ACTIVE, pressed && (hover || !primary_down));
            s.set(ElementState::DISABLED, disabled);
            s.set(ElementState::CHECKED, toggle.is_some_and(|t| t.checked));
            s.set(ElementState::SELECTED, selected);
            s.set(ElementState::DRAG_OVER, over);
            (entity, s)
        },
    );
    dom.publish_states(DomStates::new(states));
}

/// The root of a subtree a script built through the DOM API: an element it
/// created or cloned, a fragment it mounted, or the children `set_inner_markup`
/// parsed. A page rendered without running the app has no element for these,
/// so the browser builds them without calling that a disagreement between the
/// page and the app.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct ScriptBuilt;

/// Commands gathered this tick, in issue order, for [`apply_dom_commands`].
#[derive(Resource, Default)]
pub struct PendingDomCommands(Vec<ScriptCommand>);

/// Collect this tick's DOM / window commands from the script event stream
/// and the external bus into [`PendingDomCommands`], preserving order.
pub fn collect_dom_commands(
    mut events: MessageReader<ScriptCommandEvent>,
    mut pending: ResMut<PendingDomCommands>,
) {
    for ev in events.read() {
        if ev.0.mutates_dom() {
            pending.0.push(ev.0.clone());
        }
    }
    pending.0.extend(drain_external_dom_commands());
}

/// Ask for another tick when DOM commands from the C ABI or an SDK are still
/// queued at the end of this one: pushed by a system the schedule ran after
/// [`collect_dom_commands`], so they land on the next tick, and the next tick
/// has to run for them to.
pub fn request_tick_for_queued_dom_commands(anim: Option<Res<AnimationsActive>>) {
    if let Some(anim) = anim
        && external_dom_commands_pending()
    {
        anim.request();
    }
}

/// Apply the collected DOM / window commands against the live world.
pub fn apply_dom_commands(world: &mut World) {
    let commands = {
        let Some(mut pending) = world.get_resource_mut::<PendingDomCommands>() else {
            return;
        };
        if pending.0.is_empty() {
            return;
        }
        std::mem::take(&mut pending.0)
    };
    // Each write a read already sees through the overlay leaves it once the
    // next publish carries it.
    if let Some(dom) = world.get_resource::<AppDom>() {
        lumen_script::dom_overlay::mark_applied(dom, &commands);
    }

    // Reserved token -> spawned entity, filled as `Spawn` / `CloneNode`
    // materialize; subsequent commands in the same tick resolve through it.
    let mut reserved: HashMap<u64, Entity> = HashMap::new();
    // The elements whose children an edit changed: each restyles with its
    // subtree once the commands are in.
    let mut reshaped: Vec<Entity> = Vec::new();

    for cmd in commands {
        match cmd {
            ScriptCommand::Spawn { tag, reserved: tok } => {
                let el = Element {
                    tag,
                    ..Default::default()
                };
                // Detached until an `Insert` puts it in the tree, which
                // restyles it there.
                let entity =
                    crate::spawn::spawn_subtree(world, &el, None, Placeholders::Unresolved);
                world.entity_mut(entity).insert(ScriptBuilt);
                reserved.insert(tok, entity);
            }
            ScriptCommand::CloneNode {
                source,
                reserved: tok,
            } => {
                if let Some(src) = resolve(world, &reserved, source)
                    && let Some(el) = element_from_entity(world, src)
                {
                    // Read back out of a live entity, so its strings are
                    // the resolved ones the original was built with.
                    let entity =
                        crate::spawn::spawn_subtree(world, &el, None, Placeholders::Resolved);
                    world.entity_mut(entity).insert(ScriptBuilt);
                    reserved.insert(tok, entity);
                }
            }
            ScriptCommand::Insert {
                parent,
                node,
                before,
            } => {
                if let (Some(parent), Some(node)) = (
                    resolve(world, &reserved, parent),
                    resolve(world, &reserved, node),
                ) {
                    // A node moved from elsewhere leaves a parent whose
                    // children changed too.
                    let moved_from = world.get::<ChildOf>(node).map(|c| c.parent());
                    reshaped.extend(moved_from);
                    attach(world, parent, node, resolve(world, &reserved, before));
                    reshaped.push(parent);
                    // A node entering the tree for the first time has a
                    // starting style to transition from.
                    if moved_from.is_none() {
                        crate::style_sheet::mark_entering(world, node);
                    }
                }
            }
            ScriptCommand::ReplaceWith { old, new } => {
                if let (Some(old), Some(new)) = (
                    resolve(world, &reserved, old),
                    resolve(world, &reserved, new),
                ) {
                    reshaped.extend(world.get::<ChildOf>(new).map(|c| c.parent()));
                    reshaped.extend(world.get::<ChildOf>(old).map(|c| c.parent()));
                    replace_node(world, old, new);
                }
            }
            ScriptCommand::SpawnFragment {
                key,
                args,
                children,
                reserved: tok,
            } => {
                let children: Vec<(String, Entity)> = children
                    .into_iter()
                    .filter_map(|(slot, handle)| Some((slot, resolve(world, &reserved, handle)?)))
                    .collect();
                if let Some(entity) = spawn_fragment(world, &key, &args, &children) {
                    world.entity_mut(entity).insert(ScriptBuilt);
                    reserved.insert(tok, entity);
                }
            }
            ScriptCommand::RemoveNode { node } => {
                if let Some(node) = resolve(world, &reserved, node) {
                    reshaped.extend(world.get::<ChildOf>(node).map(|c| c.parent()));
                    world.entity_mut(node).despawn();
                }
            }
            ScriptCommand::SetInnerMarkup { node, markup } => {
                if let Some(entity) = resolve(world, &reserved, node)
                    && apply_inner_markup(world, entity, &markup)
                {
                    reshaped.push(entity);
                }
            }
            ScriptCommand::SetNodeText { node, text } => {
                if let Some(entity) = resolve(world, &reserved, node) {
                    set_text(world, entity, &text);
                }
            }
            ScriptCommand::SetAttr { node, name, value } => {
                if let Some(entity) = resolve(world, &reserved, node)
                    && set_attr(world, entity, &name, &value)
                {
                    world.entity_mut(entity).insert(StyleDirty);
                }
            }
            ScriptCommand::RemoveAttr { node, name } => {
                if let Some(entity) = resolve(world, &reserved, node)
                    && remove_attr(world, entity, &name)
                {
                    world.entity_mut(entity).insert(StyleDirty);
                }
            }
            ScriptCommand::SetClasses { target_id, classes } => {
                for entity in set_classes(world, &target_id, &classes) {
                    world.entity_mut(entity).insert(StyleDirty);
                }
            }
            ScriptCommand::ClassAdd { node, class } => {
                if let Some(entity) = resolve(world, &reserved, node)
                    && class_edit(world, entity, &class, ClassOp::Add)
                {
                    world.entity_mut(entity).insert(StyleDirty);
                }
            }
            ScriptCommand::ClassRemove { node, class } => {
                if let Some(entity) = resolve(world, &reserved, node)
                    && class_edit(world, entity, &class, ClassOp::Remove)
                {
                    world.entity_mut(entity).insert(StyleDirty);
                }
            }
            ScriptCommand::ClassToggle { node, class } => {
                if let Some(entity) = resolve(world, &reserved, node)
                    && class_edit(world, entity, &class, ClassOp::Toggle)
                {
                    world.entity_mut(entity).insert(StyleDirty);
                }
            }
            ScriptCommand::SetStyleProp { node, name, value } => {
                if let Some(entity) = resolve(world, &reserved, node) {
                    let mut e = world.entity_mut(entity);
                    let same = e
                        .get::<InlineStyle>()
                        .is_some_and(|style| style.get(&name) == Some(value.as_str()));
                    if !same {
                        let mut style = e.take::<InlineStyle>().unwrap_or_default();
                        style.set(&name, value);
                        e.insert((style, StyleDirty));
                    }
                }
            }
            ScriptCommand::RemoveStyleProp { node, name } => {
                if let Some(entity) = resolve(world, &reserved, node) {
                    let mut e = world.entity_mut(entity);
                    let present = e
                        .get::<InlineStyle>()
                        .is_some_and(|style| style.get(&name).is_some());
                    if present {
                        if let Some(mut style) = e.get_mut::<InlineStyle>() {
                            style.remove(&name);
                        }
                        e.insert(StyleDirty);
                    }
                }
            }
            ScriptCommand::BindEvent {
                node,
                event_type,
                capture,
                token,
            } => {
                // Resolve a reserved spawn token to the real handle so the
                // dispatcher, which sees live entities, matches the binding.
                let handle = resolve(world, &reserved, node)
                    .map(|e| NodeHandle::new(e).pack())
                    .unwrap_or(node);
                register_host_binding(token, handle, event_type, capture);
            }
            ScriptCommand::UnbindEvent { token } => {
                unregister_binding(token);
            }
            ScriptCommand::WindowSetTitle { window, title } => {
                set_window_title(world, window, title);
            }
            ScriptCommand::WindowSetSize {
                window,
                width,
                height,
            } => {
                set_window_size(world, window, glam::Vec2::new(width, height));
            }
            ScriptCommand::WindowClose { window } => match target_window(world, window) {
                Some(window) => request(world, WindowRequest::Close(window), "window.close"),
                None => lumen_core::warn_line!("window.close(): there is no window to close"),
            },
            ScriptCommand::AppQuit => request(world, QuitRequest, "app.quit"),
            _ => {}
        }
    }

    for entity in reshaped {
        if let Ok(mut e) = world.get_entity_mut(entity) {
            e.insert(StyleDirty);
        }
    }
}

/// The window a window command names: the open window `handle` packs, or
/// the primary window for `0` (and for a handle whose window has closed
/// since the call was made).
fn target_window(world: &mut World, handle: u64) -> Option<Entity> {
    Entity::try_from_bits(handle)
        .filter(|_| handle != 0)
        .filter(|e| world.get::<Window>(*e).is_some())
        .or_else(|| primary_window(world))
}

/// `window.set_title`: the window's [`Window`] takes the title, and the
/// window backend applies it. With nothing driving windows (a browser page,
/// a server render, a bare app in a test) there is no platform window to
/// wait for, so the title is what `window.title()` reports at once.
fn set_window_title(world: &mut World, handle: u64, title: String) {
    let driven = world.contains_resource::<RedrawScheduler>();
    let window = target_window(world, handle);
    if !driven {
        lumen_core::window_state::publish_title(window, &title);
    }
    if let Some(mut wanted) = window.and_then(|e| world.get_mut::<Window>(e)) {
        wanted.title = title;
    }
}

/// `window.set_size`: the window's [`Window`] takes the size, and the window
/// backend asks the platform for it. A size a window cannot have (zero,
/// negative, not finite) is reported and dropped.
fn set_window_size(world: &mut World, handle: u64, size: glam::Vec2) {
    if !is_window_size(size.x, size.y) {
        lumen_core::warn_line!(
            "window.set_size({}, {}): a window size is two positive numbers; ignored",
            size.x,
            size.y
        );
        return;
    }
    if let Some(mut window) = target_window(world, handle).and_then(|e| world.get_mut::<Window>(e))
    {
        // A size request restores a maximized window, as its restore
        // button does: a maximized window has the size its screen gives it.
        window.size = size;
        window.maximized = false;
    }
}

/// Hand a close or quit request to whatever drives the window. A world with no
/// window driver has the request type unregistered, and nothing would answer.
fn request<M: Message>(world: &mut World, message: M, call: &str) {
    if world.contains_resource::<Messages<M>>() {
        world.write_message(message);
    } else {
        lumen_core::warn_line!("{call}(): nothing here drives a window; ignored");
    }
}

/// Resolve a packed handle or reserved token to a live entity. Reserved
/// tokens map through this tick's spawn table; real handles must still be
/// present in the world.
fn resolve(world: &World, reserved: &HashMap<u64, Entity>, handle: u64) -> Option<Entity> {
    if handle == 0 {
        return None;
    }
    if is_reserved_token(handle) {
        return reserved.get(&handle).copied();
    }
    let entity = NodeHandle::unpack(handle)?.entity;
    world.entities().contains(entity).then_some(entity)
}

/// Move `new` into `old`'s place among its siblings, then despawn `old`
/// and its subtree. A detached `old` has no place to take, so `new` stays
/// where it is and only the despawn happens.
fn replace_node(world: &mut World, old: Entity, new: Entity) {
    if let Some(parent) = world.get::<ChildOf>(old).map(|c| c.parent()) {
        let index = child_index(world, parent, old);
        attach(world, parent, new, None);
        if let Some(i) = index {
            world.entity_mut(parent).insert_child(i, new);
        }
    }
    world.entity_mut(old).despawn();
}

/// Instantiate the fragment `key` into a fresh detached subtree and return
/// its root, or report why it could not and return `None`.
///
/// The body is cloned and its placeholders resolved against the bound
/// arguments before anything spawns, so the tree that reaches the world is
/// already the instance's own. Each `<slot>` the caller passed a child for
/// is replaced by that child, in place; a slot nothing filled keeps the
/// fallback content the body wrote inside it.
///
/// The result is detached, the way `Spawn` is: a following `Insert` puts it
/// in the tree.
fn spawn_fragment(
    world: &mut World,
    key: &str,
    args: &[(String, String)],
    children: &[(String, Entity)],
) -> Option<Entity> {
    // An app built without a library declares nothing, which the key lookup
    // below reports the same way as a key nobody wrote.
    let library = world
        .get_resource::<FragmentLibrary>()
        .cloned()
        .unwrap_or_default();
    let Some(fragment) = library.get(key) else {
        report_once(key, &FragmentFault::UnknownKey);
        return None;
    };
    let body = match instance_body(fragment) {
        Ok(body) => body,
        Err(fault) => {
            report_once(key, &fault);
            return None;
        }
    };
    let bound = bind_args(fragment, args);

    let instance = {
        let empty = PropertyStore::default();
        let store = world.get_resource::<PropertyStore>().unwrap_or(&empty);
        let scope = Scope::new(store).with_args(&bound);
        crate::spawn::substitute_in_element_with_css(body, &scope, None)
    };
    let root = crate::spawn::spawn_subtree(world, &instance, None, Placeholders::Resolved);

    if !children.is_empty() {
        let slots: Vec<(String, Entity)> = descendants(world, root)
            .into_iter()
            .filter_map(|e| Some((world.get::<SlotPlaceholder>(e)?.0.clone(), e)))
            .collect();
        for (name, child) in children {
            match slots.iter().find(|(slot, _)| slot == name) {
                Some((_, slot)) => replace_node(world, *slot, *child),
                None => report_once(key, &FragmentFault::UnknownSlot(name.clone())),
            }
        }
    }

    world.entity_mut(root).insert(FragmentInstance {
        key: key.to_string(),
        args: bound,
    });
    Some(root)
}

/// Every entity under `root`, `root` itself included, parents before
/// children.
fn descendants(world: &World, root: Entity) -> Vec<Entity> {
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        if let Some(kids) = world.get::<Children>(out[i]) {
            out.extend(kids.iter());
        }
        i += 1;
    }
    out
}

/// Attach `node` under `parent`, before `before` when given (else append).
/// bevy's `ChildOf` relationship reparents automatically.
fn attach(world: &mut World, parent: Entity, node: Entity, before: Option<Entity>) {
    match before.and_then(|b| child_index(world, parent, b)) {
        Some(index) => {
            world.entity_mut(parent).insert_child(index, node);
        }
        None => {
            world.entity_mut(parent).add_child(node);
        }
    }
    world.entity_mut(node).insert(DirtyLayout);
}

/// Index of `child` in `parent`'s ordered children, if present.
fn child_index(world: &World, parent: Entity, child: Entity) -> Option<usize> {
    world
        .get::<Children>(parent)
        .and_then(|c| c.iter().position(|e| e == child))
}

fn set_text(world: &mut World, entity: Entity, text: &str) {
    let mut e = world.entity_mut(entity);
    e.insert(TextContent(text.to_string()));
    if let Some(mut input) = e.get_mut::<TextInput>() {
        input.cursor = text.len();
    }
}

/// Set an attribute, routing known names to typed components. Returns
/// whether the change can affect the cascade (needs a restyle).
fn set_attr(world: &mut World, entity: Entity, name: &str, value: &str) -> bool {
    match name {
        "id" => {
            world.entity_mut(entity).insert(LumenId(value.to_string()));
            true
        }
        "class" => {
            let classes: Vec<String> = value.split_whitespace().map(str::to_string).collect();
            world.entity_mut(entity).insert(LumenClasses::from(classes));
            true
        }
        "text" => {
            set_text(world, entity, value);
            false
        }
        "disabled" => {
            let on = matches!(value, "true" | "" | "disabled");
            if on {
                world.entity_mut(entity).insert(Disabled);
            } else {
                world.entity_mut(entity).remove::<Disabled>();
            }
            true
        }
        _ => {
            let mut e = world.entity_mut(entity);
            let mut attrs = e.take::<LumenAttributes>().unwrap_or_default();
            attrs.set(name, value);
            e.insert(attrs);
            false
        }
    }
}

fn remove_attr(world: &mut World, entity: Entity, name: &str) -> bool {
    match name {
        "id" => {
            world.entity_mut(entity).remove::<LumenId>();
            true
        }
        "class" => {
            world.entity_mut(entity).remove::<LumenClasses>();
            true
        }
        "disabled" => {
            world.entity_mut(entity).remove::<Disabled>();
            true
        }
        _ => {
            let mut e = world.entity_mut(entity);
            if let Some(mut attrs) = e.take::<LumenAttributes>() {
                attrs.remove(name);
                e.insert(attrs);
            }
            false
        }
    }
}

/// Assign the whole class list of every element `target_id` names
/// (`set_class`), or of the page root when it names `<root>`
/// (`set_root_class`). Returns the elements whose list changed, which are
/// the ones to restyle.
///
/// The root has no `id` to look up, so it is read from
/// [`DocumentRoot`](crate::spawn::DocumentRoot), which the spawn pass
/// records for every run.
///
/// A non-root element has no equivalent of the desktop's root-class watcher
/// (`reapply_styles_on_root_class_change`), so rewriting its class list only
/// restyles if the caller marks it [`StyleDirty`]. Unmarked, the cascade
/// re-resolver never re-walks the entity, the new class's rules never land,
/// and a `transition` on the swapped property never runs.
fn set_classes(world: &mut World, target_id: &str, classes: &str) -> Vec<Entity> {
    let new_classes: Vec<String> = classes.split_whitespace().map(str::to_string).collect();
    if target_id == "<root>" {
        let Some(root) = world
            .get_resource::<crate::spawn::DocumentRoot>()
            .map(|r| r.0)
        else {
            return Vec::new();
        };
        if class_list_differs(world.get::<LumenClasses>(root), &new_classes) {
            world
                .entity_mut(root)
                .insert(LumenClasses::from(new_classes));
        }
        // The root's own restyle is the watcher's, on the host that has one.
        return Vec::new();
    }
    let mut query = world.query::<(Entity, &LumenId, Option<&LumenClasses>)>();
    let targets: Vec<(Entity, bool)> = query
        .iter(world)
        .filter(|(_, id, _)| id.0 == target_id)
        .map(|(entity, _, current)| (entity, class_list_differs(current, &new_classes)))
        .collect();
    let mut changed = Vec::new();
    for (entity, differs) in targets {
        if differs {
            changed.push(entity);
            world
                .entity_mut(entity)
                .insert(LumenClasses::from(new_classes.clone()));
        }
    }
    changed
}

/// Whether writing `new` over `current` changes the class list. Order
/// matters: `set_class` assigns the whole list, so `"a b"` and `"b a"`
/// are different writes.
fn class_list_differs(current: Option<&LumenClasses>, new: &[String]) -> bool {
    match current {
        Some(c) => {
            c.0.len() != new.len() || c.0.iter().zip(new).any(|(a, b)| a.as_ref() != b.as_str())
        }
        None => !new.is_empty(),
    }
}

enum ClassOp {
    Add,
    Remove,
    Toggle,
}

fn class_edit(world: &mut World, entity: Entity, class: &str, op: ClassOp) -> bool {
    let mut e = world.entity_mut(entity);
    let present = e
        .get::<LumenClasses>()
        .is_some_and(|classes| classes.0.iter().any(|c| c.as_ref() == class));
    let want = match op {
        ClassOp::Add => true,
        ClassOp::Remove => false,
        ClassOp::Toggle => !present,
    };
    // An edit that leaves the class list as it was writes nothing: a write
    // is a change to everything watching the classes, and the element and
    // its subtree would restyle for it.
    if want == present {
        return false;
    }
    let mut classes = e.take::<LumenClasses>().unwrap_or_default();
    if want {
        classes.0.push(class.into());
    } else {
        classes.0.retain(|c| c.as_ref() != class);
    }
    e.insert(classes);
    true
}

/// Reconstruct a minimal [`Element`] subtree from a live entity: tag,
/// identity, text, generic attrs, inline style, and children (deep). Used
/// by `clone_deep`. Runtime-only components (interaction / layout state)
/// are re-derived by the spawn path, not copied.
fn element_from_entity(world: &World, entity: Entity) -> Option<Element> {
    let tag = world.get::<LumenTag>(entity)?.0.to_string();
    let mut el = Element {
        tag,
        ..Default::default()
    };
    if let Some(c) = world.get::<LumenClasses>(entity) {
        el.attrs.classes = c.0.iter().map(|s| s.to_string()).collect();
    }
    if let Some(i) = world.get::<LumenId>(entity) {
        el.attrs.id = Some(i.0.clone());
    }
    if let Some(t) = world.get::<TextContent>(entity) {
        el.attrs.text = Some(t.0.clone());
    }
    if let Some(children) = world.get::<Children>(entity) {
        for child in children.iter() {
            if let Some(child_el) = element_from_entity(world, child) {
                el.children.push(child_el);
            }
        }
    }
    Some(el)
}

/// Replace `entity`'s children with the subtree parsed from `markup`
/// (`set_inner_markup` / `element.innerHTML`). Returns whether the tree
/// changed (needs a restyle).
///
/// Guarded: parsing needs the injected markup front-end
/// ([`RuntimeParser`](crate::source_parser::RuntimeParser)), which the
/// from-source run path installs and the precompiled-artifact path does not.
/// Absent, this is a no-op with a one-time warning, the documented
/// limitation. The markup is live and unsanitized: callers must not feed it
/// untrusted content.
fn apply_inner_markup(world: &mut World, entity: Entity, markup: &str) -> bool {
    let Some(parser) = world.get_resource::<RuntimeParser>().map(|p| p.0.clone()) else {
        warn_inner_markup_unavailable();
        return false;
    };
    // Wrap the fragment in a throwaway root so multiple top-level nodes (or a
    // bare text run) parse under one element the front-end accepts; only the
    // wrapper's children are spawned.
    let wrapped = format!("<div>{markup}</div>");
    let ir = match parser.parse_html(&wrapped, &FragmentTable::new()) {
        Ok(ir) => ir,
        Err(e) => {
            eprintln!("set_inner_markup: parse error: {e}");
            return false;
        }
    };
    // Despawn the current children (each with its whole subtree).
    let existing: Vec<Entity> = world
        .get::<Children>(entity)
        .map(|c| c.iter().collect())
        .unwrap_or_default();
    for child in existing {
        world.entity_mut(child).despawn();
    }
    // Spawn the parsed children under `entity` through the same path the
    // `<for>` reconciler and `Spawn` use.
    let root = &ir.root;
    if root.children.is_empty() {
        if let Some(text) = &root.attrs.text {
            set_text(world, entity, text);
        }
    } else {
        for child_el in &root.children {
            let child = crate::spawn::spawn_subtree(
                world,
                child_el,
                Some(entity),
                Placeholders::Unresolved,
            );
            world.entity_mut(child).insert(ScriptBuilt);
        }
    }
    world.entity_mut(entity).insert(DirtyLayout);
    true
}

/// One-time warning when `set_inner_markup` runs without an injected parser,
/// which is every app running from a precompiled artifact. Keeps the log from
/// flooding on a per-tick caller.
fn warn_inner_markup_unavailable() {
    use std::sync::Once;
    static WARNED: Once = Once::new();
    WARNED.call_once(|| {
        eprintln!(
            "set_inner_markup: no markup parser is linked on this run path \
             (precompiled artifact); the call is a no-op. It works on the \
             dev / from-source run path."
        );
    });
}
