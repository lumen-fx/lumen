//! Keeping the page in step with the world.
//!
//! Each system watches one component and writes the one thing a browser
//! reads for it. Every write is a comparison first: the value already in the
//! document is checked, and an equal one is left alone. That is what makes a
//! prerendered page load with no DOM mutations at all, and it is also just
//! correct, because a write the browser cannot distinguish from what is
//! there still costs a style invalidation.
//!
//! An element the browser draws with a control of its own is two elements
//! here: a `<checkbox>` is the row, and the `<input>` inside it is the
//! indicator. State a browser reads for itself goes on the control, which is
//! where a stylesheet looks for it too; what describes the whole widget,
//! such as the mark a disabled row dims by, stays on the element.
//!
//! What is not here is anything the browser's own CSS engine owns. Colors,
//! sizes, spacing and hover states reach the page as a stylesheet; the world
//! keeps computing them for the desktop and nothing reads them here.

use bevy_ecs::prelude::*;
use lumen_core::components::{
    Disabled, DropHovered, InlineStyle, LumenAttributes, LumenClasses, LumenTag, Selected,
    SliderValue, TextContent, Toggleable, Visible,
};
use lumen_core::input::Focused;
use lumen_html::attrs::class_value;
use lumen_html::contract::{
    DATA_LM_CHECKED, DATA_LM_DISABLED, DATA_LM_DRAG_OVER, DATA_LM_HIDDEN, DATA_LM_SELECTED,
};
use lumen_html::is_disableable;
use lumen_html::style::style_value;
use lumen_primitives::Indeterminate;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlDialogElement, HtmlElement, HtmlInputElement, HtmlTextAreaElement};

use crate::foreign::ForeignElements;
use crate::nodes::{NodeTable, control_of};

/// Set an attribute, or take it off, unless the element already says that.
fn set_attribute(element: &Element, name: &str, value: Option<&str>) {
    match value {
        Some(value) => {
            if element.get_attribute(name).as_deref() != Some(value) {
                let _ = element.set_attribute(name, value);
            }
        }
        None => {
            if element.has_attribute(name) {
                let _ = element.remove_attribute(name);
            }
        }
    }
}

/// Set a boolean attribute, which is present or absent and never false.
fn set_flag(element: &Element, name: &str, on: bool) {
    set_attribute(element, name, on.then_some(""));
}

/// An element's own text is the text node before its children, which is
/// where the emitter wrote it. A form control is the exception: its text is
/// its value, and it has no children to hold one.
///
/// An element drawn with a control writes the control first, so its text is
/// the node after it rather than the first one.
fn set_text(element: &Element, text: &str) {
    if let Some(input) = element.dyn_ref::<HtmlInputElement>() {
        if input.value() != text {
            input.set_value(text);
        }
        return;
    }
    if let Some(area) = element.dyn_ref::<HtmlTextAreaElement>() {
        if area.value() != text {
            area.set_value(text);
        }
        return;
    }
    let first = match control_of(element) {
        Some(control) => control.next_sibling(),
        None => element.first_child(),
    };
    match first {
        // A text node already there is the one to update.
        Some(node) if node.node_type() == web_sys::Node::TEXT_NODE => {
            if node.text_content().as_deref() != Some(text) {
                node.set_text_content(Some(text));
            }
        }
        // Nothing to update, and nothing worth adding for empty text.
        _ if text.is_empty() => {}
        first => {
            let Some(document) = element.owner_document() else {
                return;
            };
            let node = document.create_text_node(text);
            let _ = element.insert_before(&node, first.as_ref());
        }
    }
}

/// Project an element's text.
///
/// An element an add-on answers for holds what the add-on built, so its text
/// is not written into it: the add-on hears it as an `update` named `text`
/// and decides what it means.
pub fn project_text(
    table: NonSend<NodeTable>,
    foreign: Option<NonSend<ForeignElements>>,
    changed: Query<(Entity, &TextContent), Changed<TextContent>>,
) {
    for (entity, text) in &changed {
        let Some(element) = table.element(entity) else {
            continue;
        };
        match (table.foreign_tag(entity), foreign.as_deref()) {
            (Some(tag), Some(foreign)) => foreign.update(tag, element, "text", &text.0),
            (Some(_), None) => {}
            (None, _) => set_text(element, &text.0),
        }
    }
}

/// Project the class list, which is how nearly all of an app's styling
/// reaches the page.
pub fn project_classes(
    table: NonSend<NodeTable>,
    changed: Query<(Entity, &LumenTag, &LumenClasses), Changed<LumenClasses>>,
) {
    for (entity, tag, classes) in &changed {
        if let Some(element) = table.element(entity) {
            let value = class_value(&tag.0, classes.0.iter().map(|c| &**c));
            set_attribute(element, "class", Some(&value));
        }
    }
}

/// Attributes another projection writes, which the attribute map does not.
const OWN_PROJECTION: &[&str] = &["class", "style"];

