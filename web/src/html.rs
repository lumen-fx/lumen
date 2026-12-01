//! Writing a page's element tree as HTML.
//!
//! The tree is written with no whitespace of its own. An element's text is
//! the one text node inside it, so an indented document would put text
//! where the markup had none, and the browser runtime that adopts the
//! document would find a node the app does not have.
//!
//! A `<for>` block's children are the row template, never content. What goes
//! inside it is one instance of that template per row of the array signal the
//! page is rendered with, with the row's own values substituted in.
//!
//! An element is written with the values its `bind-*` attributes hold in that
//! same state, which [`crate::bindings`] resolves; what the state answers
//! nothing for keeps the fallback the markup carries.
//!
//! A `{name}` placeholder is resolved the same way, through the resolver both
//! halves of the web target share, so the page carries the value rather than
//! the braces and the runtime that builds the same element arrives at the same
//! string.
//!
//! Text carrying a `format` is written for the locale this tree is emitted
//! in, the way `translatable` text is: the document a browser loads already
//! says the formatted string, and nothing re-formats it there.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use lumen_html::attrs::{ImageBox, control_attrs, image_attrs};
use lumen_html::contract::{
    DATA_LM, DATA_LM_FOREIGN, DATA_LM_HIDDEN, DATA_LM_SELECTED, DIALOG_OPEN, ForeignElement,
    NodePath, NodeSeed,
};
use lumen_html::style::{Emission, rewrite_property, style_value};
use lumen_html::{
    Control, HtmlTag, PixelSize, drawn_by_control, escape_attr, escape_text, html_attrs,
    html_tag_for,
};
use lumen_i18n::{LanguageIdentifier, LocaleFormatter};
use lumen_ir::css::computed_style_map;
use lumen_ir::fragment::FRAGMENT_TAG;
use lumen_ir::interpolate::{Scope, substitute_attrs, substitute_element};
use lumen_ir::layout_ir::{Attributes, Element, IfModeSpec};

use crate::error::EmitError;
use crate::snapshot::NodeState;
use crate::spec::{CssMode, PageSpec, RowFills, SignalEnv, SiteSpec};
use crate::{bindings, urls};

/// What the walk needs to know that is not the element itself.
struct Walk<'a> {
    page: &'a str,
    signals: &'a SignalEnv,
    /// Whether the walk is inside a `<for>` row.
    ///
    /// A row is written from an instance the row walk already resolved
    /// against the row record and the globals together, so there is nothing
    /// left for this walk to resolve there. Resolving again would read a
    /// value that arrived from a row field as a placeholder of its own.
    in_row: bool,
    /// What the components inside this page's `<for>` rows rendered, by node
    /// path. Read only inside a row: outside one the tree already carries the
    /// body, because the build inlined it there.
    fills: &'a RowFills,
    /// Whether the block being emitted lost its fills, because the state the
    /// page is written with is not the state they came from.
    fills_dropped: bool,
    /// Row components already reported as unfilled, so a block of forty rows
    /// says it once.
    unfilled: BTreeSet<String>,
    css_mode: CssMode,
    /// Site base path, which is what the shared files hang off.
    base: String,
    /// Base path of this locale's documents, which a link hangs off.
    tree: String,
    /// Page keys, longest first, for resolving a link.
    keys: Vec<String>,
    entry: &'a str,
    seen: BTreeSet<String>,
    /// What the app wrote onto each node while it ran, by node path.
    nodes: &'a BTreeMap<String, NodeState>,
    /// The difference between that and what the markup says, which is what
    /// the document carries so the runtime does not write the markup's own
    /// values back over it on the first tick.
    seeded: BTreeMap<String, NodeSeed>,
    /// True once a node path was found to name a different node in each
    /// half, after which no override is written: every path from there on
    /// belongs to a different node in the run than in the tree.
    diverged: bool,
    /// The locale this tree is emitted in, which is the locale a `format`
    /// renders for.
    locale: &'a str,
    /// The formatters for that locale, built the first time an element
    /// asks for them. A page that formats nothing loads no ICU data.
    formatter: &'a OnceCell<LocaleFormatter>,
    /// The size of each image the build copied, by the site-relative path it
    /// copied it to, which is what an element's `src` holds by the time the
    /// tree reaches here.
    sizes: HashMap<&'a str, PixelSize>,
    /// How many hidden elements the walk is inside. An image the reader
    /// cannot see is not the image to fetch first.
    hidden: u32,
    /// Whether the page has already named the image the browser fetches with
    /// the document.
    eager_used: bool,
    /// Whether the documents this site writes load the browser runtime,
    /// which decides whether a bounded emit is a prefix the runtime
    /// completes or the whole of what a reader ever gets.
    runtime: bool,
    /// Markup tag to the element an add-on writes it as.
    foreign: &'a BTreeMap<String, ForeignElement>,
    /// How many add-on elements the walk is inside. Their content is the
    /// add-on's, so it is written without node paths.
    foreign_depth: u32,
    /// Where the page could not be written the way the app meant it.
    warnings: &'a mut Vec<String>,
    /// The name of the tab the innermost `<tabs>` being written shows.
    shown_tab: Option<String>,
    /// The popovers placed against an element, by that element's id, and
    /// the popovers that name their own anchor; see [`popover_anchors`].
    anchors: PopoverAnchors,
}

/// Which elements a page's popovers are placed against, so the document can
/// say so in CSS anchor positioning: the element an `anchor="id"` names
/// carries an `anchor-name` for each popover placed against it, and a
/// `popovertarget` element carries one for its popover when that popover
/// names no anchor of its own (the element that opens it is its anchor, as
/// on the desktop). The popover itself carries the `position-anchor`.
#[derive(Default)]
struct PopoverAnchors {
    /// Anchor element id to the popovers placed against it.
    by_anchor: BTreeMap<String, Vec<String>>,
    /// Popovers that name an anchor of their own.
    explicit: BTreeSet<String>,
}

/// The anchor name of the popover with id `popover`.
fn anchor_name(popover: &str) -> String {
    let ident: String = popover
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("--lm-popover-{ident}")
}

/// Collect a page's popovers and what each is placed against.
fn popover_anchors(element: &Element, out: &mut PopoverAnchors) {
    if let (Some(popover), Some(id)) = (&element.attrs.popover, &element.attrs.id)
        && element.attrs.if_signal.is_some()
        && let Some(anchor) = &popover.anchor
    {
        out.explicit.insert(id.clone());
        out.by_anchor
            .entry(anchor.clone())
            .or_default()
            .push(id.clone());
    }
    for child in &element.children {
        popover_anchors(child, out);
    }
}

/// The anchor-positioning declarations an element carries: `anchor-name`
/// for the popovers placed against it, `position-anchor` when it is a
/// popover.
fn anchor_style(attrs: &Attributes, anchors: &PopoverAnchors) -> String {
    let mut names: Vec<String> = Vec::new();
    if let Some(id) = &attrs.id
        && let Some(popovers) = anchors.by_anchor.get(id)
    {
        names.extend(popovers.iter().map(|p| anchor_name(p)));
    }
    // An element that only ever closes its popover never opens it, so it is
    // never the popover's anchor.
    if let Some(target) = &attrs.popover_target
        && target.action != lumen_ir::layout_ir::PopoverActionSpec::Hide
        && !anchors.explicit.contains(&target.target)
    {
        names.push(anchor_name(&target.target));
    }
    let mut out = String::new();
    if !names.is_empty() {
        out.push_str("anchor-name:");
        out.push_str(&names.join(","));
    }
    // Every anchor of a popover carries the name made from the popover's id,
    // so the popover points at that one name whatever its anchor is.
    if let (Some(_), Some(id)) = (&attrs.popover, &attrs.id)
        && attrs.if_signal.is_some()
    {
        if !out.is_empty() {
            out.push(';');
        }
        out.push_str("position-anchor:");
        out.push_str(&anchor_name(id));
    }
    out
}