/// Project the attributes that have no component of their own: `role`,
/// `aria-*`, `data-*`, and whatever else a script set.
///
/// An element an add-on answers for gets the attribute like any other, and
/// the add-on hears each one that changed as an `update`.
pub fn project_attributes(
    table: NonSend<NodeTable>,
    foreign: Option<NonSend<ForeignElements>>,
    changed: Query<(Entity, &LumenAttributes), Changed<LumenAttributes>>,
) {
    for (entity, attributes) in &changed {
        let Some(element) = table.element(entity) else {
            continue;
        };
        let hooks = table.foreign_tag(entity).zip(foreign.as_deref());
        for (name, value) in &attributes.0 {
            // The class list and the inline style have projections of their
            // own, which write what the element has now. A module's element
            // keeps the attributes it was written with here too, and writing
            // those over them would drop its tag class and a script's later
            // changes.
            if OWN_PROJECTION.contains(&name.as_str()) {
                continue;
            }
            let changed = element.get_attribute(name).as_deref() != Some(value.as_str());
            set_attribute(element, name, Some(value));
            if changed && let Some((tag, foreign)) = hooks {
                foreign.update(tag, element, name, value);
            }
        }
    }
}

/// Project the inline style, which is the tier that outranks the stylesheet
/// on both sides.
pub fn project_inline_style(
    table: NonSend<NodeTable>,
    changed: Query<(Entity, &InlineStyle), Changed<InlineStyle>>,
) {
    for (entity, style) in &changed {
        if let Some(element) = table.element(entity) {
            let value = style_value(&style.0);
            set_attribute(element, "style", (!value.is_empty()).then_some(&value));
        }
    }
}

/// Project whether a node is shown.
///
/// A hidden node keeps its markup and loses its box, which is what an
/// `<if mode="hide">` branch is.
///
/// A dialog is the browser's own: showing it modally is what puts it in the
/// top layer over everything else on the page, makes the rest of the
/// document inert, and gives Escape somewhere to land. All of that is what a
/// Lumen dialog is on the desktop, so none of it is written here; the
/// element is told to show or to close and it maintains its own `open`.
pub fn project_visibility(
    table: NonSend<NodeTable>,
    changed: Query<(Entity, &Visible), Changed<Visible>>,
) {
    for (entity, visible) in &changed {
        let Some(element) = table.element(entity) else {
            continue;
        };
        match element.dyn_ref::<HtmlDialogElement>() {
            Some(dialog) => show_dialog(dialog, visible.0),
            None if element.has_attribute("popover") => show_popover(element, visible.0),
            None => set_flag(element, DATA_LM_HIDDEN, !visible.0),
        }
    }
}

/// Show a popover in the browser's top layer, or close it. Either refuses
/// an element already in the state asked for, which is nothing to report.
fn show_popover(element: &Element, show: bool) {
    let Some(element) = element.dyn_ref::<HtmlElement>() else {
        return;
    };
    let open = element.matches(":popover-open").unwrap_or(false);
    if show && !open {
        let _ = element.show_popover();
    } else if !show && open {
        let _ = element.hide_popover();
    }
}

/// Show a dialog modally, or close it.
///
/// A page rendered with the dialog already showing carries a plain `open`,
/// because static markup has no way to say modal. Showing it modally is
/// refused while it is open at all, so the one the document came with is
/// closed first; on every later show there is nothing to close.
fn show_dialog(dialog: &HtmlDialogElement, show: bool) {
    if !show {
        dialog.close();
        return;
    }
    if dialog.open() {
        dialog.close();
    }
    let _ = dialog.show_modal();
}