impl<'a> Walk<'a> {
    /// The locale's formatters. A locale tag that does not parse formats
    /// as `en-US`, which is the locale `LocaleFormatter` itself falls back
    /// to when its data will not load.
    fn formatter(&self) -> &'a LocaleFormatter {
        self.formatter.get_or_init(|| {
            let lang: LanguageIdentifier = self
                .locale
                .parse()
                .unwrap_or_else(|_| "en-US".parse().expect("en-US is valid"));
            LocaleFormatter::new(lang)
        })
    }
}

/// Write the page's element tree, starting at the page root, and the node
/// seed that goes with it.
pub fn emit_tree(
    page: &PageSpec,
    spec: &SiteSpec,
    warnings: &mut Vec<String>,
) -> Result<(String, BTreeMap<String, NodeSeed>), EmitError> {
    let mut out = String::new();
    let base = urls::normalize_base(&spec.web.base_path);
    let formatter = OnceCell::new();
    let mut walk = Walk {
        page: &page.key,
        signals: &page.signals,
        in_row: false,
        fills: &page.fills,
        fills_dropped: false,
        unfilled: BTreeSet::new(),
        css_mode: spec.web.css_mode,
        tree: urls::join(&base, &spec.locale.prefix()),
        base,
        keys: spec.keys(),
        entry: &spec.web.entry,
        seen: BTreeSet::new(),
        nodes: &page.nodes,
        seeded: BTreeMap::new(),
        diverged: false,
        locale: &spec.locale.locale,
        formatter: &formatter,
        sizes: spec
            .assets
            .iter()
            .filter_map(|asset| Some((asset.path.as_str(), asset.size?)))
            .collect(),
        hidden: 0,
        eager_used: false,
        runtime: spec.web.runtime,
        foreign: &spec.web.foreign,
        foreign_depth: 0,
        warnings,
        shown_tab: None,
        anchors: {
            let mut anchors = PopoverAnchors::default();
            popover_anchors(&page.ir.root, &mut anchors);
            anchors
        },
    };
    emit_element(&mut out, &page.ir.root, &NodePath::root(), &mut walk)?;
    Ok((out, walk.seeded))
}

fn emit_element(
    out: &mut String,
    element: &Element,
    path: &NodePath,
    walk: &mut Walk<'_>,
) -> Result<(), EmitError> {
    // A component whose body the build could stand in for is already the body
    // by the time the tree gets here. What is left carrying a use site is a
    // component that has to run, and the element is the marker the runtime
    // replaces with what the call returns. Inside a `<for>` row the build read
    // what that call produced and it goes in below; anywhere else the node is
    // not knowable here, so the marker is written as the empty box it is. What
    // the use site wrote inside it goes with the marker when the replacement
    // lands, so writing that would put content in the page the app never has.
    let marker = element.frag_use.is_some();
    let path_text = path.to_string();
    // Inside a row the marker is not the last word: what the component
    // rendered for this row was read off the app that ran it, and the body
    // goes where the box would have. The walk continues into the body at the
    // marker's own path, so the document numbers its nodes the way the
    // runtime numbers the subtree it builds there.
    if let Some(use_site) = &element.frag_use
        && walk.in_row
        && !walk.fills_dropped
    {
        let fills = walk.fills;
        if let Some(body) = fills.body(&path_text) {
            return emit_element(out, body, path, walk);
        }
        let name = use_site.key.clone();
        if walk.unfilled.insert(name.clone()) {
            walk.warnings.push(format!(
                "page `{}`: `{name}` is written inside a `<for>` and the build read no body for \
                 it, so the page carries an empty box the browser fills on load",
                walk.page
            ));
        }
    }
    let ir_tag = if marker {
        FRAGMENT_TAG
    } else {
        element.tag.as_str()
    };
    // A tag with no mapping of its own is one an add-on answers for, or one
    // nothing does. The add-on's is written as the element it names, with the
    // markup's own content inside as what a visitor sees until the add-on
    // takes the element over.
    let foreign = walk.foreign.get(ir_tag);
    let tag = match (html_tag_for(ir_tag), foreign) {
        (Some(tag), _) => tag,
        (None, Some(foreign)) => HtmlTag {
            name: "",
            fixed: &[],
            void: foreign.void,
            control: None,
        },
        (None, None) => {
            return Err(EmitError::UnknownTag {
                page: walk.page.to_string(),
                tag: element.tag.clone(),
            });
        }
    };
    let tag_name = foreign.map_or(tag.name, |f| f.html.as_str());
    if !walk.seen.insert(path_text.clone()) {
        return Err(EmitError::DuplicateNodePath {
            page: walk.page.to_string(),
            path: path_text,
        });
    }
    // A `{name}` in the markup names a global signal, and the page is written
    // with the value the state holds for it, the same way the browser reads it
    // when it builds the same element. A name the state has nothing for keeps
    // its braces, so an authoring typo reads as one.
    let filled = if walk.in_row {
        None
    } else {
        substitute_attrs(
            &element.attrs,
            &element.interpolations,
            &Scope::new(walk.signals),
        )
    };
    let own = filled.as_ref().unwrap_or(&element.attrs);
    // What the element's bindings hold in the state this page is rendered
    // with. An element whose bindings the state answers nothing for is emitted
    // from its own attributes, which is what leaves the authored fallback in
    // the page.
    let formatter = own.format.as_ref().map(|_| walk.formatter());
    let bound = bindings::resolved(ir_tag, own, walk.signals, formatter);
    let resolved = bound.as_ref().unwrap_or(own);
    // What the app wrote onto this node while it ran. The markup does not
    // say it, so the document carries it, and the seed says the document did.
    let written = node_overrides(element, resolved, &path_text, walk);
    let attrs = written.attrs.as_ref().unwrap_or(resolved);

    let mut hidden = false;
    let mut open = false;
    let mut children_are_content = !marker;
    match ir_tag {
        "if" => match element.attrs.if_mode {
            // A hidden branch stays in the document, so the runtime has
            // something to show when the signal turns true.
            IfModeSpec::Hide | IfModeSpec::Mounted => hidden = !branch_taken(element, walk.signals),
            IfModeSpec::Render => children_are_content = branch_taken(element, walk.signals),
        },
        // `<dialog open="signal">` is an `<if mode="hide">` that is also a
        // real dialog: `open` names the signal, not the state. The state is
        // what a browser reads, so it is resolved here. A dialog with no
        // signal is always showing, which is what it does on the desktop.
        // Whether it shows is the `open` attribute alone; a browser hides a
        // closed dialog itself and the reset makes that rule one an author
        // sheet cannot outrank.
        "dialog" => {
            open = element
                .attrs
                .if_signal
                .as_ref()
                .is_none_or(|_| branch_taken(element, walk.signals));
        }
        "for" => children_are_content = false,
        // The tabs a `<tabs>` does not show stay in the document, hidden,
        // so the runtime has them to show.
        "tab" => {
            hidden = element.attrs.tab.as_ref().map(|t| &t.name) != walk.shown_tab.as_ref();
        }
        _ => {}
    }
    // Inside a `<tabs>` the tab it shows is the one its signal names, or its
    // first tab, which is the tab the runtime opens on.
    let outer_tab = if ir_tag == "tabs" {
        let shown = shown_tab(element, walk.signals);
        std::mem::replace(&mut walk.shown_tab, shown)
    } else {
        walk.shown_tab.clone()
    };

    out.push('<');
    out.push_str(tag_name);
    for (name, value) in tag.fixed {
        write_attr(out, name, value);
    }
    // An add-on's element carries the attributes it was written with, as
    // `data-` attributes, so its web half reads them as its desktop half
    // does. Under their own names they would take a meaning in the browser
    // the markup never gave them: a canvas's `width` is its bitmap, a
    // section's `title` a tooltip.
    if foreign.is_some()
        && let Some(authored) = &attrs.widget_attributes
    {
        for (name, value) in authored {
            let well_formed = !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            let own = matches!(name.as_str(), "id" | "class" | "style")
                || name == "lm"
                || name.starts_with("lm-");
            if well_formed && !own {
                write_attr(out, &format!("data-{name}"), value);
            }
        }
    }
    for (name, value) in html_attrs(ir_tag, attrs) {
        // A link and an asset reference are written as the IR holds them,
        // which is a page key and a path relative to the site root. Both
        // become URLs here, where the site's base path and page set are
        // known.
        match name {
            "href" => write_attr(
                out,
                name,
                &urls::page_href(&value, &walk.tree, &walk.keys, walk.entry),
            ),
            "src" => write_attr(out, name, &urls::asset_src(&value, &walk.base)),
            _ => write_attr(out, name, &value),
        }
    }
    if tag.name == "img" {
        write_attr_set(out, &image_attrs(&image_box(attrs, walk)), &written.extra);
    }
    for (name, value) in &written.extra {
        write_attr(out, name, value);
    }
    // Inside an add-on's element the content is the add-on's, not nodes the
    // runtime binds, so nothing there carries a path.
    if walk.foreign_depth == 0 {
        write_attr(out, DATA_LM, &path_text);
    }
    if foreign.is_some() {
        write_attr(out, DATA_LM_FOREIGN, ir_tag);
    }
    let mut style = if walk.css_mode == CssMode::Computed {
        computed_style(attrs)
    } else {
        String::new()
    };
    // The element's inline style: what a run left on the node, which began
    // as the markup's `style` attribute, or with no run that attribute as
    // written. The runtime projects the same list with the same writer.
    let authored: Vec<(String, String)>;
    let inline = if written.style.is_empty() {
        authored = attrs
            .inline_style
            .iter()
            .filter(|(_, value)| !value.contains('{'))
            .cloned()
            .collect();
        &authored
    } else {
        &written.style
    };
    if !inline.is_empty() {
        if !style.is_empty() {
            style.push(';');
        }
        style.push_str(&style_value(inline));
    }
    let anchoring = anchor_style(attrs, &walk.anchors);
    if !anchoring.is_empty() {
        if !style.is_empty() {
            style.push(';');
        }
        style.push_str(&anchoring);
    }
    if ir_tag == "for"
        && let Some(grid) = grid_style(element)
    {
        if !style.is_empty() {
            style.push(';');
        }
        style.push_str(&grid);
    }
    if !style.is_empty() {
        write_attr(out, "style", &style);
    }
    if open {
        write_attr(out, DIALOG_OPEN, "");
    }
    // The strip button of the tab that shows is the one Lumen calls
    // `:selected`. The runtime maintains this mark; the page needs it too, or
    // the current tab is unmarked until the runtime loads and unmarked
    // forever without it.
    if attrs.part == Some(lumen_ir::layout_ir::WidgetPart::TabButton)
        && attrs.tab.as_ref().map(|t| &t.name) == walk.shown_tab.as_ref()
    {
        write_attr(out, DATA_LM_SELECTED, "");
    }
    if hidden {
        write_attr(out, DATA_LM_HIDDEN, "");
    }
    out.push('>');

    if tag.void {
        return Ok(());
    }
    // The control the browser draws this element with comes first, ahead of
    // the element's own text, which is where the caption sits beside the
    // indicator on the desktop.
    if let Some(control) = tag.control {
        emit_control(out, control, ir_tag, attrs);
    }
    if let Some(text) = &attrs.text
        && !text.is_empty()
        && !marker
    {
        out.push_str(&escape_text(text));
    }
    if children_are_content {
        // An image the reader cannot see yet is not the one to fetch with the
        // document, so a hidden branch and a closed dialog do not spend the
        // page's one eager image on what is inside them.
        let out_of_sight = hidden || (ir_tag == "dialog" && !open);
        walk.hidden += u32::from(out_of_sight);
        walk.foreign_depth += u32::from(foreign.is_some());
        for (index, child) in element.children.iter().enumerate() {
            // The indicator the parser synthesized is the control written
            // above, so it stands for no element of its own here. Its index
            // is still its own: dropping it would renumber the caption.
            if child
                .attrs
                .part
                .is_some_and(|part| drawn_by_control(part) && tag.control.is_some())
            {
                continue;
            }
            emit_element(out, child, &path.child(index as u32), walk)?;
        }
        walk.foreign_depth -= u32::from(foreign.is_some());
        walk.hidden -= u32::from(out_of_sight);
    } else if ir_tag == "for" {
        emit_rows(out, element, path, walk)?;
    }
    out.push_str("</");
    out.push_str(tag_name);
    out.push('>');
    walk.shown_tab = outer_tab;
    Ok(())
}