/// Project the states a Lumen widget carries as components and a browser
/// carries as attributes: which tab is current, whether a toggle is on,
/// whether a control is disabled, where a slider sits.
#[allow(clippy::too_many_arguments)] // ECS system: each arg is a query/param
pub fn project_control_state(
    table: NonSend<NodeTable>,
    selected: Query<Entity, Added<Selected>>,
    mut unselected: RemovedComponents<Selected>,
    toggled: Query<(Entity, &Toggleable), Changed<Toggleable>>,
    disabled: Query<Entity, Added<Disabled>>,
    mut enabled: RemovedComponents<Disabled>,
    values: Query<(Entity, &SliderValue), Changed<SliderValue>>,
    drag_over: Query<Entity, Added<DropHovered>>,
    mut drag_left: RemovedComponents<DropHovered>,
    indeterminate: Query<Entity, Added<Indeterminate>>,
    mut determinate: RemovedComponents<Indeterminate>,
) {
    let flag = |entity: Entity, name: &str, on: bool| {
        if let Some(element) = table.element(entity) {
            set_flag(element, name, on);
        }
    };
    // What Lumen calls selected is what a radio calls checked, and the markup
    // wrote a starting value there. Moving both keeps the mark from claiming
    // a control is on after the one beside it took over.
    let select = |entity: Entity, on: bool| {
        let Some(element) = table.element(entity) else {
            return;
        };
        let marked = table.control(entity).unwrap_or(element);
        set_flag(marked, DATA_LM_SELECTED, on);
        if matches!(marked.get_attribute("type").as_deref(), Some("radio")) {
            set_flag(marked, DATA_LM_CHECKED, on);
            set_checked(marked, on);
        }
    };
    for entity in &selected {
        select(entity, true);
    }
    for entity in unselected.read() {
        select(entity, false);
    }
    // A control the browser knows how to disable is disabled, which is what
    // takes it out of the tab order and stops it answering a click at all.
    // The mark beside it is the one the stylesheet reads, and every other
    // kind of element has only that.
    let disable = |entity: Entity, on: bool| {
        let Some(element) = table.element(entity) else {
            return;
        };
        set_flag(element, DATA_LM_DISABLED, on);
        let control = table.control(entity).unwrap_or(element);
        if is_disableable(&control.tag_name().to_ascii_lowercase()) {
            set_flag(control, "disabled", on);
        }
    };
    for entity in &disabled {
        disable(entity, true);
    }
    for entity in enabled.read() {
        disable(entity, false);
    }
    for (entity, toggle) in &toggled {
        // A checkbox's state is the control's. It has to be written even
        // when the visitor is the one who set it, because a binding or a
        // script can flip the signal instead, and `:checked` is what the
        // stylesheet reads either way.
        if let Some(control) = table.control(entity) {
            set_flag(control, DATA_LM_CHECKED, toggle.checked);
            set_checked(control, toggle.checked);
            continue;
        }
        flag(entity, DATA_LM_CHECKED, toggle.checked);
        if let Some(element) = table.element(entity)
            && element.has_attribute("role")
        {
            set_attribute(element, "aria-checked", Some(&toggle.checked.to_string()));
        }
    }
    // The dash a tri-state checkbox shows. The desktop draws it itself; here
    // it is the native control's own mark, and the only way to ask for it is
    // the property, because `indeterminate` is not an attribute and no
    // document can arrive carrying one.
    let mark = |entity: Entity, on: bool| {
        let Some(element) = table.element(entity) else {
            return;
        };
        set_indeterminate(table.control(entity).unwrap_or(element), on);
    };
    for entity in &indeterminate {
        mark(entity, true);
    }
    for entity in determinate.read() {
        mark(entity, false);
    }
    // Mirror of the desktop's `DropHovered` marker (`lumen-os-dnd`'s
    // pointer-gesture pipeline there, this crate's native `dragenter` /
    // `dragleave` / `drop` listeners here), so a `:drag-over` rule matches
    // the element currently under a drag the same way on both platforms.
    for entity in &drag_over {
        flag(entity, DATA_LM_DRAG_OVER, true);
    }
    for entity in drag_left.read() {
        flag(entity, DATA_LM_DRAG_OVER, false);
    }
    for (entity, value) in &values {
        let Some(element) = table.element(entity) else {
            continue;
        };
        let text = value.value.to_string();
        // A range input stops reading its `value` attribute the moment the
        // visitor moves it, so what a script writes afterwards has to go to
        // the value the browser is showing. A `<progress>` has no
        // such value and reads the attribute always.
        match element.dyn_ref::<HtmlInputElement>() {
            Some(input) => {
                if input.value() != text {
                    input.set_value(&text);
                }
            }
            None => set_attribute(element, "value", Some(&text)),
        }
    }
}

/// Check a control, or uncheck it, unless it already says that.
///
/// The property rather than the attribute: a browser stops reading the
/// attribute the moment the visitor touches the control, and it is the
/// property `:checked` matches.
fn set_checked(control: &Element, on: bool) {
    if let Some(input) = control.dyn_ref::<HtmlInputElement>()
        && input.checked() != on
    {
        input.set_checked(on);
    }
}

/// Mark a control indeterminate, or clear it, unless it already says that.
///
/// The property is all there is: a browser has no `indeterminate` attribute
/// to read one from, and `:indeterminate` matches the property alone.
fn set_indeterminate(control: &Element, on: bool) {
    if let Some(input) = control.dyn_ref::<HtmlInputElement>()
        && input.indeterminate() != on
    {
        input.set_indeterminate(on);
    }
}

/// Follow a focus move Lumen made itself back into the page.
///
/// A tab strip's arrows, a dropdown's arrows and a radio group all move
/// `Focused` on their own. The browser is not told, so without this the
/// focus ring and `document.activeElement` stay on the element the visitor
/// left while the world believes focus is elsewhere, and the next keystroke
/// is delivered against the stale target.
///
/// The `Added` filter is what keeps this from fighting the browser:
/// browser-driven focus arrives through the `focusin` listener, which
/// inserts `Focused` on the element that is already active, and the
/// comparison below finds nothing to do. Only a move the world made itself
/// reaches `focus()`.
pub fn project_focus(table: NonSend<NodeTable>, focused: Query<Entity, Added<Focused>>) {
    for entity in &focused {
        let Some(element) = table.element(entity) else {
            continue;
        };
        // The control is the tab stop where there is one, so it is what
        // takes focus; the row around it is not focusable at all.
        let element = table.control(entity).unwrap_or(element);
        let already_active = element
            .owner_document()
            .and_then(|document| document.active_element())
            .is_some_and(|active| active.is_same_node(Some(element)));
        if already_active {
            continue;
        }
        if let Some(html) = element.dyn_ref::<HtmlElement>() {
            let _ = html.focus();
        }
    }
}