/// The name of the tab a `<tabs>` shows: the one its bound signal names,
/// else its first tab that is not disabled, else its first tab.
fn shown_tab(element: &Element, signals: &SignalEnv) -> Option<String> {
    let tabs: Vec<(&str, bool)> = element
        .children
        .iter()
        .filter(|c| c.tag == "tab")
        .filter_map(|c| Some((c.attrs.tab.as_ref()?.name.as_str(), c.attrs.disabled)))
        .collect();
    let named = element
        .attrs
        .active_signal
        .as_ref()
        .and_then(|signal| signals.global(signal))
        .and_then(|value| tabs.iter().find(|(name, _)| *name == value));
    named
        .or_else(|| tabs.iter().find(|(_, disabled)| !disabled))
        .or_else(|| tabs.first())
        .map(|(name, _)| name.to_string())
}

/// What this `<img>` carries beyond its source.
///
/// The size is the one the build read out of the file it copied, looked up
/// by the path it copied it to, which is what the element's `src` holds by
/// now. A `src` naming anything the build did not copy, an external URL or a
/// placeholder nothing filled in, matches no asset and carries no size.
///
/// The first image in the document that is not inside something hidden is
/// the one the browser fetches straight away, and every image after it waits
/// until the reader scrolls near it. Document order is what an emitter that
/// runs no layout has to go on, and it is the same answer on every machine.
fn image_box(attrs: &Attributes, walk: &mut Walk<'_>) -> ImageBox {
    let size = attrs
        .src
        .as_deref()
        .and_then(|src| walk.sizes.get(src).copied());
    let eager = walk.hidden == 0 && !walk.eager_used;
    walk.eager_used |= eager;
    ImageBox { size, eager }
}

/// Write each attribute the emitter derived that the app has not already set
/// by name. What a script wrote at build time is the value the document
/// carries, rather than a second copy of the attribute the browser reads
/// after it.
fn write_attr_set(
    out: &mut String,
    attrs: &[(&'static str, String)],
    extra: &BTreeMap<String, String>,
) {
    for (name, value) in attrs {
        if !extra.contains_key(*name) {
            write_attr(out, name, value);
        }
    }
}

/// Write the native control an element is drawn by: the `<input>` a
/// `<checkbox>` shows its state in, and the one a `<radio>` does.
///
/// It carries the class of the part it stands for, so the skin rule written
/// for that part reaches it, and the control mark rather than a node path,
/// because the entity the indicator was spawned for has no element here.
fn emit_control(out: &mut String, control: Control, ir_tag: &str, attrs: &Attributes) {
    out.push('<');
    out.push_str(control.name);
    for (name, value) in control.attributes() {
        write_attr(out, name, value);
    }
    for (name, value) in control_attrs(ir_tag, attrs) {
        write_attr(out, name, &value);
    }
    out.push('>');
}

/// What one node wears that its markup does not say.
#[derive(Default)]
struct Overrides {
    /// The element's attributes with the app's class list and text in them,
    /// when either differs from the markup's.
    attrs: Option<Attributes>,
    /// Attributes with no place in the IR bag: `role`, `aria-*`, and
    /// whatever else a script set by name.
    extra: BTreeMap<String, String>,
    /// The inline style the app set.
    style: Vec<(String, String)>,
}

/// The difference between what the app wrote onto a node and what the markup
/// says, recorded in the page's seed on the way past.
///
/// A path that names one node in the run and another in the tree means the
/// app changed the shape of the tree while it ran, which renumbers every
/// sibling after the change. Nothing later can be trusted to name the same
/// node in both halves, so the overrides stop there and the page is written
/// from its markup alone.
fn node_overrides(
    element: &Element,
    attrs: &Attributes,
    path: &str,
    walk: &mut Walk<'_>,
) -> Overrides {
    if walk.diverged {
        return Overrides::default();
    }
    let Some(record) = walk.nodes.get(path) else {
        return Overrides::default();
    };
    if record.tag != element.tag {
        walk.diverged = true;
        walk.warnings.push(format!(
            "page `{}`: the app changed the shape of the tree while it ran, so what it wrote \
             onto nodes is not written into the document",
            walk.page
        ));
        return Overrides::default();
    }

    let mut over = Overrides::default();
    let mut seed = NodeSeed::default();
    let mut own = attrs.clone();
    let mut replaced = false;
    if record.classes != attrs.classes {
        seed.classes = Some(record.classes.clone());
        own.classes = record.classes.clone();
        replaced = true;
    }
    // A translatable element keeps the text the catalogue gave it. The app
    // runs once and every locale is emitted from that one run, so its text
    // is the default locale's and writing it here would put that string in
    // every other locale's document.
    //
    // A node the run holds no text for is left alone rather than emptied: an
    // element whose text lives somewhere other than a text node, such as a
    // form control's value, has none to record.
    if let Some(text) = &record.text
        && element.attrs.translatable.is_none()
        && text != attrs.text.as_deref().unwrap_or_default()
    {
        seed.text = Some(text.clone());
        own.text = Some(text.clone());
        replaced = true;
    }
    // The spawner writes neither of these, so whatever a node carries after a
    // run is the app's, whole.
    if !record.attrs.is_empty() {
        seed.attrs = record.attrs.clone();
        over.extra = record.attrs.clone();
    }
    if !record.style.is_empty() {
        seed.style = record.style.clone();
        over.style = record.style.clone();
    }
    if replaced {
        over.attrs = Some(own);
    }
    if !seed.is_empty() {
        walk.seeded.insert(path.to_string(), seed);
    }
    over
}

/// Write one instance of a `<for>` block's row template per row of the array
/// it iterates, up to what [`row_limit`] leaves the runtime to build.
///
/// A row element's identity is its FLAT position in the block's child list,
/// not the row number: the reconciler spawns one entity per template element
/// per row as flat siblings, and the runtime numbers those siblings by
/// position when it looks for the element each one belongs to. A block whose
/// template is two elements therefore starts its second row at slot 2.
///
/// The rows are not put through the cascade again. The browser has its own
/// over the same stylesheet, which is why the reconciler leaves a row
/// unresolved in a page too.
fn emit_rows(
    out: &mut String,
    element: &Element,
    path: &NodePath,
    walk: &mut Walk<'_>,
) -> Result<(), EmitError> {
    let Some(name) = &element.attrs.each else {
        return Ok(());
    };
    // The signal environment outlives the walk, so reading the rows out of it
    // does not stand in the way of writing the document.
    let signals = walk.signals;
    let Some(rows) = signals.rows(name).filter(|rows| !rows.is_empty()) else {
        return Ok(());
    };
    let body = &element.children;
    if body.is_empty() {
        return Ok(());
    }
    // The bodies were read off an app holding one list; a page written from a
    // different one would put a card built for a row it does not show. Only
    // reachable under `prerender = "seeds"`, where the pages are written with
    // the declared state and the app may have rewritten the list as it
    // settled.
    let mismatch = match walk.fills.block(&path.to_string()) {
        Some((array, count)) => array != name.as_str() || count != rows.len(),
        None => false,
    };
    if mismatch && !walk.fills_dropped {
        walk.warnings.push(format!(
            "page `{}`: `<for each=\"{name}\">` is written with {} rows and the build read the \
             components of a different list, so its rows carry empty boxes the browser fills on \
             load",
            walk.page,
            rows.len()
        ));
    }
    let dropped = walk.fills_dropped;
    walk.fills_dropped = dropped || mismatch;

    let missing: RefCell<BTreeSet<String>> = RefCell::new(BTreeSet::new());
    let report = |field: &str| {
        missing.borrow_mut().insert(field.to_string());
    };
    let outside = std::mem::replace(&mut walk.in_row, true);
    let limit = row_limit(element, rows.len(), walk.runtime);
    for (index, item) in rows.iter().take(limit).enumerate() {
        let scope = Scope::new(signals)
            .with_row(item, index)
            .reporting_to(&report);
        for (offset, template) in body.iter().enumerate() {
            let slot = index * body.len() + offset;
            let instance = substitute_element(template, &scope);
            emit_element(out, &instance, &path.row(slot as u32), walk)?;
        }
    }
    walk.in_row = outside;
    walk.fills_dropped = dropped;
    for field in missing.into_inner() {
        walk.warnings.push(format!(
            "page `{}`: `<for each=\"{name}\">` reads row field `{field}`, which its records do \
             not carry; it renders empty",
            walk.page
        ));
    }
    Ok(())
}

/// How tall a first screen is taken to be, in CSS pixels. Nominal, and
/// bigger than most: a reader who never runs the script gets the top of a
/// virtualized list whole, and the runtime builds the rest below it.
const FOLD_PX: f32 = 1080.0;

/// How wide a first screen is taken to be, in CSS pixels, for a virtualized
/// grid. Nominal, and wide: the gap between cells is the stylesheet's, which
/// the build does not resolve, so a grid row is counted as if it had none.
const FOLD_WIDTH_PX: f32 = 1920.0;

/// How many of a `<for>` block's rows the document carries.
///
/// Every row, except for a virtualized block on a page whose runtime mounts
/// the whole list on load. There the document carries the rows a first
/// screen shows and the runtime adopts them, which keeps a five-thousand-row
/// grid from being written out as a megabyte of markup nobody reads. A page
/// with no runtime is final, so it carries the list whole however long it is.
fn row_limit(element: &Element, len: usize, runtime: bool) -> usize {
    if !element.attrs.virtualized || !runtime {
        return len;
    }
    // The row height the spawner reads, with the same default and the same
    // guard against a zero or negative one.
    let row_height = element.attrs.row_height.unwrap_or(32.0).max(1.0);
    let rows = (FOLD_PX / row_height).ceil().max(1.0) as usize;
    // A grid's first screen is as many grid rows, each as many cells as a
    // wide screen holds.
    let columns = element.attrs.cell_width.map_or(1, |w| {
        (FOLD_WIDTH_PX / w.max(1.0)).floor().max(1.0) as usize
    });
    len.min(rows * columns)
}

/// The inline style that lays a virtualized grid out: the browser wraps its
/// cells into as many fixed-width columns as fit, as the desktop reconciler
/// does, and scrolls them itself. The gap between cells is the stylesheet's.
/// `None` for a block that is not a grid.
fn grid_style(element: &Element) -> Option<String> {
    let attrs = &element.attrs;
    let cell_width = attrs.cell_width.filter(|_| attrs.virtualized)?.max(1.0);
    let row_height = attrs.row_height.unwrap_or(32.0).max(1.0);
    Some(format!(
        "display:grid;grid-template-columns:repeat(auto-fill,{cell_width}px);\
         grid-auto-rows:{row_height}px"
    ))
}

/// What Lumen's cascade resolved for this element, as an inline style.
///
/// Only what a browser can be told this way survives: a value that stands
/// for a state (a hover fill) or for a knob with no CSS property behind it
/// has nowhere to land on an element.
fn computed_style(attrs: &Attributes) -> String {
    let mut out = String::new();
    for (name, value) in computed_style_map(attrs) {
        let Emission::Plain(decls) = rewrite_property(&name, &value) else {
            continue;
        };
        for decl in decls {
            if !out.is_empty() {
                out.push(';');
            }
            out.push_str(&decl.name);
            out.push(':');
            out.push_str(&decl.value);
        }
    }
    out
}

/// Whether an `<if>` block's condition holds in the state being rendered.
///
/// With `eq` the signal has to equal that value; without it, any truthy
/// value will do. This is the rule the desktop reconciler applies.
fn branch_taken(element: &Element, signals: &SignalEnv) -> bool {
    let Some(signal) = &element.attrs.if_signal else {
        return false;
    };
    match &element.attrs.if_eq {
        Some(expected) => signals.global(signal) == Some(expected.as_str()),
        None => signals.is_truthy(signal),
    }
}

fn write_attr(out: &mut String, name: &str, value: &str) {
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    out.push_str(&escape_attr(value));
    out.push('"');
}
