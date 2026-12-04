//! `LayoutIR::spawn_into` walks the IR tree and spawns entities into the main world.
//!
//! Maps:
//!
//! * `width` / `height` / `flex` / `padding` / `margin` -> [`Style`].
//! * `bg` + `radius` + `shadow` -> [`Visuals`].
//! * `text` -> [`TextContent`]; color/size/align/wrap/max-lines -> [`TextStyle`].
//! * `scroll` -> [`Scroll`] (with inline velocity) + [`ScrollOffset`].
//! * `tab-index` -> [`TabIndex`].
//! * Every spawned entity carries [`DirtyLayout`] so taffy runs on first tick.
//! * Children link to parents via [`ChildOf`].

use crate::computed::{ComputedStyle, StyleContext};
use lumen_core::components::AuthoredStrings;
use lumen_core::style_overrides::{Live, StyleOwner, StyleValues};

use lumen_core::property_store::PropertyStore;
use lumen_core::signals::signal_is_truthy;
use lumen_ir::interpolate::{Scope, element_carries_placeholder, substitute_element};
use lumen_ir::layout_ir::{Attributes, BindKind, Element, LayoutIR};
use lumen_ir::translate::{TranslatedStrings, translate};

/// `<if mode="...">` policy. `Render` despawn/respawns the subtree on
/// each transition (default; cheap state-wise but loses focus / scroll
/// / per-row signals across show/hide). `Hide` mounts once and toggles
/// `Visible(bool)` on every descendant, preserving state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum IfMode {
    /// Despawn the body on falsy -> truthy -> despawn each transition.
    #[default]
    Render,
    /// Mount once; toggle `Visible` on falsy / truthy.
    Hide,
    /// Mount with the block, open or not; toggle `Visible` on falsy /
    /// truthy.
    Mounted,
}

impl From<lumen_ir::layout_ir::IfModeSpec> for IfMode {
    fn from(s: lumen_ir::layout_ir::IfModeSpec) -> Self {
        use lumen_ir::layout_ir::IfModeSpec;
        match s {
            IfModeSpec::Render => IfMode::Render,
            IfModeSpec::Hide => IfMode::Hide,
            IfModeSpec::Mounted => IfMode::Mounted,
        }
    }
}

/// Empty marker added alongside [`IfMarker`] for entities spawned from
/// a `<dialog>` tag. Drives Esc-to-close + the focus trap
/// (`lumen_core::components::FocusBoundary` is inserted alongside).
/// The `IfMarker` carries the bound `open` signal name; this marker
/// just distinguishes dialogs from generic `<if>` blocks.
#[derive(bevy_ecs::component::Component, Clone, Copy, Debug, Default)]
pub struct DialogMarker;

/// The typography role an element was written with (`type-role="title-lg"`).
/// Its text size is computed from it, and a restyle recomputes that from
/// here; the attribute is the element's own, not a style a rule can set.
#[derive(bevy_ecs::component::Component, Clone, Debug, PartialEq, Eq)]
pub struct TypographyRole(pub std::sync::Arc<str>);

/// `autofocus="true"` marker: when the containing `<dialog>` opens,
/// [`manage_dialog_lifecycle`] moves focus here first.
#[derive(bevy_ecs::component::Component, Clone, Copy, Debug, Default)]
pub struct AutoFocus;

/// `<button default="true">` marker: the dialog's DEFAULT button (Qt
/// `QPushButton::setDefault`). Enter anywhere in the dialog activates
/// it ([`activate_dialog_default_on_enter`]), and a close that went
/// through it fires the `accepted` hook instead of `rejected`.
#[derive(bevy_ecs::component::Component, Clone, Copy, Debug, Default)]
pub struct DefaultButton;

/// Per-dialog open/close bookkeeping maintained by
/// [`manage_dialog_lifecycle`] - mirrors
/// `lumen_primitives::PopupNavSession` for popups.
#[derive(bevy_ecs::component::Component, Clone, Debug, Default)]
pub struct DialogSession {
    /// Open state last observed (edge detector).
    pub open: bool,
    /// Initial focus still pending: the dialog body mounts via
    /// deferred commands one tick after the open edge, so the focus
    /// pass retries until a target exists.
    pub needs_focus: bool,
    /// Focus holder at open time, restored on close (Qt/web modal
    /// focus-restore contract).
    pub prev_focus: Option<Entity>,
    /// Whether the pre-open holder carried `FocusVisible`.
    pub prev_focus_visible: bool,
    /// The default button was activated during this open cycle -
    /// resolves the close as `accepted` (exactly one of
    /// accepted/rejected fires, on the close edge).
    pub pending_accept: bool,
}

/// Marker for an `<if signal="...">` block. The reconciler mounts /
/// dismounts the subtree based on the named signal's truthiness, or -
/// when [`Self::eq`] is `Some`- on value equality.
///
/// A hidden [`IfMode::Hide`] block holds `display: none` in
/// [`StyleOverrides`](lumen_core::style_overrides::StyleOverrides) (spec
/// section 17.4: space is released and the relayout comes free via
/// `Changed<Style>`), and lets go when it shows, so it shows with the
/// display its styles give it then.
#[derive(bevy_ecs::component::Component, Clone, Debug)]
#[require(lumen_core::style_overrides::StyleOverrides)]
pub struct IfMarker {
    /// Signal name to evaluate.
    pub signal_name: String,
    /// Markup children kept around as the body template - spawned when
    /// truthy, despawned when not.
    pub body: Vec<Element>,
    /// Last-known mount state so we can detect transitions cheaply.
    pub currently_mounted: bool,
    /// How to handle the transition (despawn vs hide).
    pub mode: IfMode,
    /// When `Some(expected)`, mounts only when `Signals[signal_name] == expected`.
    /// When `None`, mounts when `Signals[signal_name]` is non-empty and not literal `"false"`/`"0"`.
    pub eq: Option<String>,
    /// The visibility state last applied to the entity (`None` = never
    /// applied). The reconciler only touches
    /// `Style` / `Visible` on a transition - re-inserting every tick
    /// kept `FrameDirty` permanently set (D5).
    pub applied_visible: Option<bool>,
}

impl StyleOwner for IfMarker {
    const RANK: u8 = 20;
}

impl StyleOwner for ForMarker {
    const RANK: u8 = 20;
}

/// Marker for a `<for each="...">` block. The reconciler reads the referenced [`ArraySignals`] entry each tick,
/// expands `body` once per item (substituting `{field}` placeholders against the item record), and spawns/despawns child entities to match.
/// The reconciler compares the key sequence it built last tick with the new one: an unchanged sequence mounts
/// nothing, an appended prefix spawns only the new rows, a truncated prefix despawns only the trailing rows, and
/// anything else (reorder, mid-insert, mid-remove) is a full despawn-and-respawn. A row whose key is kept but whose
/// record changed is updated in place, on the entities it already has. `key_field` names the record field the keys
/// come from; without it the item index is the key.
///
/// A virtualized block holds its width and height in
/// [`StyleOverrides`](lumen_core::style_overrides::StyleOverrides), sized
/// to every row it could show.
#[derive(bevy_ecs::component::Component, Clone, Debug)]
#[require(lumen_core::style_overrides::StyleOverrides)]
pub struct ForMarker {
    /// Name of the `ArraySignals` entry to iterate.
    pub array_name: String,
    /// Template body - the markup children of the `<for>` element.
    pub body: Vec<Element>,
    /// Stable-id field within each record (e.g. `"id"`). Optional; without
    /// it the reconciler keys rows by item index.
    pub key_field: Option<String>,
    /// `<for virtualized="true">` opt-in. When set, and when the scene policy
    /// leaves the windowing to the reconciler, it spawns only rows in the
    /// visible scroll window plus a small buffer; each row is
    /// absolute-positioned via inline `inset` from `row_height * row_index`.
    pub virtualized: bool,
    /// Per-row pixel height used by the virtualization windowing math.
    /// Required when `virtualized = true`. Default 32 px when authors
    /// turn on `virtualized` without specifying `row-height`.
    pub row_height: f32,
    /// `cell-width`: a virtualized block with one lays its items out as a
    /// grid of `cell_width` x `row_height` cells, as many to a grid row as
    /// its width holds. `None` is the one-item-per-row list.
    pub cell_width: Option<f32>,
    /// The grid geometry the mounted cells were slotted with, so a change
    /// in the block's width or gap re-slots them. `None` for a list, and
    /// for a grid before its first layout.
    pub grid: Option<GridGeometry>,
    /// The item range last reported with a
    /// [`MountedRangeChanged`](lumen_core::signals::MountedRangeChanged).
    pub range: std::ops::Range<usize>,
    /// The `(row_index, key)` pairs currently mounted, in child-list order
    /// (each entry owns `body.len()` consecutive children). The key is the
    /// record's `key_field`, or its index when the block names none. Rows
    /// are matched by key against the array on every change, so a row
    /// whose key stays keeps its entities; a virtualized block holds only
    /// the rows in its window here.
    pub rows: Vec<(usize, String)>,
    /// Virtualized only: the body template with the CSS cascade already
    /// applied (cascade-once-per-template). `None` until first use and
    /// after every stylesheet change; rebuilt lazily by the reconciler.
    /// Skipped (per-row cascade instead) when the template's `id` /
    /// `class` attrs contain `{...}` placeholders, because then selector
    /// matching depends on per-row substitution results.
    pub cascaded_body: Option<std::sync::Arc<Vec<Element>>>,
    /// The record each mounted row was built from, in the order of
    /// [`Self::rows`].
    /// A kept row whose record no longer matches its entry here has its
    /// placeholders resolved again and written onto the entities it
    /// already has.
    pub row_items: Vec<ArrayItem>,
}

/// How a virtualized grid places its cells: how many fit a grid row and the
/// spacing between them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridGeometry {
    /// Cells per grid row, at least one.
    pub columns: usize,
    /// Width of one cell.
    pub cell_width: f32,
    /// The block's CSS `column-gap`.
    pub column_gap: f32,
    /// The block's CSS `row-gap`.
    pub row_gap: f32,
}

impl GridGeometry {
    /// The geometry of a grid of `cell_width`-wide cells in a block whose
    /// content area is `width` wide, spaced by the block's `gap`: as many
    /// cells as fit with a gap between each pair, and never fewer than one,
    /// like `grid-template-columns: repeat(auto-fill, <cell_width>)`. A
    /// percentage column gap resolves against `width`; a percentage row gap
    /// has no definite height to resolve against and counts as zero.
    pub fn new(cell_width: f32, width: f32, gap: lumen_core::components::Gap) -> Self {
        let cell_width = cell_width.max(1.0);
        let column_gap = gap
            .column_pct
            .map_or(gap.column, |pct| pct / 100.0 * width)
            .max(0.0);
        let row_gap = if gap.row_pct.is_some() {
            0.0
        } else {
            gap.row.max(0.0)
        };
        let columns = ((width.max(0.0) + column_gap) / (cell_width + column_gap)).floor();
        Self {
            columns: (columns as usize).max(1),
            cell_width,
            column_gap,
            row_gap,
        }
    }
}

/// Who mounts the rows of a virtualized `<for>`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Virtualization {
    /// The reconciler windows the rows itself: it reads the nearest
    /// `<scroll>` ancestor, mounts the visible band plus an overscan buffer,
    /// and absolute-positions each row. What a desktop app does.
    #[default]
    Enabled,
    /// The presentation layer already windows long lists, so the reconciler
    /// mounts every row and leaves `virtualized="true"` to it.
    HostManaged,
}

/// Who resolves the styles of a `<for>` row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowStyle {
    /// The reconciler runs the CSS cascade over each row it builds, so the
    /// spawned entities carry resolved values. What a desktop app does.
    #[default]
    Cascade,
    /// The presentation layer has its own cascade over the same stylesheet,
    /// so the reconciler leaves row markup unresolved rather than doing the
    /// work twice.
    HostStyled,
}

/// What the presentation layer under this scene already does for itself, so
/// [`reconcile_for_blocks`] can stop doing it.
///
/// The defaults are what a desktop app needs, and a world with no policy
/// resource behaves as the defaults do. A host that brings its own windowing
/// or its own cascade inserts a policy saying so.
#[derive(bevy_ecs::resource::Resource, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScenePolicy {
    /// Who mounts the rows of a virtualized `<for>`.
    pub virtualization: Virtualization,
    /// Who resolves the styles of a `<for>` row.
    pub row_style: RowStyle,
}

use bevy_ecs::prelude::*;
use lumen_core::prelude::*;
use lumen_core::signals::ArrayItem;

// The typography-role -> px table moved to `lumen-ir` (it backs the
// `Attributes -> TextStyle` conversion, which the orphan rule forced into
// `lumen-ir`). Re-export it so `crate::spawn::typography_role_to_px` - used
// by `run::restyle` - keeps resolving.
pub use lumen_ir::typography_role_to_px;

/// Spawn an IR tree into a main world. Defined as a local extension trait
/// because [`LayoutIR`] now lives in `lumen-ir` and an inherent `impl` on a
/// foreign type isn't allowed; the spawn logic (which drives `lumenc`'s ECS
/// walker) stays here.
pub trait SpawnIntoWorld {
    /// Spawn the IR tree into the given main world. Returns the root entity.
    fn spawn_into(&self, world: &mut World) -> Entity;
}

impl SpawnIntoWorld for LayoutIR {
    fn spawn_into(&self, world: &mut World) -> Entity {
        if let Some(sheet) = self.combined_stylesheet.clone() {
            world.insert_resource(LumenStylesheet(sheet));
        }
        let root = spawn_subtree(world, &self.root, None, Placeholders::Unresolved);
        install_document_root(world, root);
        root
    }
}

/// The entity the app's markup tree was spawned onto. Whoever writes the
/// root - `set_root_class`, the OS theme follow, the class-change
/// watcher - asks here rather than guessing from the hierarchy, so there
/// is one answer and it does not depend on the root happening to carry a
/// class or on hot reload being on. A respawn (hot reload) overwrites it.
#[derive(Resource, Debug, Clone, Copy)]
pub struct DocumentRoot(pub Entity);

/// Record `root` as the [`DocumentRoot`].
///
/// Every assembly records it, because everything that writes the root -
/// `set_root_class`, the desktop's class-change watcher - asks here rather
/// than guessing from the hierarchy. It used to be recorded by the desktop
/// alone, which is why `set_root_class` reached nothing in a page or a
/// server render.
pub fn install_document_root(world: &mut World, root: Entity) {
    world.insert_resource(DocumentRoot(root));
}

/// A compiled app spawns its tree and the fragments that tree names.
///
/// The tree alone is not the whole app: a `<template>` body and an `lmn!`
/// block travel beside it in the artifact, and a script instantiates one by
/// key while the app runs. Taking both from the artifact in one call is what
/// keeps a page, a server render and a window building the same subtree,
/// rather than each remembering to install the table on its own.
impl SpawnIntoWorld for lumen_ir::artifact::CompiledApp {
    fn spawn_into(&self, world: &mut World) -> Entity {
        crate::fragments::install(world, self.fragments.clone());
        self.ir.spawn_into(world)
    }
}

/// Whether a subtree still carries `{...}` placeholders for the spawner to
/// resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placeholders {
    /// The tree is as the markup wrote it, so a `{name}` in it names a global
    /// signal and is resolved against the app's current state on the way in.
    Unresolved,
    /// Something already walked this tree with the scope that owns it: a
    /// `<for>` row, a fragment instantiation, or the tree an `<if>` body
    /// arrived inside. What braces are left in it are text, and a second pass
    /// would read a value that arrived as data as markup.
    Resolved,
}

/// Spawn an [`Element`] subtree under `parent` (or as a new root when
/// `None`) WITHOUT touching the global [`LumenStylesheet`] resource.
///
/// Used by the dev-only devtools overlay mount: it applies its own isolated
/// stylesheet to the overlay IR before spawning, so it must not clobber the
/// app's `<for>`-reconciler stylesheet the way [`LayoutIR::spawn_into`] does.
pub fn spawn_subtree(
    world: &mut World,
    el: &Element,
    parent: Option<Entity>,
    placeholders: Placeholders,
) -> Entity {
    match with_globals_resolved(world, el, placeholders) {
        Some(resolved) => spawn_element(world, &resolved, parent),
        None => spawn_element(world, el, parent),
    }
}

/// The subtree with every `{name}` its globals answer resolved, or `None`
/// when there was nothing to resolve.
///
/// A global placeholder is read once, when the element is built. That is the
/// same moment the web emitter reads it while writing the page, which is what
/// makes a browser's first pass over a rendered document find the text it was
/// going to write already there. A value that changes afterwards wants
/// `bind-text`, which is a binding rather than a string built once.
fn with_globals_resolved(
    world: &World,
    el: &Element,
    placeholders: Placeholders,
) -> Option<Element> {
    if placeholders == Placeholders::Resolved || !tree_carries_placeholder(el) {
        return None;
    }
    let store = world.get_resource::<PropertyStore>()?;
    Some(substitute_element(el, &Scope::new(store)))
}

/// Whether anything in the subtree carries a placeholder, so a tree with none
/// is spawned from the IR itself rather than from a copy of it.
fn tree_carries_placeholder(el: &Element) -> bool {
    element_carries_placeholder(el) || el.children.iter().any(tree_carries_placeholder)
}

/// World-resource wrapper for the combined skin + user CSS so the
/// for-block reconciler can re-apply matching rules to runtime-
/// substituted template clones.
#[derive(Resource, Clone)]
pub struct LumenStylesheet(pub lumen_ir::css::Stylesheet);

/// Backing counter for [`lumen_core::components::DocumentOrder`]. One per
/// world; `next_document_order` bumps it once per spawned element.
#[derive(Resource, Default)]
struct DocumentOrderCounter(u32);

/// Next value for [`lumen_core::components::DocumentOrder`], assigned in
/// the exact sequence `spawn_element` visits the parsed tree (depth-first,
/// parent before children, siblings in markup order). Must run before the
/// entity's `world.spawn(..)` call - `EntityWorldMut` holds `world`
/// exclusively for its lifetime, so the resource bump can't be interleaved
/// once that borrow starts.
///
/// This is the seed only. A subtree that mounts later - an `<if>` body,
/// a `<for>` row, a node a script appends - continues the same counter,
/// which places it after everything already in the world rather than
/// where it sits in the tree. [`renumber_document_order`] restates the
/// value from the live hierarchy once the shape settles.
fn next_document_order(world: &mut World) -> u32 {
    let mut counter = world.get_resource_or_insert_with(DocumentOrderCounter::default);
    let n = counter.0;
    counter.0 = counter.0.wrapping_add(1);
    n
}

/// Restate [`lumen_core::components::DocumentOrder`] from the live
/// hierarchy, so it means "where this element sits in the document"
/// rather than "when it was spawned".
///
/// The spawn counter is only markup order for the tree the build walked.
/// Anything that mounts afterwards is numbered at mount time, which puts
/// it behind every element already in the world: a button inside an
/// `<if>` was thrown past the whole list beside it, and the longer that
/// list, the further Tab jumped over the button. Short lists hid the
/// defect, because a couple of stops out of place still looks right.
///
/// The walk is depth-first, parent before children, siblings in
/// `Children` order - which is the order they were attached, so it is
/// markup order for the initial tree and mount order within a
/// reconciler's own body. Roots are visited in their existing order, so
/// a second root (the error banner, the devtools overlay) keeps its
/// place. Only entities whose number actually moves are written, so a
/// steady tree costs one query and nothing else.
pub fn renumber_document_order(
    mut commands: bevy_ecs::system::Commands,
    reshaped: bevy_ecs::system::Query<(), Changed<bevy_ecs::hierarchy::Children>>,
    roots: bevy_ecs::system::Query<
        (Entity, &lumen_core::components::DocumentOrder),
        Without<bevy_ecs::hierarchy::ChildOf>,
    >,
    children: bevy_ecs::system::Query<&bevy_ecs::hierarchy::Children>,
    orders: bevy_ecs::system::Query<&lumen_core::components::DocumentOrder>,
) {
    // Nothing gained or lost a child this tick, so every relative
    // position still holds.
    if reshaped.is_empty() {
        return;
    }
    let mut top: Vec<(u32, Entity)> = roots.iter().map(|(e, d)| (d.0, e)).collect();
    lumen_core::order::sort_by_rank(&mut top, |&(order, e)| {
        lumen_core::order::rank_then_entity(order, e)
    });
    // Depth-first with an explicit stack: an app can nest deeper than a
    // recursive walk is comfortable with.
    let mut stack: Vec<Entity> = top.into_iter().rev().map(|(_, e)| e).collect();
    let mut n: u32 = 0;
    while let Some(e) = stack.pop() {
        if orders.get(e).ok().map(|d| d.0) != Some(n) {
            // `try_insert`, because a later system in the same stage can
            // despawn an entity this walk just numbered - a script
            // handler rebuilding a list does exactly that - and the
            // write lands after it. Losing the number is the right
            // outcome there: the entity is gone, and the despawn
            // reshapes the tree, so the next tick walks it again.
            commands
                .entity(e)
                .try_insert(lumen_core::components::DocumentOrder(n));
        }
        n = n.wrapping_add(1);
        if let Ok(kids) = children.get(e) {
            for kid in kids.iter().rev() {
                stack.push(kid);
            }
        }
    }
}

/// The strings an element shows in the app's locale.
///
/// A `translatable="key"` element reads each of them off the catalogue
/// message that key names, which is [`lumen_ir::translate::translate`]'s
/// rule, shared with the web emitter so a page built for a locale reads
/// like the app run in it. The spawner uses three of the four it returns;
/// nothing on the desktop reads `alt`.
///
/// A `format="<spec>"` then renders whatever text is left for the app's
/// locale. Both the catalogue and the formatter come off
/// [`lumen_core::i18n::AppI18n`], the app's own half of the seam, rather
/// than the process-wide hooks the script hosts use: a process running two
/// Lumen apps must not render one app's markup in the other's locale. Text
/// the spec cannot read stands as it is, so a translated sentence under a
/// `number` format is still the sentence.
///
/// The spawner calls this once per element, and
/// [`crate::i18n::retranslate_on_locale_change`] calls it again for every
/// element that kept its [`AuthoredStrings`] when the app changes locale.
/// The open signal of the menu `from` or one of its ancestors is, if any.
pub fn menu_open_signal_above(world: &World, from: Option<Entity>) -> Option<String> {
    let mut at = from;
    while let Some(e) = at {
        if let Some(panel) = world.get::<lumen_primitives::Popover>(e) {
            return Some(panel.open_signal.clone());
        }
        at = world.get::<ChildOf>(e).map(ChildOf::parent);
    }
    None
}

/// One rule, asked twice.
pub fn resolve_strings(
    i18n: Option<&lumen_core::i18n::AppI18n>,
    authored: &AuthoredStrings,
    format: Option<&str>,
) -> TranslatedStrings {
    let mut strings = translate(authored, &|key| {
        i18n.and_then(|i18n| i18n.try_translate(key))
    });
    let (Some(text), Some(spec)) = (&strings.text, format) else {
        return strings;
    };
    if let Some(formatted) = i18n.and_then(|i18n| i18n.format(spec, text)) {
        strings.text = Some(formatted);
    }
    strings
}

/// Alpha multiplier applied to a disabled entity when neither
/// `disabled-bg` nor an explicit `:disabled { opacity }` was authored.
/// CSS `disabled-opacity` (`Attributes::disabled_opacity_default`)
/// overrides it; this is the single Rust-side fallback.
pub(crate) const DISABLED_OPACITY_DEFAULT: f32 = 0.5;

/// Read a `<toggle>` / `<switch>` track palette out of the cascaded
/// attributes: the resting `bg` while unchecked, `:checked { bg }` while
/// checked, `:disabled { bg }` while disabled.
///
/// `base` supplies each slot the cascade did not set: the built-in
/// tokens at spawn, so a control is readable with no CSS at all, and the
/// live palette on a restyle, so a theme flip that touches only one
/// state leaves the others where markup put them.
pub fn track_style_over(
    base: lumen_primitives::TrackStyle,
    attrs: &Attributes,
) -> lumen_primitives::TrackStyle {
    lumen_primitives::TrackStyle {
        checked_bg: attrs.checked_bg.map(Into::into).unwrap_or(base.checked_bg),
        unchecked_bg: attrs
            .bg
            .as_ref()
            .and_then(|b| Fill::try_from(b).ok()?.as_solid())
            .unwrap_or(base.unchecked_bg),
        disabled_bg: attrs.disabled_bg.map(Into::into).or(base.disabled_bg),
    }
}

/// Points an element's background at the image its `bg` names, or takes a
/// background image away when `bg` names a colour or a gradient instead.
///
/// The image travels the same road as an `<image src>`: an
/// [`lumen_assets::ImageSource`] the asset pipeline resolves, decodes and
/// caches, marked [`lumen_assets::BackgroundImage`] so it paints behind
/// the content and never sizes the element. An `<image>` keeps its `src` as
/// its one source, so a `bg` image on one is ignored.
///
/// `attrs` is the element's whole resolved style: with no `bg` left, an
/// image the element had is taken away, and with no `bg-fit` the image
/// covers the box.
pub fn apply_background_image(
    ent: &mut bevy_ecs::world::EntityWorldMut<'_>,
    tag: &str,
    attrs: &Attributes,
) {
    use lumen_assets::{
        BackgroundImage, Enqueued, ImageLoadFailed, ImageSource, LoadedImage, LoadedSvg,
    };
    use lumen_ir::layout_ir::BgSpec;
    if tag == "image" {
        return;
    }
    let current = ent.get::<BackgroundImage>().copied();
    match &attrs.bg {
        Some(BgSpec::Image(path)) => {
            let source = lumen_assets::resolve_source_path(path);
            if current.is_none() || ent.get::<ImageSource>().is_none_or(|s| s.0 != source) {
                restart_image(ent, Some(source));
            }
            let fit = attrs.bg_fit.map(ImageFit::from).unwrap_or(ImageFit::Cover);
            if current != Some(BackgroundImage { fit }) {
                ent.insert(BackgroundImage { fit });
            }
        }
        Some(_) | None => {
            if current.is_some() {
                ent.remove::<(
                    BackgroundImage,
                    ImageSource,
                    LoadedImage,
                    LoadedSvg,
                    ImageLoadFailed,
                    Enqueued,
                )>();
            }
        }
    }
}

/// Point an `<image>` at the file its `src` names, resolved the way every
/// authored asset path is: a relative path against the app directory, an
/// absolute one as written. A `src` a `<for>` row's placeholder fills in is
/// resolved here, once it holds the record's value, so a record can name a
/// file anywhere. A new source starts from nothing, so the element shows
/// the new file rather than the bitmap it had; `None` takes the source away.
pub fn set_image_source(ent: &mut bevy_ecs::world::EntityWorldMut<'_>, src: Option<&str>) {
    let source = src.map(lumen_assets::resolve_source_path);
    if ent.get::<lumen_assets::ImageSource>().map(|s| &s.0) == source.as_ref() {
        return;
    }
    restart_image(ent, source);
}

/// Point an element's image at `source` from nothing: the old bitmap goes,
/// and a decode still out for the old path is made stale so it cannot land
/// on top of the new one. `None` takes the source away.
fn restart_image(
    ent: &mut bevy_ecs::world::EntityWorldMut<'_>,
    source: Option<std::path::PathBuf>,
) {
    use lumen_assets::{
        AssetServer, Enqueued, ImageLoadFailed, ImageSource, LoadedImage, LoadedSvg,
    };
    ent.remove::<(LoadedImage, LoadedSvg, ImageLoadFailed, Enqueued)>();
    let id = ent.id();
    ent.world_scope(|world| {
        if let Some(mut server) = world.get_resource_mut::<AssetServer>() {
            server.bump_request_id(id);
        }
    });
    match source {
        Some(source) => ent.insert(ImageSource(source)),
        None => ent.remove::<ImageSource>(),
    };
}

/// Put the element's CSS mask on it as a [`MaskImage`], or take it off when
/// its styles no longer name one. Touches the component only when the mask
/// changed, so an unmasked element is never written.
///
/// [`MaskImage`]: lumen_core::components::MaskImage
pub fn apply_mask_image(ent: &mut bevy_ecs::world::EntityWorldMut<'_>, attrs: &Attributes) {
    use lumen_core::components::MaskImage;
    let want = attrs.mask().map(|(path, layout)| MaskImage {
        source: lumen_assets::resolve_source_path(&path),
        layout,
    });
    match want {
        Some(mask) => {
            if ent.get::<MaskImage>() != Some(&mask) {
                ent.insert(mask);
            }
        }
        None => {
            if ent.contains::<MaskImage>() {
                ent.remove::<MaskImage>();
            }
        }
    }
}

/// The in-app drag source a `drag-payload` attribute publishes, under the
/// kind `drag-type` names (`text/plain` without one). An empty payload names
/// the element by its `id`.
fn drag_source(attrs: &Attributes) -> Option<lumen_os_dnd::DragSource> {
    use lumen_os_dnd::mime::{MimeKind, MimePayload};
    let payload = attrs.drag_payload.as_ref()?;
    let text = if payload.is_empty() {
        attrs.id.clone().unwrap_or_default()
    } else {
        payload.clone()
    };
    let kind = attrs
        .drag_type
        .as_deref()
        .map_or(MimeKind::TextPlain, MimeKind::from);
    let payload = MimePayload::new().with(kind, text.into_bytes());
    Some(lumen_os_dnd::DragSource::new(payload).with_effects(lumen_os_dnd::DropEffectSet::ANY))
}

fn spawn_element(world: &mut World, el: &Element, parent: Option<Entity>) -> Entity {
    let (id, children_now) = spawn_node(world, el, parent);
    if children_now {
        for child in &el.children {
            spawn_element(world, child, Some(id));
        }
    }
    id
}

/// Spawn `el` itself under `parent`, without its children. The second value
/// says whether the caller spawns the children now; a `<for>`, an `<if>` and
/// a `<dialog>` keep theirs as a body their reconciler mounts.
///
/// Separate from [`spawn_element`] because that function recurses once per
/// level of the tree, and an unoptimized build keeps every local of this one
/// (each component it builds) in the frame. Recursing from in here would hold
/// all of it at every depth.
fn spawn_node(world: &mut World, el: &Element, parent: Option<Entity>) -> (Entity, bool) {
    // Seed any synthetic signal defaults (currently only the
    // `<tabs>` parser pass authors this - picks the first `<tab>` as
    // the default active when no script has written the signal yet).
    if let Some((name, default_value)) = &el.attrs.signal_seed
        && let Some(mut store) = world.get_resource_mut::<PropertyStore>()
        && store.get_global_str(name).is_none()
    {
        store.set_global_str(name, default_value.as_str());
    }
    // Two-way binds with an AUTHORED initial attr (`checked="true"`,
    // `value="42"`, `text="..."`) seed the signal if nothing wrote it yet,
    // so a sibling `bind-text` label shows the initial value without a
    // script. Seed-if-absent only: a script's `signal(name, default)`
    // publish or an earlier write wins, and the spawn-tick `Changed`
    // detection on the widget component is deliberately NOT pushed
    // (`push_*_to_signal` skips `is_added()` rows) - the widget's
    // component default is not an authored value.
    // The `<dropdown>` header button is excluded here: its `text` is the
    // authored `placeholder`, not an initial value for the bound signal,
    // and the dropdown pass already seeds the signal itself (above, via
    // `signal_seed`, only when there's no placeholder). Letting this
    // generic path run too would seed the value signal with the
    // placeholder string.
    if let Some(spec) = &el.attrs.bind
        && el.attrs.dropdown_button.is_none()
    {
        let authored: Option<String> = match spec.kind {
            BindKind::Checked => el
                .attrs
                .checked
                .map(|b| if b { "true" } else { "false" }.to_string()),
            BindKind::Value => el.attrs.value.map(|v| format!("{v}")),
            BindKind::Text => el.attrs.text.clone(),
        };
        if let Some(v) = authored
            && let Some(mut store) = world.get_resource_mut::<PropertyStore>()
            && store.get_global_str(&spec.name).is_none()
        {
            store.set_global_str(&spec.name, v.as_str());
        }
    }
    // Resolve the element's strings before the world is borrowed by `spawn`:
    // a `translatable="key"` element reads the loaded catalogue.
    let authored = AuthoredStrings::from(&*el.attrs);
    let strings = resolve_strings(
        world.get_resource::<lumen_core::i18n::AppI18n>(),
        &authored,
        el.attrs.format.as_deref(),
    );
    let text = strings.text.clone();
    // A menu item is wired to the menu it sits in, which is spawned before
    // it.
    let menu_signal = if el.tag == "menuitem" {
        menu_open_signal_above(world, parent)
    } else {
        None
    };
    // Every style component, from the one computation a restyle runs too.
    // The parent is spawned before its children, so its `Scroll` marker is
    // already in place.
    let in_scroll = parent.is_some_and(|p| world.get::<Scroll>(p).is_some());
    let computed = ComputedStyle::new(
        &StyleContext::of_attrs(&el.tag, &el.attrs, in_scroll),
        &el.attrs,
    );
    let knob_geometry = computed.knob_geometry.unwrap_or_default();
    let knob_fill = computed.knob_fill;
    let doc_order = next_document_order(world);
    let mut entity = world.spawn((
        DirtyLayout,
        lumen_core::components::DocumentOrder(doc_order),
    ));
    if let Some(p) = parent {
        entity.insert(ChildOf(p));
    }
    computed.insert(&mut entity);
    // The typography role an element was written with (`type-role="title-lg"`)
    // is part of what its text style is computed from, so a restyle reads
    // it back.
    if let Some(role) = el.attrs.type_role.as_deref() {
        entity.insert(TypographyRole(role.into()));
    }
    // A use site the build could not finish: the script fills it by calling
    // the function this names. Arguments arrive in parameter order, laid out
    // when the tree was linked.
    if let Some(use_site) = &el.frag_use {
        entity.insert(lumen_core::components::PendingFill {
            function: use_site.key.clone(),
            args: use_site
                .args
                .iter()
                .map(|(_, value)| value.clone())
                .collect(),
        });
    }
    // A color field is a face, not a text field: its `#rrggbb` is the
    // color it holds, which `ColorInput` keeps, and nothing to type into.
    let color_field =
        el.tag == "input" && el.attrs.input_type == Some(lumen_ir::layout_ir::InputType::Color);
    if color_field {
        let rgba = text
            .as_deref()
            .and_then(lumen_core::components::parse_color_value)
            .unwrap_or([0, 0, 0, 255]);
        entity.insert(lumen_primitives::ColorInput::new(rgba, el.attrs.alpha));
    } else if let Some(text) = &text {
        entity.insert(TextContent(text.clone()));
    }
    if matches!(el.tag.as_str(), "input" | "textarea") && !color_field {
        let default_multiline = el.tag == "textarea";
        entity.insert(TextInput {
            placeholder: strings.placeholder.clone().unwrap_or_default(),
            cursor: 0,
            selection_anchor: None,
            multiline: el.attrs.multiline.unwrap_or(default_multiline),
        });
    }
    if matches!(el.tag.as_str(), "toggle" | "switch" | "checkbox") {
        entity.insert(Toggleable {
            checked: el.attrs.checked.unwrap_or(false),
        });
    }
    if el.tag == "switch" {
        // Explicit a11y role: a switch is announced as `Role::Switch`, not
        // the `Role::CheckBox` that a bare `Toggleable` would derive.
        entity.insert(lumen_core::components::A11yRole::Switch);
    }
    if el.tag == "slider" {
        entity.insert(SliderValue::from(&*el.attrs));
    }
    if el.tag == "checkbox" && el.attrs.indeterminate {
        entity.insert(lumen_primitives::Indeterminate);
    }
    if el.tag == "radio"
        && let (Some(group), Some(value)) = (&el.attrs.radio_group, &el.attrs.radio_value)
    {
        entity.insert(lumen_primitives::RadioButton {
            group: group.clone(),
            value: value.clone(),
        });
    }
    if el.tag == "progress" {
        // No `value` and no binding = indeterminate; a later `bind-value`
        // pull flips it determinate.
        let bar = lumen_primitives::ProgressBar::from(&*el.attrs);
        // The accessibility walk reads `A11yValue`, not `ProgressBar`;
        // `apply_progress_bindings` keeps the two in step.
        entity.insert(lumen_core::components::A11yValue {
            now: f64::from(bar.value.unwrap_or(0.0)),
            min: 0.0,
            max: f64::from(bar.max),
            step: 0.0,
            text: None,
        });
        entity.insert(bar);
    }
    // Synthetic widget-part markers from the parser desugars.
    if let Some(part) = el.attrs.part {
        match part {
            lumen_ir::layout_ir::WidgetPart::CheckboxBox => {
                entity.insert(lumen_primitives::CheckboxBox);
            }
            lumen_ir::layout_ir::WidgetPart::RadioDot => {
                entity.insert(lumen_primitives::RadioDot);
            }
            lumen_ir::layout_ir::WidgetPart::ProgressFill => {
                entity.insert(lumen_primitives::ProgressFill);
            }
            // The steps box floats along the field's right end; the field
            // keeps its width clear of the text.
            lumen_ir::layout_ir::WidgetPart::NumberSteps => {
                entity.insert(lumen_primitives::ReservedEdge::Right);
            }
            lumen_ir::layout_ir::WidgetPart::StepUp => {
                entity.insert(lumen_primitives::NumberStepButton { up: true });
            }
            lumen_ir::layout_ir::WidgetPart::StepDown => {
                entity.insert(lumen_primitives::NumberStepButton { up: false });
            }
            // The swatch and the area are painted the field's color, so
            // they carry paint whether or not a skin gives them a fill.
            lumen_ir::layout_ir::WidgetPart::ColorSwatch => {
                entity.insert(lumen_primitives::ColorPart::Swatch);
                entity.insert_if_new(Visuals::default());
            }
            // The panel floats over everything after it in the document, as
            // a dropdown's does.
            lumen_ir::layout_ir::WidgetPart::ColorPanel => {
                entity.insert((
                    lumen_primitives::ColorPart::Panel,
                    lumen_core::render_world::OverlayLayer,
                ));
            }
            lumen_ir::layout_ir::WidgetPart::ColorArea => {
                entity.insert(lumen_primitives::ColorPart::Area);
                entity.insert_if_new(Visuals::default());
            }
            lumen_ir::layout_ir::WidgetPart::ColorAreaThumb => {
                entity.insert(lumen_primitives::ColorPart::AreaThumb);
            }
            lumen_ir::layout_ir::WidgetPart::ColorHue => {
                entity.insert(lumen_primitives::ColorPart::Hue);
            }
            lumen_ir::layout_ir::WidgetPart::ColorHueThumb => {
                entity.insert(lumen_primitives::ColorPart::HueThumb);
            }
            // The hex field's own edits are the color field's business.
            lumen_ir::layout_ir::WidgetPart::ColorAlpha => {
                entity.insert(lumen_primitives::ColorPart::Alpha);
            }
            // Shaded from the clear color to the opaque one, so it carries
            // paint whether or not a skin gives it a fill.
            lumen_ir::layout_ir::WidgetPart::ColorAlphaFill => {
                entity.insert(lumen_primitives::ColorPart::AlphaFill);
                entity.insert_if_new(Visuals::default());
            }
            lumen_ir::layout_ir::WidgetPart::ColorAlphaThumb => {
                entity.insert(lumen_primitives::ColorPart::AlphaThumb);
            }
            lumen_ir::layout_ir::WidgetPart::SplitGutter => {
                entity.insert(lumen_primitives::SplitGutter);
            }
            lumen_ir::layout_ir::WidgetPart::TabStrip => {
                entity.insert(lumen_primitives::TabStrip);
            }
            lumen_ir::layout_ir::WidgetPart::TabButton => {
                entity.insert(lumen_primitives::TabStripButton {
                    tab: Entity::PLACEHOLDER,
                });
            }
            lumen_ir::layout_ir::WidgetPart::ColorHex => {
                entity.insert((
                    lumen_primitives::ColorPart::Hex,
                    lumen_core::components::WidgetInternal,
                ));
            }
        }
    }
    if el.tag == "split" {
        entity.insert(lumen_primitives::Split::default());
    }
    let number_field =
        el.tag == "input" && el.attrs.input_type == Some(lumen_ir::layout_ir::InputType::Number);
    if number_field {
        entity.insert(lumen_primitives::NumberInput::from_attributes(
            el.attrs.min,
            el.attrs.max,
            el.attrs.step,
        ));
    }
    // Attach Validation only when validation-specific attrs are set.
    // `<slider min max>` already enforces bounds in SliderValue itself -
    // pulling min/max into Validation for sliders would just duplicate
    // the clamp. So sliders need a `required` or `pattern` opt-in.
    // `<progress min/max>` bounds its own value in `ProgressBar` -
    // same exemption as `<slider>`.
    let validate_min_max = !matches!(el.tag.as_str(), "slider" | "progress")
        && (el.attrs.min.is_some() || el.attrs.max.is_some());
    if el.attrs.required || el.attrs.pattern.is_some() || validate_min_max || number_field {
        let number = number_field.then(|| {
            let rules = lumen_primitives::NumberInput::from_attributes(
                el.attrs.min,
                el.attrs.max,
                el.attrs.step,
            );
            lumen_core::components::NumberRule {
                base: rules.min.unwrap_or(0.0),
                step: rules.step,
            }
        });
        entity.insert(lumen_core::components::Validation {
            required: el.attrs.required,
            pattern: el.attrs.pattern.clone(),
            min: if validate_min_max { el.attrs.min } else { None },
            max: if validate_min_max { el.attrs.max } else { None },
            number,
            is_valid: true,
        });
    }
    if el.attrs.drop_target {
        entity.insert(DropTarget);
        // In-app DnD accept filter (mirrors Qt `dragEnterEvent` +
        // `acceptProposedAction`). No `accept="..."` => accept any payload,
        // matching the file-drop path's "accept anything" default.
        let accept = match &el.attrs.drop_accept {
            Some(list) => lumen_os_dnd::DropAccept::from_list(list),
            None => lumen_os_dnd::DropAccept::any(),
        }
        .with_effects(lumen_os_dnd::DropEffectSet::ANY);
        entity.insert(accept);
    }
    // In-app DnD source: `drag-payload="..."` publishes a payload; an empty
    // value derives it from the element `id`. Mirrors HTML5
    // `dataTransfer.setData` / Qt `QMimeData`. Independent of `draggable`
    // (which stays the "physically translate on drag" opt-in).
    if let Some(source) = drag_source(&el.attrs) {
        entity.insert(source);
    }
    if el.attrs.title_bar_drag {
        entity.insert(lumen_core::components::TitleBarDraggable);
    }
    if let Some(spec) = &el.attrs.tooltip {
        // `None` here means neither the inline attr nor a skin token
        // supplied a value - the runtime defaults (500 ms / 12 px) are
        // the single Rust-side fallback.
        let defaults = lumen_primitives::TooltipSource::default();
        entity.insert(lumen_primitives::TooltipSource {
            text: strings.tooltip.clone().unwrap_or_default(),
            delay_ms: spec.delay_ms.unwrap_or(defaults.delay_ms),
            offset: spec.offset.unwrap_or(defaults.offset),
        });
    }
    // `<tabs>` and its parts. A tab's name and label are attributes, as a
    // script that builds one sets them; a strip button's tab is paired by
    // the scene once the tabs are all in place.
    if el.tag == "tabs" {
        entity.insert(lumen_primitives::Tabs {
            bind: el.attrs.active_signal.clone(),
            shown: None,
        });
    }
    if el.tag == "tab" {
        let mut attrs = lumen_core::components::LumenAttributes::default();
        if let Some(spec) = &el.attrs.tab {
            attrs.set("name", spec.name.clone());
            attrs.set("label", spec.label.clone());
        }
        entity.insert(lumen_primitives::Tab);
        entity.insert(attrs);
    }
    if let Some(spec) = &el.attrs.dropdown_button {
        entity.insert(lumen_primitives::DropdownButton {
            open_signal: spec.open_signal.clone(),
            value_signal: spec.value_signal.clone(),
            options: spec
                .options
                .iter()
                .map(
                    |(value, label, disabled)| lumen_primitives::DropdownOptionSpec {
                        value: value.clone(),
                        label: label.clone(),
                        disabled: *disabled,
                    },
                )
                .collect(),
        });
        // The header's text binding names the value signal, and the
        // closed combobox shows the selected option's label rather than
        // the value that signal holds. `apply_text_bindings` reads the
        // mapping off this component as it writes, so the header never
        // shows the raw value even for a tick.
        entity.insert(lumen_core::components::BindTextLabels(
            spec.options
                .iter()
                .map(|(value, label, _)| (value.clone(), label.clone()))
                .collect(),
        ));
    }
    if let Some((value_signal, value, open_signal)) = &el.attrs.dropdown_option {
        entity.insert(lumen_primitives::DropdownOptionButton {
            value_signal: value_signal.clone(),
            value: value.clone(),
            open_signal: open_signal.clone(),
        });
    }
    // A `<menuitem>`. Its label and shortcut are attributes, as a script
    // that builds one sets them; the scene draws the shortcut part and
    // keeps the item in step when they change.
    if el.tag == "menuitem" {
        let mut attrs = lumen_core::components::LumenAttributes::default();
        if let Some(label) = &el.attrs.text {
            attrs.set("label", label.clone());
        }
        if let Some(accel) = &el.attrs.shortcut {
            attrs.set("accel", accel.clone());
        }
        entity.insert((lumen_primitives::MenuItem, attrs));
        if let (Some(open_signal), Some(item_id)) = (menu_signal, &el.attrs.id) {
            entity.insert(lumen_primitives::MenuItemButton {
                open_signal,
                item_id: item_id.clone(),
            });
        }
    }
    // A popup row is clicked whether or not a skin gives it a background,
    // so it is a pointer target either way. `tab-index="-1"` is that: in
    // reach of the pointer and of the popup's own arrow-key navigation,
    // out of the Tab chain, as a `QComboBox` or `QMenu` row is.
    if (el.attrs.dropdown_option.is_some() || el.tag == "menuitem") && el.attrs.tab_index.is_none()
    {
        entity.insert(TabIndex(-1));
    }
    if let Some(spec) = &el.attrs.popover {
        // In the top layer while open: laid out against the window, over
        // everything else, out of reach of its ancestors' clips.
        entity.insert(lumen_primitives::Popover {
            open_signal: spec.open_signal.clone(),
            mode: match spec.mode {
                lumen_ir::layout_ir::PopoverModeSpec::Auto => lumen_primitives::PopoverMode::Auto,
                lumen_ir::layout_ir::PopoverModeSpec::Manual => {
                    lumen_primitives::PopoverMode::Manual
                }
            },
            anchor: spec.anchor.clone(),
            match_anchor_width: spec.match_anchor_width,
            invoker: None,
            // The built list of a `<dropdown>` and the panel of a `<menu>`
            // are walked with the arrow keys; a `popover` is the element it
            // was written as.
            keyboard: el.attrs.if_signal.is_none(),
        });
    }
    // A page's browser runs `popovertarget` itself.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(target) = &el.attrs.popover_target {
        entity.insert(lumen_primitives::PopoverTarget {
            target: target.target.clone(),
            action: match target.action {
                lumen_ir::layout_ir::PopoverActionSpec::Toggle => {
                    lumen_primitives::PopoverAction::Toggle
                }
                lumen_ir::layout_ir::PopoverActionSpec::Show => {
                    lumen_primitives::PopoverAction::Show
                }
                lumen_ir::layout_ir::PopoverActionSpec::Hide => {
                    lumen_primitives::PopoverAction::Hide
                }
            },
        });
    }
    if el.tag == "image"
        && let Some(src) = &el.attrs.src
    {
        set_image_source(&mut entity, Some(src));
    }
    apply_background_image(&mut entity, &el.tag, &el.attrs);
    apply_mask_image(&mut entity, &el.attrs);
    if let Some(tab) = el.attrs.tab_index {
        entity.insert(TabIndex(tab));
    }
    if el.attrs.autofocus {
        entity.insert(AutoFocus);
    }
    if el.attrs.default_button {
        entity.insert(DefaultButton);
    }
    // The spec a `bind-text` write is rendered through: `resolve_strings`
    // formatted the text this element spawned with, and
    // `apply_text_bindings` formats every value the signal writes after.
    if let Some(spec) = &el.attrs.format {
        entity.insert(lumen_core::components::TextFormat(spec.clone()));
    }
    // What the markup wrote, kept so the element can be resolved again when
    // the app changes locale: `TextContent` by then holds the message the
    // old catalogue gave, or a number written the old locale's way, and
    // neither can be turned back into what the author typed.
    //
    // A `format` element is kept for the same reason a translated one is: a
    // formatted amount is locale output too, and `1.234,50` no longer says
    // what `1234.5` said. An element with no key and no format carries
    // nothing extra.
    if authored.key.is_some() || authored.tooltip_key.is_some() || el.attrs.format.is_some() {
        entity.insert(authored);
    }
    if let Some(spec) = &el.attrs.bind {
        match spec.kind {
            BindKind::Text => {
                entity.insert(BindText::from(spec.name.clone()));
                // `apply_text_bindings` queries `(&BindText, &mut
                // TextContent)`; if the markup omits `text=""` we
                // need to seed an empty TextContent so the first
                // signal write has a target to update.
                if text.is_none() {
                    entity.insert(TextContent(String::new()));
                }
            }
            BindKind::Checked => {
                entity.insert(BindChecked(spec.name.clone()));
            }
            BindKind::Value => {
                entity.insert(BindValue(spec.name.clone()));
            }
        }
    }
    // Per-entity (`$self.<field>`) and parent-entity (`$parent.<field>`)
    // binding markers. The consumer systems are no-op stubs today
    // (W-signal-design step 1) - we install the marker so the spawn
    // surface is final ahead of the follow-up commit that wires the
    // queries.
    if let Some(field) = &el.attrs.bind_self_text {
        entity.insert(BindSelfText::from(field.as_str()));
        if text.is_none() {
            entity.insert(TextContent(String::new()));
        }
    }
    if let Some(field) = &el.attrs.bind_self_value {
        entity.insert(BindSelfValue::from(field.as_str()));
    }
    if let Some(field) = &el.attrs.bind_self_checked {
        entity.insert(BindSelfChecked::from(field.as_str()));
    }
    if let Some(field) = &el.attrs.bind_parent_text {
        entity.insert(BindParentText::from(field.as_str()));
        if text.is_none() {
            entity.insert(TextContent(String::new()));
        }
    }
    if let Some(field) = &el.attrs.bind_parent_value {
        entity.insert(BindParentValue::from(field.as_str()));
    }
    if let Some(field) = &el.attrs.bind_parent_checked {
        entity.insert(BindParentChecked::from(field.as_str()));
    }
    if let Some(id) = &el.attrs.id {
        entity.insert(LumenId(id.clone()));
    }
    // `<a href="page">` - a real anchor. Attach the navigation target so a
    // click on this element switches the active page (file-based pages).
    if el.tag == "a"
        && let Some(href) = &el.attrs.href
    {
        entity.insert(crate::routing::Anchor(href.clone()));
        // An anchor is interactive, so it is a pointer target whether or
        // not it paints anything - `tab-index="-1"` is exactly HTML's
        // "focusable by pointer, not in the Tab chain". Links stay out
        // of the Tab chain by default; an author opts one in with
        // `tab-index="0"`, which wins because it was already applied
        // above.
        if el.attrs.tab_index.is_none() {
            entity.insert(TabIndex(-1));
        }
    }
    if !el.attrs.classes.is_empty() {
        entity.insert(LumenClasses::from(el.attrs.classes.clone()));
    }
    // Kept for the restyle pass, which re-runs the cascade from the
    // element's tag, classes and id alone and would otherwise let a tag
    // rule overwrite what the markup set. A value still holding a `{...}`
    // placeholder is a template's, not this element's.
    let markup: Vec<(String, String)> = el
        .attrs
        .markup_styles
        .iter()
        .filter(|(_, value)| !value.contains('{'))
        .cloned()
        .collect();
    if !markup.is_empty() {
        entity.insert(lumen_core::components::MarkupStyle(markup.into()));
    }
    // The `style` attribute is the element's `element.style` from the
    // start, as in a browser: a script reads the declarations the markup
    // wrote and its writes land beside them, and a restyle ranks both the
    // same way, above every rule.
    let inline: Vec<(String, String)> = el
        .attrs
        .inline_style
        .iter()
        .filter(|(_, value)| !value.contains('{'))
        .cloned()
        .collect();
    if !inline.is_empty() {
        entity.insert(lumen_core::components::InlineStyle(inline));
    }
    // Retain the tag on EVERY spawned element so the runtime can
    // rebuild a `tag.class#id` cascade target and re-resolve computed
    // style in place on a theme / media flip (see
    // `run::reapply_computed_styles`). Pre-skins this was limited to
    // entities with an id / class, which left tag-only rules (the whole
    // per-OS skin surface: `button { ... }`, `root { bg }`, ...) frozen at
    // their spawn-time theme.
    if !el.tag.is_empty() {
        entity.insert(lumen_core::components::LumenTag(el.tag.as_str().into()));
    }
    // W5.4: writing direction + language tag cascade. Both components
    // are inherited at runtime by the respective resolver systems;
    // explicit overrides set here win against the ancestor chain.
    if let Some(dir) = el.attrs.dir {
        entity.insert(dir);
    }
    if let Some(lang) = &el.attrs.lang {
        entity.insert(lumen_core::components::Lang::from(lang.as_str()));
    }
    if el.attrs.draggable {
        entity.insert(lumen_primitives::Draggable);
    }
    // Runtime-reactive disabled: `bind-disabled="signal"` mirrors the
    // bind-checked plumbing - `apply_disabled_bindings` (dirty-gated)
    // adds/removes the `Disabled` marker from the signal, and the
    // `:disabled` styling flows through the `StateVisuals.disabled`
    // patch populated above (so it reverses cleanly on re-enable).
    // Two-way scroll-offset binding (W6 T6): `bind-scroll="signal"` on a
    // scroll container. `apply_scroll_bindings` (dirty-gated) drives the
    // vertical offset from the signal; `push_scroll_to_signal` mirrors
    // user scrolling back on settle. The component is inert without a
    // co-resident `Scroll` + `ScrollOffset` (the `<scroll>` tag spawns
    // both).
    if let Some(name) = &el.attrs.bind_scroll {
        entity.insert(lumen_core::components::BindScroll(name.clone()));
    }
    if let Some(name) = &el.attrs.bind_disabled {
        entity.insert(lumen_core::components::BindDisabled(name.clone()));
        if el.attrs.disabled {
            // Initial `disabled="true"` alongside the binding: install
            // the marker now; the runtime patch styles it on tick 1 and
            // the signal takes authority from its first write.
            entity.insert(lumen_core::components::Disabled);
        }
    } else if el.attrs.disabled {
        // Without a binding the marker is static for the element's whole
        // life, and its `:disabled` styles are its own (see
        // `ComputedStyle`).
        entity.insert(lumen_core::components::Disabled);
    }
    if let Some(axis) = el.attrs.scroll {
        let mut scroll = Scroll {
            axis: axis.into(),
            sensitivity: 1.0,
            inertia: 0.4,
            velocity: glam::Vec2::ZERO,
        };
        if let Some(s) = el.attrs.sensitivity {
            scroll.sensitivity = s;
        }
        if let Some(i) = el.attrs.inertia {
            scroll.inertia = i;
        }
        entity.insert((scroll, ScrollOffset::default()));
    } else {
        // CSS `overflow: scroll` promotes any element to a live scroll
        // container (web semantics): the walker already clips it, and
        // this component makes it wheel-/keyboard-scrollable. Skins use
        // it for the dropdown panel's max-visible-rows internal scroll
        // (`.dropdown-panel { max-height: ...; overflow-y: scroll; }`).
        use lumen_ir::layout_ir::OverflowSpec;
        let ox = el.attrs.overflow_x.or(el.attrs.overflow);
        let oy = el.attrs.overflow_y.or(el.attrs.overflow);
        let sx = matches!(ox, Some(OverflowSpec::Scroll));
        let sy = matches!(oy, Some(OverflowSpec::Scroll));
        if sx || sy {
            let axis = match (sx, sy) {
                (true, true) => lumen_core::input::ScrollAxis::Both,
                (true, false) => lumen_core::input::ScrollAxis::X,
                _ => lumen_core::input::ScrollAxis::Y,
            };
            let mut scroll = Scroll {
                axis,
                sensitivity: 1.0,
                inertia: 0.4,
                velocity: glam::Vec2::ZERO,
            };
            if let Some(s) = el.attrs.sensitivity {
                scroll.sensitivity = s;
            }
            if let Some(i) = el.attrs.inertia {
                scroll.inertia = i;
            }
            entity.insert((scroll, ScrollOffset::default()));
        }
    }
    let id = entity.id();
    // `<toggle>` / `<slider>` spawn a knob / thumb child so their state
    // is visible without author CSS. Both are absolute-positioned small
    // rounded tiles; `sync_toggle_visuals` / `sync_slider_thumb` in
    // lumen-primitives keep them in step with the control's state.
    // Knob / thumb fill: `knob-color` (markup attr or the CSS
    // `knob-color:` property, UA-seeded by the skins) wins; the runtime
    // `KNOB_FILL` constant is the single Rust-side fallback.
    if el.tag == "toggle" {
        world.spawn((
            knob_style(28.0, knob_geometry.inset),
            DirtyLayout,
            ChildOf(id),
            Visuals {
                fill: Some(Fill::Solid(knob_fill)),
                radius: 14.0,
                corner_radii: None,
                shadows: Vec::new(),
                border: None,
            },
            lumen_primitives::ToggleKnob,
        ));
    }
    if el.tag == "switch" {
        // Thumb seed: absolute-positioned tile parked at the off end.
        // `sync_switch_visuals` refines its size / radius / inset once the
        // track's laid-out rect is known and animates it on every flip.
        world.spawn((
            knob_style(20.0, knob_geometry.inset),
            DirtyLayout,
            ChildOf(id),
            Visuals {
                fill: Some(Fill::Solid(knob_fill)),
                radius: 10.0,
                corner_radii: None,
                shadows: Vec::new(),
                border: None,
            },
            lumen_primitives::SwitchThumb::default(),
        ));
    }
    if el.tag == "slider" {
        let thumb = knob_geometry.thumb_size;
        world.spawn((
            knob_style(thumb, 0.0),
            DirtyLayout,
            ChildOf(id),
            Visuals {
                fill: Some(Fill::Solid(knob_fill)),
                radius: thumb / 2.0,
                corner_radii: None,
                shadows: Vec::new(),
                border: None,
            },
            lumen_primitives::SliderThumb,
        ));
    }
    // A `<slot>` in a fragment body stands in for content the use site
    // passes; the instantiation path swaps the marked entity for the node it
    // was handed. An unfilled slot keeps whatever the body wrote inside it.
    if let Some(name) = crate::fragments::slot_name_of(el) {
        world
            .entity_mut(id)
            .insert(crate::fragments::SlotPlaceholder(name));
    }
    // An element with a registered custom tag becomes the widget registered
    // for it, built from the attributes it was written with. Its own
    // components are in place by now and its children are not, so the
    // widget sees the element the markup made and nothing it nests.
    if let Some(authored) = &el.attrs.widget_attributes {
        // What the element was written with is its attribute set, as on any
        // DOM element: a script's `get_attr` reads it, and so does a module
        // whose systems adopt the element by its tag.
        if !authored.is_empty() {
            let mut attrs = world
                .get::<lumen_core::components::LumenAttributes>(id)
                .cloned()
                .unwrap_or_default();
            for (name, value) in authored {
                attrs.0.entry(name.clone()).or_insert_with(|| value.clone());
            }
            world.entity_mut(id).insert(attrs);
        }
        if let Some(spawn) = lumen_widget::widget_spawner(&el.tag) {
            let attrs = lumen_widget::Attributes::from(authored.clone());
            spawn(id, &attrs, world);
        }
    }
    // `<for each="...">` blocks attach a [`ForMarker`] to the spawned entity
    // and DEFER child spawning to the reconciler - children are the
    // body template, instantiated per-item against the named
    // ArraySignals at runtime.
    if el.tag == "for"
        && let Some(name) = &el.attrs.each
    {
        world.entity_mut(id).insert(ForMarker {
            array_name: name.clone(),
            body: el.children.clone(),
            key_field: el.attrs.key.clone(),
            virtualized: el.attrs.virtualized,
            row_height: el.attrs.row_height.unwrap_or(32.0),
            cell_width: el.attrs.cell_width,
            grid: None,
            range: 0..0,
            rows: Vec::new(),
            cascaded_body: None,
            row_items: Vec::new(),
        });
    } else if el.tag == "tab" && !el.children.is_empty() {
        // A tab's content is in the document from the start, as a browser
        // has it, and is styled and laid out the first time the tab shows:
        // a tab nobody opens costs no cascade pass and no layout.
        world
            .entity_mut(id)
            .insert(lumen_core::components::DeferredContent);
        return (id, true);
    } else if (el.tag == "if" || el.tag == "dialog" || el.attrs.popover.is_some())
        && let Some(name) = &el.attrs.if_signal
    {
        world.entity_mut(id).insert(IfMarker {
            signal_name: name.clone(),
            body: el.children.clone(),
            currently_mounted: false,
            mode: el.attrs.if_mode.into(),
            eq: el.attrs.if_eq.clone(),
            applied_visible: None,
        });
        if el.tag == "dialog" {
            world.entity_mut(id).insert((
                DialogMarker,
                lumen_core::components::FocusBoundary,
                // Modal overlay: paint the dialog subtree in the
                // top-layer band, over all normal content.
                lumen_core::render_world::OverlayLayer,
            ));
        }
    } else {
        return (id, true);
    }
    (id, false)
}

/// Bring a just-spawned tree in line with the state the app starts in, before
/// its first tick.
///
/// `on_start` has run by the time the tree spawns and its signal writes are in
/// the store, but the `<if>` and `<for>` bodies they open are mounted by the
/// reconcilers, which run on a tick. Run here once, so the tree the first
/// tick indexes already holds them: `on_ready`, which runs on that tick, finds
/// an element inside an `<if>` that starts truthy, and a node it appends
/// there attaches. Writes queued on the external buses (a host's typed
/// signal builtins, an embedder writing before the run) are taken in first.
///
/// One pass: an `<if>` inside a body mounted here mounts on the first tick.
pub fn settle_tree(world: &mut bevy_ecs::world::World) {
    use bevy_ecs::system::RunSystemOnce;
    // A world missing what a pass reads (a bare test app) skips that pass;
    // the first tick runs the same systems with the same result.
    let _ = world.run_system_once(lumen_core::property_store::drain_external_properties);
    let _ = world.run_system_once(lumen_core::signals::drain_external_signals);
    let _ = world.run_system_once(reconcile_for_blocks);
    let _ = world.run_system_once(reconcile_if_blocks);
    // The tab each `<tabs>` opens on, with its content released to the
    // cascade and layout.
    let _ = world.run_system_once(crate::widgets::keep_widget_parts);
    let _ = world.run_system_once(lumen_primitives::sync_tabs);
    let _ = world.run_system_once(crate::widgets::release_shown_tabs);
}

/// Reconcile every `<if>` block against the current [`PropertyStore`]
/// truthiness. Truthy: property exists AND value is not empty AND is not
/// literal `"false"` / `"0"`.
///
/// Mode policy:
///
/// * `IfMode::Render` (default) - despawn the body on falsy, respawn
///   on truthy. Cheap memory; loses focus / scroll / per-row signals
///   across the toggle.
/// * `IfMode::Hide` - mount the body once on the first truthy
///   transition. Hiding flows through `Style.display = Display::None`
///   on the if-marker entity (spec section 17.4: space is released, siblings
///   reflow on the next tick via `Changed<Style>`) and additionally
///   stamps `Visible(false)` so the render extract, hit-test, and
///   focus paths skip the subtree while all descendant state (focus,
///   scroll, per-row signals) survives. Both writes happen only on an
///   actual transition (D5) - steady ticks touch nothing, so
///   `FrameDirty` stays clear.
///
/// In both modes the block's own box hides the same way while it is falsy,
/// so a block with styles of its own, such as a page gate wearing its page's
/// `<root>` background, paints nothing and takes no space until it holds.
pub fn reconcile_if_blocks(
    store: bevy_ecs::system::Res<PropertyStore>,
    mut markers: bevy_ecs::system::Query<(
        Entity,
        &mut IfMarker,
        Option<&bevy_ecs::hierarchy::Children>,
    )>,
    mut styles: bevy_ecs::system::Query<(
        &mut lumen_core::components::Style,
        &mut lumen_core::style_overrides::StyleOverrides,
    )>,
    fade_targets: bevy_ecs::system::Query<Option<&lumen_primitives::TransitionSpecs>>,
    (exits, leaving): (
        Option<bevy_ecs::system::Res<crate::style_sheet::EntryExitStyles>>,
        bevy_ecs::system::Query<(), With<crate::style_sheet::Leaving>>,
    ),
    mut commands: bevy_ecs::system::Commands,
) {
    let exit_styled = exits.is_some_and(|e| e.leaving);
    for (parent_id, mut marker, children) in markers.iter_mut() {
        // Children on their way out keep the block shown until they go.
        let mut exiting = children.is_some_and(|kids| kids.iter().any(|k| leaving.contains(k)));
        let value: Option<std::sync::Arc<str>> = store.get_global_str(&marker.signal_name);
        let value_str: Option<&str> = value.as_deref();
        let now_truthy = match &marker.eq {
            Some(expected) => value_str == Some(expected.as_str()),
            None => value_str.is_some_and(signal_is_truthy),
        };
        match marker.mode {
            IfMode::Render => {
                if now_truthy && !marker.currently_mounted {
                    for tmpl in &marker.body {
                        // A gated body was walked with the tree it came in
                        // with, so its placeholders hold what the app was
                        // built from. That is the state the web emitter wrote
                        // the same branch with, which is what lets a browser
                        // adopt it instead of rebuilding it.
                        spawn_body_child(
                            &mut commands,
                            tmpl,
                            parent_id,
                            Placeholders::Resolved,
                            BodyChild::Restyled,
                        );
                    }
                    // Entering transition on the block itself (children
                    // handle their own via `spawn_body_child`).
                    if fade_targets
                        .get(parent_id)
                        .is_ok_and(|specs| specs.is_some())
                    {
                        commands.entity(parent_id).queue_silenced(
                            |mut e: bevy_ecs::world::EntityWorldMut| {
                                lumen_primitives::fade_in_on_mount(&mut e)
                            },
                        );
                    }
                    marker.currently_mounted = true;
                } else if !now_truthy && marker.currently_mounted {
                    exiting |= exit_styled && children.is_some_and(|k| !k.is_empty());
                    if let Some(kids) = children {
                        for child in kids.iter() {
                            // Gone at once, or held while an exit the
                            // stylesheet gives it runs.
                            commands.queue(crate::style_sheet::BeginLeaving(child));
                        }
                    }
                    marker.currently_mounted = false;
                }
            }
            IfMode::Hide | IfMode::Mounted => {
                // `Hide` mounts on the first truthy tick, `Mounted` on the
                // first tick whatever the signal says: spawn the subtree
                // once; subsequent toggles only flip visibility state.
                let mount = now_truthy || marker.mode == IfMode::Mounted;
                if mount && !marker.currently_mounted {
                    for tmpl in &marker.body {
                        spawn_body_child(
                            &mut commands,
                            tmpl,
                            parent_id,
                            Placeholders::Resolved,
                            BodyChild::Restyled,
                        );
                    }
                    marker.currently_mounted = true;
                }
            }
        }
        // The block's own box shows only while it holds: a falsy block
        // takes no space and paints nothing, whether its body is despawned
        // (`Render`) or kept (`Hide`). A page gate carries its page's
        // `<root>` styles, so an inactive page would otherwise paint its
        // background over the active one. D5: applied only on a
        // transition. The unconditional per-tick re-insert kept
        // Changed<Visible> (and thus FrameDirty) permanently hot.
        // A `Render` block whose body is still leaving stays shown until it
        // has gone, so its exit can be seen.
        let shown = now_truthy || (marker.mode == IfMode::Render && exiting);
        if marker.applied_visible == Some(shown) {
            continue;
        }
        marker.applied_visible = Some(shown);
        // `try_`: a block inside the body of another that closed this tick
        // is despawned with that body before these commands run.
        commands
            .entity(parent_id)
            .try_insert(lumen_core::components::Visible(shown));
        // Entering transition on show (mount-direction only - hide stays
        // instant; CSS can't run removal transitions without JS either).
        // Check the `<if>` entity itself (e.g. `<dialog>`) and its mounted
        // body roots (e.g. the synthetic dropdown / menu `.dropdown-panel`
        // children, which carry the CSS transition specs). A `Render` block
        // fades in from its mount above; a `Hide` or `Mounted` one, whose
        // body is already there, fades in here each time it shows.
        if now_truthy && marker.mode != IfMode::Render {
            let mut targets: Vec<Entity> = vec![parent_id];
            if let Some(kids) = children {
                targets.extend(kids.iter());
            }
            for target in targets {
                if fade_targets.get(target).is_ok_and(|specs| specs.is_some()) {
                    commands.entity(target).queue_silenced(
                        |mut e: bevy_ecs::world::EntityWorldMut| {
                            lumen_primitives::fade_in_on_mount(&mut e)
                        },
                    );
                }
                // Shown again, it enters the tree as CSS sees it, from
                // `display: none`: its starting style applies. A page's
                // browser applies it there.
                #[cfg(not(target_arch = "wasm32"))]
                commands.queue(move |world: &mut World| {
                    if world
                        .get_resource::<crate::style_sheet::EntryExitStyles>()
                        .is_some_and(|s| s.starting_style)
                    {
                        crate::style_sheet::mark_entering(world, target);
                        if let Ok(mut e) = world.get_entity_mut(target) {
                            e.insert(lumen_core::components::StyleDirty);
                        }
                    }
                });
            }
        }
        // section 17.4: hide releases the block's layout space via
        // Display::None; show lets go of it. The Style mutation trips
        // Changed<Style> -> DirtyLayout, so siblings reflow on this same
        // tick's LayoutSync.
        if let Ok((mut style, mut overrides)) = styles.get_mut(parent_id) {
            let out = if shown {
                overrides.release::<IfMarker>()
            } else {
                let live = Live {
                    style: Some(&style),
                    ..Live::default()
                };
                let hidden = StyleValues {
                    display: Some(lumen_core::components::Display::None),
                    ..StyleValues::default()
                };
                overrides.hold::<IfMarker>(hidden, &live)
            };
            out.write_style(&mut style);
        }
    }
}

/// On Escape, close the top-most open popup layer - one press peels off
/// exactly one layer.
///
/// Priority mirrors paint order (later-painted popups sit on top):
///
/// 1. an open `<dropdown>` panel (`__dropdown_open:*` signal is `true`),
/// 2. otherwise an open `<menu>` panel (`__menu_open:*` signal is `true`),
/// 3. otherwise the last-opened `auto` popover,
/// 4. otherwise the top-most open `<dialog>`.
///
/// Dropdown / menu panels are gated by `<if eq="true" mode="hide">`
/// blocks whose [`IfMarker::signal_name`] is the synthetic open signal,
/// so the same `IfMarker` query that drives dialogs finds them too -
/// no dependency on the panel's runtime marker components (which the
/// `<if>`-body template path does not propagate). Closing writes the
/// open signal to `false` (dropdown / menu) or `""` (dialog); the next
/// `reconcile_if_blocks` tick flips `Visible(false)` on the subtree
/// (`IfMode::Hide` preserves child state across the toggle).
///
/// Bare Esc keypresses with nothing open pass through untouched.
///
/// An Escape that cancelled an in-flight press
/// (`lumen_input::cancel_press_on_escape` sets
/// [`EscapePressCancel`](lumen_core::input::EscapePressCancel) earlier
/// in the Input stage) is consumed by the cancel - the dialog stays
/// open on that keystroke.
pub fn close_dialogs_on_escape(
    mut keys: bevy_ecs::message::MessageReader<lumen_core::input::KeyPressed>,
    press_cancel: Option<bevy_ecs::system::Res<lumen_core::input::EscapePressCancel>>,
    mut store: bevy_ecs::system::ResMut<PropertyStore>,
    blocks: bevy_ecs::system::Query<(
        &IfMarker,
        Option<&lumen_core::components::Visible>,
        Option<&DialogMarker>,
    )>,
    // A page's browser closes its own popovers on Escape.
    #[cfg(not(target_arch = "wasm32"))] (popovers, open_order): (
        bevy_ecs::system::Query<(Entity, &lumen_primitives::Popover)>,
        Option<bevy_ecs::system::Res<lumen_core::render_world::OverlayOpenOrder>>,
    ),
) {
    let escape_pressed = keys.read().any(|k| {
        matches!(
            &k.key,
            lumen_core::input::Key::Named(lumen_core::input::NamedKey::Escape)
        )
    });
    if !escape_pressed {
        return;
    }
    if press_cancel.is_some_and(|f| f.0) {
        return;
    }

    // 1. Top-most layer: an open dropdown panel.
    for (marker, _visible, _dialog) in &blocks {
        if marker.signal_name.starts_with("__dropdown_open:")
            && store.get_global_bool(&marker.signal_name) == Some(true)
        {
            store.set_global_bool(&marker.signal_name, false);
            return;
        }
    }
    // 2. Next: an open menu panel.
    for (marker, _visible, _dialog) in &blocks {
        if marker.signal_name.starts_with("__menu_open:")
            && store.get_global_bool(&marker.signal_name) == Some(true)
        {
            store.set_global_bool(&marker.signal_name, false);
            return;
        }
    }
    // 3. Next: the last-opened `auto` popover.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let stamp = |e: Entity| {
            open_order
                .as_ref()
                .and_then(|o| o.stamps.get(&e).copied())
                .unwrap_or(0)
        };
        let top_popover = popovers
            .iter()
            .filter(|(_, p)| {
                p.mode == lumen_primitives::PopoverMode::Auto
                    && store
                        .get_global_str(&p.open_signal)
                        .as_deref()
                        .is_some_and(lumen_core::signals::signal_is_truthy)
            })
            .max_by_key(|(e, _)| stamp(*e));
        if let Some((_, popover)) = top_popover {
            store.set_global_bool(&popover.open_signal, false);
            return;
        }
    }
    // 4. Finally: the top-most open `<dialog>`.
    for (marker, visible, dialog) in &blocks {
        if dialog.is_none() {
            continue;
        }
        let open = visible.map(|v| v.0).unwrap_or(true);
        if !open {
            continue;
        }
        let curr = store.get_global_str(&marker.signal_name);
        if curr.as_deref() != Some("") {
            store.set_global_str(&marker.signal_name, "");
            return;
        }
    }
}

/// Collect every descendant of `root` (excluding `root` itself),
/// depth-first via `Children`.
fn collect_descendants(
    root: Entity,
    children: &bevy_ecs::system::Query<&bevy_ecs::hierarchy::Children>,
    out: &mut Vec<Entity>,
) {
    if let Ok(kids) = children.get(root) {
        for kid in kids.iter() {
            out.push(kid);
            collect_descendants(kid, children, out);
        }
    }
}

/// Qt QDialog lifecycle (W5): initial focus on open, focus restore on
/// close, and the exactly-once accepted/rejected close event.
///
/// Open edge (`Visible` flips true):
/// - remember the current focus holder,
/// - focus the first `autofocus` descendant; else the first focusable
///   (`TabIndex >= 0`, enabled) descendant in markup order; else the
///   dialog panel itself. The body mounts via deferred commands one
///   tick after the edge, so the pass retries (`needs_focus`) until a
///   target exists.
///
/// Close edge:
/// - emit exactly one [`lumen_core::input::DialogClosed`] -
///   `accepted` when the default button drove the close
///   ([`DialogSession::pending_accept`]), `rejected` otherwise
///   (Escape, cancel buttons, script writes),
/// - restore focus to the pre-open holder when focus still sits
///   inside the dialog subtree (a close caused by focusing another
///   widget doesn't yank focus back) - mirrors
///   `lumen_primitives::popup_nav_lifecycle`.
///
/// The Tab focus trap itself is `lumen_input::cycle_focus_on_tab` +
/// the `FocusBoundary` the spawner puts on every `<dialog>`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn manage_dialog_lifecycle(
    mut commands: bevy_ecs::system::Commands,
    mut tracker: bevy_ecs::system::ResMut<lumen_core::input::FocusTracker>,
    mut dialogs: bevy_ecs::system::Query<
        (
            Entity,
            Option<&lumen_core::components::Visible>,
            Option<&mut DialogSession>,
            Option<&lumen_core::components::LumenId>,
            &IfMarker,
        ),
        With<DialogMarker>,
    >,
    children: bevy_ecs::system::Query<&bevy_ecs::hierarchy::Children>,
    parents: bevy_ecs::system::Query<&bevy_ecs::hierarchy::ChildOf>,
    focusables: bevy_ecs::system::Query<
        (
            &lumen_core::components::TabIndex,
            Option<&lumen_core::components::DocumentOrder>,
        ),
        Without<lumen_core::components::Disabled>,
    >,
    autofocused: bevy_ecs::system::Query<
        Option<&lumen_core::components::DocumentOrder>,
        (With<AutoFocus>, Without<lumen_core::components::Disabled>),
    >,
    focus_visibles: bevy_ecs::system::Query<(), With<lumen_core::input::FocusVisible>>,
    live: bevy_ecs::system::Query<Entity, Without<bevy_ecs::resource::IsResource>>,
    mut closed_out: bevy_ecs::message::MessageWriter<lumen_core::input::DialogClosed>,
) {
    for (dialog_e, visible, session, lumen_id, marker) in dialogs.iter_mut() {
        let open = visible.map(|v| v.0).unwrap_or(false);
        let Some(mut session) = session else {
            // First sighting: seed the tracker WITHOUT treating the
            // initial state as an edge (a dialog that spawns closed
            // must not fire `rejected`; one that spawns open skips the
            // focus grab - it was never interactively opened).
            commands.entity(dialog_e).insert(DialogSession {
                open,
                ..Default::default()
            });
            continue;
        };
        if open && !session.open {
            // Open edge.
            session.open = true;
            session.needs_focus = true;
            session.pending_accept = false;
            session.prev_focus = tracker.0;
            session.prev_focus_visible = tracker
                .0
                .map(|e| focus_visibles.contains(e))
                .unwrap_or(false);
        } else if !open && session.open {
            // Close edge: exactly one accepted-or-rejected per cycle.
            session.open = false;
            session.needs_focus = false;
            let id = lumen_id
                .map(|i| i.0.clone())
                .unwrap_or_else(|| marker.signal_name.clone());
            closed_out.write(lumen_core::input::DialogClosed {
                entity: dialog_e,
                id,
                accepted: session.pending_accept,
            });
            session.pending_accept = false;
            // Focus restore - only when focus still sits inside the
            // dialog subtree (or on the dialog itself / nowhere).
            let focus_inside = match tracker.0 {
                None => true,
                Some(cur) => {
                    let mut e = cur;
                    loop {
                        if e == dialog_e {
                            break true;
                        }
                        match parents.get(e) {
                            Ok(co) => e = co.parent(),
                            Err(_) => break false,
                        }
                    }
                }
            };
            if focus_inside {
                if let Some(cur) = tracker.0 {
                    commands
                        .entity(cur)
                        .remove::<(lumen_core::input::Focused, lumen_core::input::FocusVisible)>();
                }
                match session.prev_focus.filter(|e| live.get(*e).is_ok()) {
                    Some(prev) => {
                        commands.entity(prev).insert(lumen_core::input::Focused);
                        if session.prev_focus_visible {
                            commands
                                .entity(prev)
                                .insert(lumen_core::input::FocusVisible);
                        }
                        tracker.0 = Some(prev);
                    }
                    None => {
                        tracker.0 = None;
                    }
                }
            }
        }
        if session.open && session.needs_focus {
            // Initial-focus pass: retried until the deferred body
            // mount produced a target.
            let mut descendants = Vec::new();
            collect_descendants(dialog_e, &children, &mut descendants);
            if descendants.is_empty() {
                continue; // body not mounted yet - retry next tick
            }
            let pick = |pred: &mut dyn FnMut(Entity) -> Option<u32>| -> Option<Entity> {
                let mut best: Option<(u32, Entity)> = None;
                for &d in &descendants {
                    if let Some(order) = pred(d) {
                        let candidate = (order, d);
                        if best.map(|b| candidate < b).unwrap_or(true) {
                            best = Some(candidate);
                        }
                    }
                }
                best.map(|(_, e)| e)
            };
            let target = pick(&mut |e| {
                autofocused
                    .get(e)
                    .ok()
                    .map(|doc| doc.map(|d| d.0).unwrap_or(u32::MAX))
            })
            .or_else(|| {
                pick(&mut |e| {
                    focusables
                        .get(e)
                        .ok()
                        .filter(|(ti, _)| ti.0 >= 0)
                        .map(|(_, doc)| doc.map(|d| d.0).unwrap_or(u32::MAX))
                })
            })
            .unwrap_or(dialog_e);
            if let Some(cur) = tracker.0
                && cur != target
            {
                commands
                    .entity(cur)
                    .remove::<(lumen_core::input::Focused, lumen_core::input::FocusVisible)>();
            }
            commands.entity(target).insert(lumen_core::input::Focused);
            tracker.0 = Some(target);
            session.needs_focus = false;
        }
    }
}

/// Move focus to the `autofocus` element inside a popover when it opens,
/// as a browser does for a popover that holds one. A popover with none
/// leaves focus where it is. Desktop only: a page's browser does this itself.
#[cfg(not(target_arch = "wasm32"))]
pub fn focus_autofocus_in_popovers(
    mut commands: bevy_ecs::system::Commands,
    mut toggles: bevy_ecs::message::MessageReader<lumen_primitives::PopoverToggled>,
    mut tracker: bevy_ecs::system::ResMut<lumen_core::input::FocusTracker>,
    children: bevy_ecs::system::Query<&bevy_ecs::hierarchy::Children>,
    autofocused: bevy_ecs::system::Query<
        Option<&lumen_core::components::DocumentOrder>,
        (With<AutoFocus>, Without<lumen_core::components::Disabled>),
    >,
) {
    for toggled in toggles.read() {
        if !toggled.open {
            continue;
        }
        let mut descendants = Vec::new();
        collect_descendants(toggled.entity, &children, &mut descendants);
        let Some(target) = descendants
            .into_iter()
            .filter_map(|d| {
                autofocused
                    .get(d)
                    .ok()
                    .map(|doc| (doc.map_or(u32::MAX, |o| o.0), d))
            })
            .min()
            .map(|(_, d)| d)
        else {
            continue;
        };
        if let Some(cur) = tracker.0
            && cur != target
        {
            commands
                .entity(cur)
                .remove::<(lumen_core::input::Focused, lumen_core::input::FocusVisible)>();
        }
        commands.entity(target).insert(lumen_core::input::Focused);
        tracker.0 = Some(target);
    }
}

/// Enter anywhere in an open `<dialog>` activates its DEFAULT button
/// (Qt QDialog default-button contract) - unless focus sits on a
/// button (its own Enter->click path wins) or on a multiline text
/// input (Enter inserts a newline). Single-line inputs DO trigger the
/// default (Qt/web: Enter in a line edit fires the default button)
/// alongside their own commit event.
///
/// The default button is the first enabled [`DefaultButton`]
/// descendant; with none marked, the first enabled `<button>` in
/// markup order (Qt autoDefault). The synthesized [`ClickEvent`] flows
/// through the normal click dispatchers, so scripts observe a regular
/// `on_click`. Activation through THIS path always marks the close
/// `accepted` ([`DialogSession::pending_accept`]); direct pointer
/// clicks mark it only for an explicitly `default="true"` button
/// ([`mark_dialog_accept_on_default_click`]).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn activate_dialog_default_on_enter(
    mut keys: bevy_ecs::message::MessageReader<lumen_core::input::KeyPressed>,
    tracker: bevy_ecs::system::Res<lumen_core::input::FocusTracker>,
    mut dialogs: bevy_ecs::system::Query<
        (
            Entity,
            Option<&lumen_core::components::Visible>,
            Option<&mut DialogSession>,
        ),
        With<DialogMarker>,
    >,
    children: bevy_ecs::system::Query<&bevy_ecs::hierarchy::Children>,
    tags: bevy_ecs::system::Query<&lumen_core::components::LumenTag>,
    inputs: bevy_ecs::system::Query<&lumen_core::components::TextInput>,
    defaults: bevy_ecs::system::Query<(), With<DefaultButton>>,
    disabled: bevy_ecs::system::Query<(), With<lumen_core::components::Disabled>>,
    orders: bevy_ecs::system::Query<&lumen_core::components::DocumentOrder>,
    mut clicks: bevy_ecs::message::MessageWriter<lumen_core::input::ClickEvent>,
) {
    let enter = keys.read().any(|k| {
        !k.repeat
            && matches!(
                &k.key,
                lumen_core::input::Key::Named(lumen_core::input::NamedKey::Enter)
            )
    });
    if !enter {
        return;
    }
    // Focus exclusions: a focused button consumes Enter itself; a
    // multiline input inserts a newline.
    if let Some(focused) = tracker.0 {
        if tags.get(focused).is_ok_and(|t| t.0.as_ref() == "button") {
            return;
        }
        if inputs.get(focused).is_ok_and(|i| i.multiline) {
            return;
        }
    }
    // Top-most open dialog.
    let Some((dialog_e, session)) = dialogs
        .iter_mut()
        .filter(|(_, vis, _)| vis.map(|v| v.0).unwrap_or(false))
        .map(|(e, _, s)| (e, s))
        .next()
    else {
        return;
    };
    let mut descendants = Vec::new();
    collect_descendants(dialog_e, &children, &mut descendants);
    let best_by_order = |pred: &dyn Fn(Entity) -> bool| -> Option<Entity> {
        descendants
            .iter()
            .copied()
            .filter(|&e| pred(e) && !disabled.contains(e))
            .min_by_key(|&e| (orders.get(e).map(|d| d.0).unwrap_or(u32::MAX), e))
    };
    let target = best_by_order(&|e| defaults.contains(e))
        .or_else(|| best_by_order(&|e| tags.get(e).is_ok_and(|t| t.0.as_ref() == "button")));
    let Some(target) = target else {
        return;
    };
    if let Some(mut session) = session {
        session.pending_accept = true;
    }
    clicks.write(lumen_core::input::ClickEvent {
        entity: target,
        position: glam::Vec2::ZERO,
        button: lumen_core::input::PointerButton::Primary,
        local: None,
    });
}

/// A direct click on an explicitly-marked [`DefaultButton`] inside an
/// open dialog resolves that dialog's eventual close as `accepted`.
/// Text-child hit-shadowing is handled with the same ancestor walk the
/// control dispatchers use.
pub fn mark_dialog_accept_on_default_click(
    mut clicks: bevy_ecs::message::MessageReader<lumen_core::input::ClickEvent>,
    defaults: bevy_ecs::system::Query<(), With<DefaultButton>>,
    parents: bevy_ecs::system::Query<&bevy_ecs::hierarchy::ChildOf>,
    mut sessions: bevy_ecs::system::Query<&mut DialogSession, With<DialogMarker>>,
) {
    for ev in clicks.read() {
        // Resolve the clicked entity to a DefaultButton (self or
        // ancestor), then keep walking to the containing dialog.
        let mut cur = Some(ev.entity);
        let mut hit_default = false;
        while let Some(e) = cur {
            if !hit_default && defaults.contains(e) {
                hit_default = true;
            }
            if hit_default && let Ok(mut session) = sessions.get_mut(e) {
                session.pending_accept = true;
                break;
            }
            cur = parents.get(e).ok().map(|c| c.parent());
        }
    }
}

/// Reconcile every `<for>` block against the current
/// [`ArraySignals`][lumen_core::signals::ArraySignals] state.
///
/// Rows are matched by key, as keyed lists are in a browser framework: the
/// `key` field of each record, or its index when the block names none. A
/// row whose key is still in the array keeps its entities wherever the key
/// moved to, so it keeps focus, hover, a press or a drag in flight, and
/// scroll and animation state. Only the rows whose keys came or went mount
/// or despawn, and the kept rows are put back in array order.
///
/// A kept row whose record or index changed has its placeholders resolved
/// again and written onto its existing entities. A row the template no
/// longer lines up with (a script reshaped it, or the change reaches a
/// nested `<for>` / `<if>` body or a component use site) cannot follow in
/// place, and that row alone mounts again.
///
/// A virtualized block reconciles the rows in its visible window the same
/// way: a scroll keeps every row still in the window and mounts only the
/// ones entering it.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_for_blocks(
    array_signals: bevy_ecs::system::Res<lumen_core::signals::ArraySignals>,
    // `InterpolationSlot::Global(name)` substitutions read the canonical
    // typed PropertyStore so `{$theme}` inside a `<for>` body resolves.
    store: bevy_ecs::system::Res<PropertyStore>,
    mut markers: bevy_ecs::system::Query<(
        Entity,
        &mut ForMarker,
        Option<&bevy_ecs::hierarchy::Children>,
    )>,
    mut commands: bevy_ecs::system::Commands,
    lookup: RowLookup,
    // Walk the [`ChildOf`] chain to locate the nearest [`Scroll`] ancestor's [`ScrollOffset`] and [`Transform`].
    // Virtualised for-blocks consult them to spawn only rows in the visible band; plain for-blocks
    // ignore these queries entirely.
    parents: bevy_ecs::system::Query<&bevy_ecs::hierarchy::ChildOf>,
    scroll_state: bevy_ecs::system::Query<
        (
            &lumen_core::input::ScrollOffset,
            &lumen_core::components::Transform,
        ),
        With<lumen_core::input::Scroll>,
    >,
    styles: bevy_ecs::system::Query<&lumen_core::components::Style>,
    // A virtualized grid reads its block's last layout for how many cells a
    // grid row holds; a list never does, and neither does a page, which
    // leaves the windowing to the browser.
    #[cfg(not(target_arch = "wasm32"))] boxes: bevy_ecs::system::Query<
        &lumen_core::components::Transform,
    >,
    stylesheet: Option<bevy_ecs::system::Res<LumenStylesheet>>,
    (policy, leaving): (
        Option<bevy_ecs::system::Res<ScenePolicy>>,
        bevy_ecs::system::Query<(), With<crate::style_sheet::Leaving>>,
    ),
    // Optional: a bare world (a test, `settle_tree` before the app exists)
    // has no message bus to report the mounted range on. A page reports
    // none: the browser mounts and scrolls the whole list.
    #[cfg(not(target_arch = "wasm32"))] mut ranges: Option<
        bevy_ecs::message::MessageWriter<lumen_core::signals::MountedRangeChanged>,
    >,
) {
    let policy = policy.map(|p| *p).unwrap_or_default();
    // Nothing wrote an array since the last pass, so every mounted row
    // still shows the record it was built from.
    let arrays_changed = array_signals.is_changed();
    let css_changed = stylesheet.as_ref().map(|s| s.is_changed()).unwrap_or(false);
    // Under `RowStyle::HostStyled` the rows reach a cascade of their own, so
    // every substitution below hands the template on unresolved.
    let row_css = match policy.row_style {
        RowStyle::Cascade => stylesheet.as_ref().map(|s| &s.0),
        RowStyle::HostStyled => None,
    };
    for (parent_id, mut marker, children) in markers.iter_mut() {
        // The row has no entity yet, so the block stands in as the
        // discriminator that keeps a typo'd field on a 1000-row list to one
        // warning.
        let report_missing = |field: &str| warn_missing_row_field_once(parent_id, field);
        // Borrow the array in place - the old `.to_vec()` deep-cloned
        // every `ArrayItem` HashMap (5 000 rows x per-field Strings) on
        // EVERY tick, dominating the idle reconcile cost on big grids.
        let items: &[ArrayItem] = array_signals
            .get(&marker.array_name)
            .unwrap_or(&[] as &[ArrayItem]);
        let windowed = marker.virtualized && policy.virtualization == Virtualization::Enabled;
        let row_h = marker.row_height.max(1.0);
        // A grid lays its cells out from the block's width as the last
        // layout left it; a width that changes re-slots every mounted cell.
        // A grid not laid out yet has no geometry, and mounts nothing until
        // it has: a column count guessed before the first layout would show
        // its cells in the wrong places for a frame.
        #[cfg(not(target_arch = "wasm32"))]
        let grid = match (windowed, marker.cell_width) {
            (true, Some(cell_w)) => GridGeometry::of_block(
                cell_w,
                styles.get(parent_id).ok(),
                boxes.get(parent_id).ok(),
            ),
            _ => None,
        };
        #[cfg(target_arch = "wasm32")]
        let grid: Option<GridGeometry> = None;
        let grid_changed = marker.grid != grid;

        // Virtualised: derive the visible row range from the nearest
        // `<scroll>` ancestor's [`ScrollOffset`] and [`Transform`], mount
        // only rows in that window plus an overscan buffer above and below,
        // and absolute-position each row at `top = row_index * row_height`
        // so layout stays predictable regardless of which subset is
        // mounted. Author opts in via `<for virtualized="true" row-height="N">`.
        // A grid (`cell-width="N"`) windows whole grid rows of cells the
        // same way.
        let window = if windowed {
            // No scroll ancestor = window anchored at the top with a tall
            // default viewport, so apps still see some rows.
            let mut anc = parents.get(parent_id).ok().map(|c| c.parent());
            let mut offset_y = 0.0_f32;
            let mut viewport_h = 600.0_f32;
            while let Some(e) = anc {
                if let Ok((off, t)) = scroll_state.get(e) {
                    offset_y = off.0.y.max(0.0);
                    viewport_h = t.size.y.max(0.0);
                    break;
                }
                anc = parents.get(e).ok().map(|c| c.parent());
            }
            // The window plus `BUFFER_ROWS` of overscan on both edges.
            let (first, last, content_h) = match (grid, marker.cell_width) {
                (Some(grid), _) => grid.window(row_h, offset_y, viewport_h, items.len()),
                (None, Some(_)) => (0, 0, 0.0),
                (None, None) => {
                    let first =
                        ((offset_y / row_h).floor() as i64 - BUFFER_ROWS as i64).max(0) as usize;
                    let last = (((offset_y + viewport_h) / row_h).ceil() as usize + BUFFER_ROWS)
                        .min(items.len());
                    (first, last, items.len() as f32 * row_h)
                }
            };

            // Pin the for-block's height to its content height (a list's
            // total_rows * row_h, a grid's grid rows and the gaps between
            // them) so taffy gives the scroll content the right extent.
            // Without this
            // the for-block sizes to 0 (no flex children - every row is
            // position: absolute) and rows escape upward into the
            // scroll's siblings (e.g. the toolbar/header) because the
            // containing block has no height to clip against. The size is
            // held over the block's own styles, so author CSS on it
            // (padding, etc.) stays intact and a restyle keeps the size.
            //
            // Taffy's default `flex_shrink: 1.0` clamps the for-block
            // down to the parent scroll viewport even when we set an
            // explicit `height: content_h`. Pin `min_height` to the
            // same value so Taffy can't shrink it - that's what gives
            // the scroll a content extent larger than the viewport
            // (without it the user can't scroll down past viewport).
            let extent = lumen_core::components::Length::Px(content_h);
            // Only write when the size differs. An unconditional write
            // every steady tick re-triggered Changed<Style> -> DirtyLayout
            // -> relayout -> FrameDirty - a permanent per-tick
            // relayout/repaint loop on virtualized for-blocks.
            if styles
                .get(parent_id)
                .map(|s| s.height != extent || s.min_height != extent)
                .unwrap_or(true)
            {
                let held = StyleValues {
                    width: Some(lumen_core::components::Length::Percent(100.0)),
                    height: Some(extent),
                    min_height: Some(extent),
                    ..StyleValues::default()
                };
                commands.entity(parent_id).queue(
                    move |mut ent: bevy_ecs::world::EntityWorldMut<'_>| {
                        lumen_core::style_overrides::hold_on::<ForMarker>(&mut ent, held);
                    },
                );
            }
            // Stylesheet changed (hot reload / first insert): drop the
            // cascaded-template cache so rows restyle on next spawn.
            if css_changed {
                marker.cascaded_body = None;
            }
            first.min(last)..last
        } else {
            0..items.len()
        };
        // What the block mounts is what an app showing thumbnails for it
        // needs to know: report the range each time it moves. A list the
        // presentation layer windows mounts all of it.
        if marker.virtualized && marker.range != window {
            marker.range = window.clone();
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(ranges) = ranges.as_mut() {
                ranges.write(lumen_core::signals::MountedRangeChanged {
                    block: parent_id,
                    first: window.start,
                    last: window.end,
                });
            }
        }

        // The `(index, key)` pairs the block should show, in row order.
        // Keys are built for window rows only, never for the whole array.
        let key_field = marker.key_field.as_deref();
        let desired: Vec<(usize, String)> = items[window.clone()]
            .iter()
            .zip(window)
            .map(|(item, i)| {
                let key = key_field.and_then(|f| item.get(f).cloned());
                (i, key.unwrap_or_else(|| i.to_string()))
            })
            .collect();

        // Steady state: the same rows over the same records.
        if children.is_some() && marker.rows == desired && !arrays_changed && !grid_changed {
            continue;
        }
        let marker = &mut *marker;

        let body_len = marker.body.len();
        // A row on its way out is no row any more, whatever the tree says.
        let kids: Vec<Entity> = children
            .map(|c| c.iter().filter(|&k| !leaving.contains(k)).collect())
            .unwrap_or_default();
        let row_template = RowTemplate {
            body: &marker.body,
            store: &store,
            css: row_css,
        };
        let diff = diff_rows(
            &marker.rows,
            &marker.row_items,
            &kids,
            body_len,
            &desired,
            items,
            &row_template,
            &report_missing,
            &lookup,
        );
        // A grid whose geometry changed slots every kept cell again, not
        // only the ones whose index moved.
        let every_kept: Vec<(usize, usize)>;
        let moved: &[(usize, usize)] = if grid_changed && windowed {
            every_kept = diff
                .slots
                .iter()
                .enumerate()
                .filter_map(|(slot, kept)| kept.map(|row| (slot, row)))
                .collect();
            &every_kept
        } else {
            &diff.moved
        };
        for &(slot, row) in moved {
            let index = desired[slot].0;
            for &root in &kids[row * body_len..(row + 1) * body_len] {
                commands
                    .entity(root)
                    .queue(move |mut ent: bevy_ecs::world::EntityWorldMut<'_>| {
                        if windowed {
                            let slot = virtual_row_slot(index, row_h, grid);
                            lumen_core::style_overrides::hold_on::<VirtualRow>(&mut ent, slot);
                        } else {
                            // A row's place among its siblings is something a
                            // selector can read (`:nth-child`, `+`), so a moved
                            // row restyles. A virtualized row's siblings are
                            // the window, which every scroll shifts, so its
                            // place says nothing about the list.
                            ent.insert(lumen_core::components::StyleDirty);
                        }
                    });
            }
        }
        for &child in &diff.dropped {
            commands.queue(crate::style_sheet::BeginLeaving(child));
        }

        // Cascade-once-per-template (spec section 15.3): a virtualized
        // block applies the CSS cascade to the body template a single time
        // and substitutes per-row placeholders into the pre-cascaded clone.
        // Falls back to per-row cascade when `id` / `class` attrs carry
        // `{...}` placeholders (selector matching would then depend on the
        // substituted values).
        let per_row_cascade = !windowed || body_has_dynamic_selector_attrs(&marker.body);
        let cached = match (per_row_cascade, row_css) {
            (true, _) | (false, None) => None,
            (false, Some(sheet)) => Some(
                marker
                    .cascaded_body
                    .get_or_insert_with(|| {
                        let cascaded = marker.body.iter().map(|el| {
                            let mut c = el.clone();
                            cascade_element_tree(&mut c, sheet);
                            c
                        });
                        std::sync::Arc::new(cascaded.collect())
                    })
                    .clone(),
            ),
        };
        let template: &[Element] = cached.as_deref().unwrap_or(&marker.body);
        for (slot, kept) in diff.slots.iter().enumerate() {
            if kept.is_some() {
                continue;
            }
            let i = desired[slot].0;
            let scope = Scope::new(&*store)
                .with_row(&items[i], i)
                .reporting_to(&report_missing);
            for tmpl in template {
                let inst = substitute_in_element_with_css(
                    tmpl,
                    &scope,
                    if per_row_cascade { row_css } else { None },
                );
                let kind = if windowed {
                    BodyChild::VirtualRow(Box::new(virtual_row_slot(i, row_h, grid)))
                } else {
                    BodyChild::Restyled
                };
                spawn_body_child(
                    &mut commands,
                    &inst,
                    parent_id,
                    Placeholders::Resolved,
                    kind,
                );
            }
        }
        if !diff.patches.is_empty() {
            let patches = diff.patches;
            commands.queue(move |world: &mut World| apply_row_patches(world, patches));
        }
        // Once this tick's commands land, the kept rows hold the places
        // they had, in their old order, and the new rows follow them in
        // row order. Everything that walks the tree reads the child order:
        // `node.children()`, the document order selectors resolve against,
        // `renumber_document_order` and the Tab order it feeds. So put the
        // rows back in row order.
        if let Some(row_order) = diff.row_order {
            commands.queue(move |world: &mut World| {
                sort_rows(world, parent_id, body_len, &row_order);
            });
        }
        marker.row_items = desired.iter().map(|(i, _)| items[*i].clone()).collect();
        marker.rows = desired;
        marker.grid = grid;
    }
}

/// Rows mounted beyond both edges of a virtualized list's window, so a small
/// shift lands on already-mounted rows and the per-frame mount cost
/// amortises across several frames of scrolling. A grid mounts
/// `max(2, ceil(BUFFER_ROWS / columns))` grid rows instead, which keeps a
/// wide grid from mounting eight full rows of cells it does not show.
///
/// Considered and rejected (wave-3 scroll-p95 work): quantizing the window
/// to N-row pages to batch mounts. Measured on the 10k-row bench it left p95
/// unchanged (per-row mount spikes were never the p95 tail - external
/// drive-loop jitter is) and regressed p99 ~18.2 -> ~20.5 ms because the
/// batched 12-row mount tick costs more than any per-row tick. Per-row
/// shifting keeps the worst single tick small.
const BUFFER_ROWS: usize = 8;

impl GridGeometry {
    /// The geometry of a grid of `cell_w`-wide cells in a block with the
    /// given style and last layout, or `None` while the block has no width
    /// to lay cells out in (before its first layout). The cells sit against
    /// the block's padding box, which is what an absolutely positioned child
    /// is placed in, so its border is not room for cells.
    fn of_block(
        cell_w: f32,
        style: Option<&lumen_core::components::Style>,
        laid_out: Option<&lumen_core::components::Transform>,
    ) -> Option<Self> {
        let border = style.map_or(0.0, |s| s.border.left + s.border.right);
        let width = laid_out?.size.x - border;
        (width > 0.0).then(|| Self::new(cell_w, width, style.map(|s| s.gap).unwrap_or_default()))
    }

    /// The items a grid of `len` items mounts at scroll offset `offset_y`
    /// in a viewport `viewport_h` tall, as `(first, last, content height)`:
    /// the grid rows the viewport shows plus the buffer, whole rows of
    /// cells each.
    fn window(self, row_h: f32, offset_y: f32, viewport_h: f32, len: usize) -> (usize, usize, f32) {
        let pitch = row_h + self.row_gap;
        let rows = len.div_ceil(self.columns);
        let buffer = BUFFER_ROWS.div_ceil(self.columns).max(2);
        let first_row = ((offset_y / pitch).floor() as i64 - buffer as i64).max(0) as usize;
        let last_row = (((offset_y + viewport_h) / pitch).ceil() as usize + buffer).min(rows);
        let content_h = rows as f32 * row_h + rows.saturating_sub(1) as f32 * self.row_gap;
        (
            (first_row * self.columns).min(len),
            (last_row * self.columns).min(len),
            content_h,
        )
    }
}

/// Ask for one more tick when a layout changed a virtualized grid's width
/// enough to change how its cells are laid out.
///
/// The reconciler reads the width the last layout left, so the tick that
/// lays a resized window out is the one that learns the grid's new column
/// count, and nothing else may be due to tick after it. Without this the
/// cells keep their old columns until an unrelated event wakes the app.
pub fn request_tick_on_grid_reflow(
    blocks: Query<
        (
            &ForMarker,
            &lumen_core::components::Style,
            &lumen_core::components::Transform,
        ),
        Changed<lumen_core::components::Transform>,
    >,
    policy: Option<Res<ScenePolicy>>,
    anim: Option<Res<lumen_core::render_world::AnimationsActive>>,
) {
    let Some(anim) = anim else {
        return;
    };
    // A presentation layer that windows the list itself lays it out too.
    if policy.is_some_and(|p| p.virtualization == Virtualization::HostManaged) {
        return;
    }
    let reflowed = blocks.iter().any(|(marker, style, laid_out)| {
        marker.virtualized
            && marker.cell_width.is_some_and(|cell_w| {
                GridGeometry::of_block(cell_w, Some(style), Some(laid_out)) != marker.grid
            })
    });
    if reflowed {
        anim.request();
    }
}

/// The slot a virtualized row with index `index` sits in inside its block:
/// pinned at `top = index * row_h` and left = 0, with `width=100%` +
/// `height=row_h` setting its size. Setting `right` / `bottom` too would
/// over-constrain taffy (it expects either inset OR size, not both on the
/// same axis) and the row collapses to content width.
///
/// A grid's cell sits at column `index % columns` of grid row
/// `index / columns`, `cell_width` wide, with the block's gaps between
/// cells.
fn virtual_row_slot(index: usize, row_h: f32, grid: Option<GridGeometry>) -> StyleValues {
    use lumen_core::components::Length;
    let (left, top, width) = match grid {
        None => (0.0, index as f32 * row_h, Length::Percent(100.0)),
        Some(g) => {
            let (row, column) = (index / g.columns, index % g.columns);
            (
                column as f32 * (g.cell_width + g.column_gap),
                row as f32 * (row_h + g.row_gap),
                Length::Px(g.cell_width),
            )
        }
    };
    StyleValues {
        position: Some(lumen_core::components::Position::Absolute),
        inset: Some(lumen_core::components::Edges {
            top,
            right: f32::NAN,
            bottom: f32::NAN,
            left,
            ..lumen_core::components::Edges::default()
        }),
        height: Some(Length::Px(row_h)),
        width: Some(width),
        ..StyleValues::default()
    }
}

/// Whether a template subtree reads the row index anywhere: a `{$index}`
/// in one of the strings a substitution resolves.
fn reads_row_index(el: &Element) -> bool {
    use lumen_ir::layout_ir::InterpolationSlot;
    let names_index = |text: &String| {
        text.split('{').skip(1).any(|token| {
            token.split_once('}').is_some_and(|(inner, _)| {
                InterpolationSlot::from(inner) == InterpolationSlot::RowIndex
            })
        })
    };
    let a = &el.attrs;
    [
        &a.text,
        &a.id,
        &a.src,
        &a.type_role,
        &a.placeholder,
        &a.drag_payload,
        &a.drag_type,
    ]
    .into_iter()
    .flatten()
    .chain(&a.classes)
    .chain(
        el.frag_use
            .iter()
            .flat_map(|u| u.args.iter().map(|(_, v)| v)),
    )
    .any(names_index)
        || el.children.iter().any(reads_row_index)
}

/// How a `<for>` block's mounted rows map onto the rows it should show.
struct RowDiff {
    /// Per wanted row, in row order: the mounted row that stays as it, or
    /// `None` when it mounts.
    slots: Vec<Option<usize>>,
    /// `(slot, mounted row)` for every kept row whose index changed.
    moved: Vec<(usize, usize)>,
    /// The children of the mounted rows that go.
    dropped: Vec<Entity>,
    /// The in-place writes the kept rows need.
    patches: Vec<RowPatch>,
    /// `row_order[slot]` is the position, once the kept rows have stayed
    /// and the new ones were appended, of the row that belongs at `slot`.
    /// `None` when that is already row order.
    row_order: Option<Vec<usize>>,
}

/// Match a block's mounted rows (`rows`, built from `row_items`, each
/// owning `body_len` consecutive entries of `kids`) to the rows it should
/// show (`desired`, over `items`), by key.
#[allow(clippy::too_many_arguments)]
fn diff_rows(
    rows: &[(usize, String)],
    row_items: &[ArrayItem],
    kids: &[Entity],
    body_len: usize,
    desired: &[(usize, String)],
    items: &[ArrayItem],
    template: &RowTemplate<'_>,
    report_missing: &dyn Fn(&str),
    lookup: &RowLookup<'_, '_>,
) -> RowDiff {
    let mut diff = RowDiff {
        slots: Vec::with_capacity(desired.len()),
        moved: Vec::new(),
        dropped: Vec::new(),
        patches: Vec::new(),
        row_order: None,
    };
    // Every mounted row owns `body_len` consecutive children. If something
    // else added or removed a child, no row can be found by position, and
    // every row mounts again.
    if kids.len() != rows.len() * body_len {
        diff.dropped = kids.to_vec();
        diff.slots.resize(desired.len(), None);
        return diff;
    }
    // The first mounted row with each key, and for each row the next one
    // with the same key, so a key that repeats matches its rows in order.
    let mut first: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::with_capacity(rows.len());
    let mut next = vec![usize::MAX; rows.len()];
    for (row, (_, key)) in rows.iter().enumerate().rev() {
        if let Some(after) = first.insert(key.as_str(), row) {
            next[row] = after;
        }
    }
    // A row whose record stayed and whose template never reads `{$index}`
    // resolves the same at any index, so it moves with nothing to rewrite.
    let reads_index = template.body.iter().any(reads_row_index);
    let mut kept = vec![false; rows.len()];
    for (slot, (index, key)) in desired.iter().enumerate() {
        let Some(row) = first.get(key.as_str()).copied() else {
            diff.slots.push(None);
            continue;
        };
        match next[row] {
            usize::MAX => first.remove(key.as_str()),
            after => first.insert(key.as_str(), after),
        };
        let item = &items[*index];
        let (was_index, _) = rows[row];
        let was = row_items.get(row);
        let follows = (was == Some(item) && (was_index == *index || !reads_index))
            || template.plan(
                &kids[row * body_len..(row + 1) * body_len],
                (was, was_index),
                (item, *index),
                report_missing,
                lookup,
                &mut diff.patches,
            );
        if !follows {
            diff.slots.push(None);
            continue;
        }
        kept[row] = true;
        if was_index != *index {
            diff.moved.push((slot, row));
        }
        diff.slots.push(Some(row));
    }
    for (row, _) in kept.iter().enumerate().filter(|(_, k)| !**k) {
        diff.dropped
            .extend_from_slice(&kids[row * body_len..(row + 1) * body_len]);
    }
    // Where each kept row lands once the dropped ones are gone.
    let mut place = vec![0; rows.len()];
    let mut staying = 0;
    for (row, &k) in kept.iter().enumerate() {
        place[row] = staying;
        staying += usize::from(k);
    }
    let mut appended = staying;
    let row_order: Vec<usize> = diff
        .slots
        .iter()
        .map(|kept| match kept {
            Some(row) => place[*row],
            None => {
                appended += 1;
                appended - 1
            }
        })
        .collect();
    if row_order.iter().enumerate().any(|(slot, &at)| slot != at) {
        diff.row_order = Some(row_order);
    }
    diff
}

/// Which of an element's placeholder-carrying strings differ between two
/// instances of the same template: the strings
/// [`lumen_ir::interpolate::substitute_attrs`] resolves, grouped by the
/// component each one lands on.
#[derive(Clone, Copy, Debug, Default)]
struct RowStringChanges {
    /// `text`, `placeholder` or a tooltip's body, which reach the element
    /// through [`resolve_strings`].
    strings: bool,
    id: bool,
    classes: bool,
    src: bool,
    type_role: bool,
    drag_payload: bool,
}

impl RowStringChanges {
    fn between(old: &Attributes, new: &Attributes) -> Self {
        Self {
            strings: old.text != new.text
                || old.placeholder != new.placeholder
                || old.tooltip.as_ref().map(|t| &t.text) != new.tooltip.as_ref().map(|t| &t.text),
            id: old.id != new.id,
            classes: old.classes != new.classes,
            src: old.src != new.src,
            type_role: old.type_role != new.type_role,
            drag_payload: old.drag_payload != new.drag_payload || old.drag_type != new.drag_type,
        }
    }

    fn any(self) -> bool {
        self.strings || self.id || self.classes || self.src || self.type_role || self.drag_payload
    }
}

/// One in-place write a kept `<for>` row needs: the entity, the attributes
/// its template resolves to for the new record, and which of them moved.
type RowPatch = (Entity, Box<Attributes>, RowStringChanges);

/// Whether a use site passes different arguments in two instances.
fn use_args_differ(old: &Element, new: &Element) -> bool {
    match (&old.frag_use, &new.frag_use) {
        (Some(a), Some(b)) => a.args != b.args,
        (None, None) => false,
        _ => true,
    }
}

/// Whether two instances of one template subtree resolve every placeholder
/// the same way.
fn same_resolution(old: &Element, new: &Element) -> bool {
    !RowStringChanges::between(&old.attrs, &new.attrs).any()
        && !use_args_differ(old, new)
        && old.attrs.widget_attributes == new.attrs.widget_attributes
        && old.children.len() == new.children.len()
        && old
            .children
            .iter()
            .zip(&new.children)
            .all(|(a, b)| same_resolution(a, b))
}

/// The children `spawn_element` builds for an element ahead of its markup
/// children: the knob of a `<toggle>` / `<switch>` and the thumb of a
/// `<slider>`.
fn generated_children(tag: &str) -> usize {
    usize::from(matches!(tag, "toggle" | "switch" | "slider"))
}

/// Collect the writes that take the entities `entity` heads from the `old`
/// instance of a row template to the `new` one. `false` when the row cannot
/// follow in place: the tree no longer has the shape the template spawned,
/// or a change reaches something that holds its own copy of the template (a
/// nested `<for>` / `<if>` body, a component use site).
fn plan_row_element(
    entity: Entity,
    old: &Element,
    new: &Element,
    lookup: &RowLookup<'_, '_>,
    out: &mut Vec<RowPatch>,
) -> bool {
    if !new.tag.is_empty() && lookup.tags.get(entity).map(|t| &*t.0) != Ok(new.tag.as_str()) {
        return false;
    }
    // A custom widget built its component from the attributes it was
    // written with; new values mean building it again, with the row.
    if use_args_differ(old, new) || old.attrs.widget_attributes != new.attrs.widget_attributes {
        return false;
    }
    let changes = RowStringChanges::between(&old.attrs, &new.attrs);
    if changes.any() {
        out.push((entity, new.attrs.boxed_clone(), changes));
    }
    if old.children.len() != new.children.len() {
        return false;
    }
    // A marker keeps its body as a template and builds from it later; a use
    // site hands its children to the fragment. Neither is walked here, so a
    // change that reaches into one cannot be followed in place.
    let holds_template = new.frag_use.is_some()
        || (new.tag == "for" && new.attrs.each.is_some())
        || (matches!(new.tag.as_str(), "if" | "dialog") && new.attrs.if_signal.is_some());
    if holds_template {
        return old
            .children
            .iter()
            .zip(&new.children)
            .all(|(a, b)| same_resolution(a, b));
    }
    if new.children.is_empty() {
        return true;
    }
    let skip = generated_children(&new.tag);
    let Some(kids) = lookup
        .children
        .get(entity)
        .ok()
        .and_then(|c| c.get(skip..skip + new.children.len()))
    else {
        return false;
    };
    kids.iter()
        .zip(old.children.iter().zip(&new.children))
        .all(|(&kid, (o, n))| plan_row_element(kid, o, n, lookup, out))
}

/// The queries a kept row's walk reads to line its entities up with its
/// template.
#[derive(bevy_ecs::system::SystemParam)]
pub struct RowLookup<'w, 's> {
    children: bevy_ecs::system::Query<'w, 's, &'static bevy_ecs::hierarchy::Children>,
    tags: bevy_ecs::system::Query<'w, 's, &'static lumen_core::components::LumenTag>,
}

/// What one `<for>` block's kept rows are rebuilt against when their
/// records change: the body template, the signals its `{$name}`
/// placeholders read, and the stylesheet its rows cascade through.
struct RowTemplate<'a> {
    body: &'a [Element],
    store: &'a PropertyStore,
    css: Option<&'a lumen_ir::css::Stylesheet>,
}

impl RowTemplate<'_> {
    /// Collect the writes that take a kept row, whose top-level entities
    /// are `roots`, from the record `old` at `old_index` to `new` at
    /// `new_index`. `false` when the row cannot follow in place; see
    /// [`plan_row_element`].
    fn plan(
        &self,
        roots: &[Entity],
        (old, old_index): (Option<&ArrayItem>, usize),
        (new, new_index): (&ArrayItem, usize),
        report_missing: &dyn Fn(&str),
        lookup: &RowLookup<'_, '_>,
        out: &mut Vec<RowPatch>,
    ) -> bool {
        if roots.len() != self.body.len() {
            return false;
        }
        let unknown = ArrayItem::new();
        let old_scope = Scope::new(self.store).with_row(old.unwrap_or(&unknown), old_index);
        let new_scope = Scope::new(self.store)
            .with_row(new, new_index)
            .reporting_to(report_missing);
        roots.iter().zip(self.body).all(|(&root, tmpl)| {
            let before = substitute_in_element_with_css(tmpl, &old_scope, self.css);
            let after = substitute_in_element_with_css(tmpl, &new_scope, self.css);
            plan_row_element(root, &before, &after, lookup, out)
        })
    }
}

/// Write the planned in-place changes of kept `<for>` rows onto their
/// entities, the way `spawn_element` would have built them from the same
/// attributes.
fn apply_row_patches(world: &mut World, patches: Vec<RowPatch>) {
    use lumen_core::components::{BindText, LumenTag, TextInput};
    use lumen_core::input::Focused;
    use lumen_primitives::TooltipSource;
    let mut shown = world.query::<(
        Option<&mut TextContent>,
        Option<&mut TextInput>,
        Option<&mut TooltipSource>,
        Has<Focused>,
        Has<BindText>,
    )>();
    for (entity, attrs, changes) in patches {
        if world.get_entity(entity).is_err() {
            continue;
        }
        if changes.strings {
            let authored = AuthoredStrings::from(&*attrs);
            let strings = resolve_strings(
                world.get_resource::<lumen_core::i18n::AppI18n>(),
                &authored,
                attrs.format.as_deref(),
            );
            if world.get::<AuthoredStrings>(entity).is_some() {
                world.entity_mut(entity).insert(authored);
            }
            if let Ok((text, input, tooltip, focused, bound)) = shown.get_mut(world, entity) {
                // A `bind-text` element shows its signal, not the markup.
                let text = if bound { None } else { text };
                crate::i18n::write_strings(strings, text, input, tooltip, focused);
            }
        }
        let mut e = world.entity_mut(entity);
        // A new id, class or typography role can change what the element's
        // styles are, so the element restyles.
        if changes.id {
            match &attrs.id {
                Some(id) => e.insert(LumenId(id.clone())),
                None => e.remove::<LumenId>(),
            };
            e.insert(lumen_core::components::StyleDirty);
        }
        if changes.classes {
            if attrs.classes.is_empty() {
                e.remove::<LumenClasses>();
            } else {
                e.insert(LumenClasses::from(attrs.classes.clone()));
            }
            e.insert(lumen_core::components::StyleDirty);
        }
        if changes.src && e.get::<LumenTag>().is_some_and(|t| &*t.0 == "image") {
            set_image_source(&mut e, attrs.src.as_deref());
        }
        if changes.type_role {
            match attrs.type_role.as_deref() {
                Some(role) => e.insert(TypographyRole(role.into())),
                None => e.remove::<TypographyRole>(),
            };
            e.insert(lumen_core::components::StyleDirty);
        }
        // An empty payload is the element's `id`, so a new id moves it too.
        if changes.drag_payload || changes.id {
            match drag_source(&attrs) {
                Some(source) => e.insert(source),
                None => e.remove::<lumen_os_dnd::DragSource>(),
            };
        }
    }
}

/// True when any element in the template tree carries a `{...}` placeholder
/// inside a selector-relevant attr (`id` or `class`). Such templates must
/// run the CSS cascade per row (post-substitution) because rule matching
/// depends on the substituted values; everything else can use the
/// cascade-once-per-template cache in [`ForMarker::cascaded_body`].
fn body_has_dynamic_selector_attrs(body: &[Element]) -> bool {
    fn walk(el: &Element) -> bool {
        if el.attrs.id.as_deref().is_some_and(|id| id.contains('{')) {
            return true;
        }
        if el.attrs.classes.iter().any(|c| c.contains('{')) {
            return true;
        }
        el.children.iter().any(walk)
    }
    body.iter().any(walk)
}

/// Apply the CSS cascade to `el` and every descendant, without any
/// placeholder substitution. Used to build the cascade-once template
/// cache for virtualized `<for>` rows.
fn cascade_element_tree(el: &mut Element, sheet: &lumen_ir::css::Stylesheet) {
    lumen_ir::css::reapply_detached(el, sheet, &lumen_ir::css::MediaContext::default());
    for child in el.children.iter_mut() {
        cascade_element_tree(child, sheet);
    }
}

/// Substitute the placeholders in a template subtree against `scope`, then
/// re-run the cascade over the result when a stylesheet is given.
///
/// The cascade has to come after substitution for a template whose `id` or
/// `class` holds a placeholder: what a rule matches depends on the value
/// that landed there.
pub fn substitute_in_element_with_css(
    template: &Element,
    scope: &Scope<'_>,
    css: Option<&lumen_ir::css::Stylesheet>,
) -> Element {
    let mut instance = substitute_element(template, scope);
    if let Some(sheet) = css {
        cascade_element_tree(&mut instance, sheet);
    }
    instance
}

/// Emit a `tracing::warn!` for a missing row field, deduplicated per
/// `(parent_id, field)` pair. A 1000-row `<for>` referencing a typo'd
/// field should warn once, not 1000 times.
fn warn_missing_row_field_once(parent_id: Entity, field: &str) {
    use std::collections::HashSet;
    use std::sync::Mutex;
    static SEEN: std::sync::OnceLock<Mutex<HashSet<(u64, String)>>> = std::sync::OnceLock::new();
    let key = (parent_id.to_bits(), field.to_string());
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = seen.lock().expect("warn-once mutex poisoned");
    if guard.insert(key) {
        tracing::warn!(
            target: "lumenc::spawn::row",
            "<for> row field `{field}` not present on iteration record - substituting empty string"
        );
    }
}

/// `spawn_element` analogue for the reconciler - must go through
/// `Commands` (deferred mutation) because the reconciler holds a query
/// borrow.
///
/// Implementation: queue a single world-closure that runs the real
/// [`spawn_element`] at command-apply time. The previous version was a
/// hand-mirrored copy of `spawn_element` that had drifted badly - it
/// never attached `TextInput`, `Toggleable` with its knob child,
/// `SliderValue` with its thumb child, `Scroll`/`ScrollOffset`,
/// `TabIndex`, `DropdownButton`/`DropdownOptionButton`/`MenuItemButton`,
/// `TabStripButton`, `TooltipSource`, `Validation`, `DocumentOrder`, ...
/// so every widget mounted inside an `<if>` / `<for>` / `<tab>` /
/// `<dialog>` body (tab panels compile to `<if eq>` gates, i.e. most of
/// a real app) spawned as a dead visual: toggles had no knob and no
/// state, sliders no thumb, inputs weren't focusable or editable,
/// dropdown headers didn't open on click, inner `<scroll>` containers
/// ignored the wheel, and Tab-cycle skipped the whole subtree (audit
/// root causes 5, 8, 9). Routing through `spawn_element` makes the two
/// paths structurally identical, forever. Commands apply in FIFO order,
/// so despawns queued before this in the same reconcile pass still land
/// first, and `parent` (spawned earlier in the queue, or pre-existing)
/// is alive by the time the closure runs.
pub(crate) fn spawn_body_child(
    commands: &mut bevy_ecs::system::Commands,
    el: &Element,
    parent: Entity,
    placeholders: Placeholders,
    kind: BodyChild,
) {
    let el = el.clone();
    commands.queue(move |world: &mut World| {
        // A block inside the body of another that closed this tick is gone
        // by now, and a body mounted under it would be left with no parent.
        if world.get_entity(parent).is_err() {
            return;
        }
        let id = spawn_subtree(world, &el, Some(parent), placeholders);
        match kind {
            // A gated body carries the attributes the load-time cascade
            // resolved, against the color scheme and viewport the app
            // started with, so a page reached by navigation after
            // `set_color_scheme`, or a dialog opened after the OS flipped
            // to dark, would mount in the scheme the app booted with. The
            // restyle that runs before the frame resolves it against the
            // live ones.
            BodyChild::Restyled => {
                world
                    .entity_mut(id)
                    .insert(lumen_core::components::StyleDirty);
            }
            // A virtualized row sits in the slot its index gives it, which
            // the reconciler holds over whatever the row's styles say, and
            // is resolved again in place as every row is.
            BodyChild::VirtualRow(slot) => {
                let mut ent = world.entity_mut(id);
                ent.insert(VirtualRow);
                lumen_core::style_overrides::hold_on::<VirtualRow>(&mut ent, *slot);
                ent.insert(lumen_core::components::StyleDirty);
            }
        }
        // Mount-direction transition (the CSS `@starting-style`
        // analogue): an element entering the tree with a
        // `transition: opacity ...` declaration starts fully transparent
        // and fades to its computed opacity. Gives fade-in dialogs /
        // menus / rows for free. Removal transitions (fade-out before
        // despawn) are intentionally NOT implemented - CSS itself can't
        // express them without JS, and holding despawns hostage to
        // animations would complicate every reconciler.
        crate::style_sheet::mark_entering(world, id);
        lumen_primitives::fade_in_on_mount(&mut world.entity_mut(id));
    });
}

/// What a body element [`spawn_body_child`] mounts is.
pub(crate) enum BodyChild {
    /// An element the restyle that runs before the frame resolves again in
    /// place: the body of an `<if>` that just opened, or a `<for>` row. A
    /// row's template cascade styled it on its own, with no ancestors, so a
    /// rule that reads an ancestor's class or id (`#list .name`,
    /// `.row.on .name`) reaches it only once it is resolved where it sits.
    Restyled,
    /// A virtualized `<for>` row, held in the slot given, and resolved again
    /// in place as [`Self::Restyled`] is.
    VirtualRow(Box<StyleValues>),
}

/// Marker on a virtualized `<for>` row. The slot it sits in is held in
/// [`StyleOverrides`](lumen_core::style_overrides::StyleOverrides) over
/// the row's own styles.
#[derive(bevy_ecs::component::Component, Clone, Copy, Debug, Default)]
#[require(lumen_core::style_overrides::StyleOverrides)]
pub struct VirtualRow;

impl StyleOwner for VirtualRow {
    const RANK: u8 = 20;
}

/// Put a `<for>` block's mounted rows back in row order. `row_order[slot]`
/// is the current position of the row that belongs at `slot`, and every
/// row owns `body_len` consecutive children. Queued as a command so this
/// tick's row spawns and despawns have landed by the time it reads the
/// child list, and so the write lands before [`renumber_document_order`]
/// walks the hierarchy.
fn sort_rows(world: &mut World, parent: Entity, body_len: usize, row_order: &[usize]) {
    let Some(kids) = world
        .get::<bevy_ecs::hierarchy::Children>(parent)
        .map(|c| c.iter().collect::<Vec<Entity>>())
    else {
        return;
    };
    // Rows on their way out keep where they are; only the live rows sort.
    let kids: Vec<Entity> = kids
        .into_iter()
        .filter(|&k| world.get::<crate::style_sheet::Leaving>(k).is_none())
        .collect();
    // Something else touched the child list, so the per-row slices no
    // longer line up. Leave it to the next reconcile, which rebuilds the
    // block on the same mismatch.
    if kids.len() != row_order.len() * body_len {
        return;
    }
    let mut ordered: Vec<Entity> = Vec::with_capacity(kids.len());
    for &row in row_order {
        ordered.extend_from_slice(&kids[row * body_len..(row + 1) * body_len]);
    }
    world.entity_mut(parent).insert_children(0, &ordered);
}

/// The UA-origin per-tag sizing defaults (D3 / task #29) live in
/// `skins/ua.css` now - an always-on stylesheet folded into the cascade
/// beneath any skin and beneath app CSS (see `crate::skins::UA` and
/// `run::loading::load_ir`), so a skinless app still gets a sizing
/// floor without a Rust-side table to keep in sync.
///
/// Four cases don't fit a plain CSS rule and stay here, running at spawn
/// and at every restyle after the cascade and inline attrs have been folded
/// into `attrs`:
///
/// - `<switch>` wants its UA `min-width` only when `width` is ALSO
///   unset (an explicit width already gives it a usable footprint).
///   CSS has no "set this property only if that other property is
///   unset" syntax, so this stays a Rust conditional instead of a
///   `ua.css` rule.
/// - A page host box fills the window. A multi-page app mounts each page
///   inside a synthetic gate keyed on the reserved active-page signal,
///   and that gate is the page's containing block: left at its content
///   size, a page whose shell asks for `height: 100%` resolves the
///   percentage against the shell itself and the bottom of the shell
///   lands past the bottom of the window. Pinning the gate to `<root>`'s
///   padding box gives every page the same full-window rect, which is
///   what Qt's `QStackedWidget` and Slint's page containers do; taking it
///   out of flow at the same time is what keeps the gates of the pages
///   that are NOT mounted - one empty sibling per page file - from
///   dividing the window between them. The gate is spelled `<if>`, and an
///   author's own `<if>` is an ordinary in-flow element, so the rule keys
///   on the signal rather than the tag and cannot be a `ua.css` selector.
/// - A `<dialog>` covers its parent: `position: absolute` with every
///   inset `0`, unless a rule or an attribute placed it. The rule would fit
///   in `ua.css`, but that sheet also reaches the web target's stylesheet,
///   where a modal dialog sits in the browser's top layer and has to stay
///   `position: fixed`.
/// - `<input>` / `<textarea>` default to `overflow: hidden` only when
///   neither the `overflow` shorthand nor `overflow-x` / `overflow-y`
///   was authored anywhere. `lumen_ir::css` never expands the `overflow`
///   shorthand into the longhands - they're independent properties to
///   the cascade, reconciled only afterward in `lumen_ir::convert` via
///   `.or()`, which doesn't know about origin. A plain `ua.css`
///   `overflow-x` rule would therefore out-rank an author's
///   shorthand-only `overflow: visible`, instead of losing to it as the
///   current behavior requires - so this checks the fully-resolved
///   `attrs` directly instead.
pub fn apply_ua_style_defaults(tag: &str, attrs: &Attributes, page_gate: bool, style: &mut Style) {
    if tag == "switch" && attrs.width.is_none() && attrs.min_width.is_none() {
        style.min_width = Length::Px(52.0);
    }
    if page_gate && attrs.position.is_none() {
        style.position = Position::Absolute;
        style.inset = Edges::default();
    }
    if tag == "dialog" {
        if attrs.position.is_none() {
            style.position = Position::Absolute;
        }
        if attrs.inset.is_none() {
            style.inset = Edges::default();
        }
    }
    if matches!(tag, "input" | "textarea") {
        // Long values scroll horizontally under the caret-keep-visible
        // offset (`TextInputScroll`) instead of painting past the field
        // box - clip like every real toolkit does. Author markup / CSS
        // overflow attrs still win.
        if attrs.overflow.is_none() && attrs.overflow_x.is_none() {
            style.overflow_x = Overflow::Hidden;
        }
        if attrs.overflow.is_none() && attrs.overflow_y.is_none() {
            style.overflow_y = Overflow::Hidden;
        }
    }
    if let Some(axis) = attrs.scroll {
        // A scroll container's automatic minimum size is zero (CSS
        // flexbox section 4.5): a `grow="1"` scroller in a fixed-height
        // column takes the space it is given and scrolls the rest,
        // instead of growing to its content and having nothing to scroll.
        // The layout engine keys that rule on `overflow`, which the
        // `scroll` attribute does not set, so it is set here: `scroll` on
        // the axes it scrolls and `hidden` on the other, as CSS computes
        // `visible` beside `scroll` and as the web target emits it.
        // Authored overflow attrs and `min-width` / `min-height` still win.
        let axis: ScrollAxis = axis.into();
        let overflow_for = |scrolls: bool| {
            if scrolls {
                Overflow::Scroll
            } else {
                Overflow::Hidden
            }
        };
        if attrs.overflow.is_none() && attrs.overflow_x.is_none() {
            style.overflow_x = overflow_for(axis.allows_x());
        }
        if attrs.overflow.is_none() && attrs.overflow_y.is_none() {
            style.overflow_y = overflow_for(axis.allows_y());
        }
    }
}

#[cfg(test)]
mod ua_style_tests {
    use super::*;
    use lumen_ir::layout_ir::{OverflowSpec, ScrollAxisSpec};

    fn ua_style(attrs: &Attributes) -> Style {
        let mut style = Style::from(attrs);
        apply_ua_style_defaults("scroll", attrs, false, &mut style);
        style
    }

    #[test]
    fn a_scroller_scrolls_its_axes_and_clips_the_other() {
        let y = ua_style(&Attributes {
            scroll: Some(ScrollAxisSpec::Y),
            ..Attributes::default()
        });
        assert_eq!(
            (y.overflow_x, y.overflow_y),
            (Overflow::Hidden, Overflow::Scroll)
        );
        let x = ua_style(&Attributes {
            scroll: Some(ScrollAxisSpec::X),
            ..Attributes::default()
        });
        assert_eq!(
            (x.overflow_x, x.overflow_y),
            (Overflow::Scroll, Overflow::Hidden)
        );
        let both = ua_style(&Attributes {
            scroll: Some(ScrollAxisSpec::Both),
            ..Attributes::default()
        });
        assert_eq!(
            (both.overflow_x, both.overflow_y),
            (Overflow::Scroll, Overflow::Scroll)
        );
    }

    #[test]
    fn an_authored_overflow_wins_over_the_scroller_default() {
        let s = ua_style(&Attributes {
            scroll: Some(ScrollAxisSpec::Both),
            overflow: Some(OverflowSpec::Hidden),
            ..Attributes::default()
        });
        assert_eq!(
            (s.overflow_x, s.overflow_y),
            (Overflow::Hidden, Overflow::Hidden)
        );
        let s = ua_style(&Attributes {
            scroll: Some(ScrollAxisSpec::Y),
            overflow_y: Some(OverflowSpec::Visible),
            ..Attributes::default()
        });
        assert_eq!(s.overflow_y, Overflow::Visible);
    }
}

/// Absolute-position [`Style`] seed for the toggle knob / slider thumb
/// child. `size` is the initial square side; `inset_px` is the top/left
/// offset (right / bottom stay `NaN` = auto so taffy doesn't
/// over-constrain against the explicit size). The runtime sync systems
/// refine size + inset once the track's laid-out rect is known.
fn knob_style(size: f32, inset_px: f32) -> Style {
    Style {
        position: lumen_core::components::Position::Absolute,
        width: Length::Px(size),
        height: Length::Px(size),
        inset: lumen_core::components::Edges {
            left: inset_px,
            top: inset_px,
            right: f32::NAN,
            bottom: f32::NAN,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod body_spawn_tests {
    //! The reconciler spawn path must produce the same widget behavior
    //! as the initial `spawn_element` walk. It used to be a drifted
    //! hand-mirror that skipped `TextInput`, `Toggleable` + knob,
    //! `SliderValue` + thumb, `Scroll`, `TabIndex`, `DropdownButton`,
    //! `DocumentOrder`, ... - so every widget inside an `<if>` / `<for>`
    //! / `<tab>` body spawned inert (audit RC5 / RC8 / RC9).
    use super::*;
    use bevy_ecs::system::RunSystemOnce;

    fn el(tag: &str) -> Element {
        Element {
            tag: tag.to_string(),
            ..Element::default()
        }
    }

    #[test]
    fn if_body_children_spawn_with_full_widget_behavior() {
        let mut world = World::new();
        world.insert_resource(PropertyStore::default());
        world
            .resource_mut::<PropertyStore>()
            .set_global_str("open", "1");

        let mut toggle = el("toggle");
        toggle.attrs.tab_index = Some(0);
        let mut slider = el("slider");
        slider.attrs.tab_index = Some(0);
        let mut input = el("input");
        input.attrs.tab_index = Some(0);
        let mut scroll = el("scroll");
        scroll.attrs.scroll = Some(lumen_ir::layout_ir::ScrollAxisSpec::Y);
        let mut header = el("button");
        header.attrs.dropdown_button = Some(lumen_ir::layout_ir::DropdownButtonSpec {
            open_signal: "__dropdown_open:x".to_string(),
            value_signal: "x".to_string(),
            options: vec![("a".to_string(), "A".to_string(), false)],
        });

        world.spawn(IfMarker {
            signal_name: "open".to_string(),
            body: vec![toggle, slider, input, scroll, header],
            currently_mounted: false,
            mode: IfMode::Hide,
            eq: None,
            applied_visible: None,
        });
        world.run_system_once(reconcile_if_blocks).unwrap();

        // <toggle> mounts stateful + with its knob child.
        let toggle_e = world
            .query::<(Entity, &Toggleable)>()
            .iter(&world)
            .next()
            .expect("toggle in an if-body must carry Toggleable")
            .0;
        let knob_parent = world
            .query_filtered::<&ChildOf, With<lumen_primitives::ToggleKnob>>()
            .iter(&world)
            .next()
            .expect("toggle in an if-body must spawn its knob child")
            .parent();
        assert_eq!(knob_parent, toggle_e, "knob is the toggle's child");

        // <slider> mounts stateful + with its thumb child.
        let slider_e = world
            .query::<(Entity, &SliderValue)>()
            .iter(&world)
            .next()
            .expect("slider in an if-body must carry SliderValue")
            .0;
        let thumb_parent = world
            .query_filtered::<&ChildOf, With<lumen_primitives::SliderThumb>>()
            .iter(&world)
            .next()
            .expect("slider in an if-body must spawn its thumb child")
            .parent();
        assert_eq!(thumb_parent, slider_e, "thumb is the slider's child");

        // <input> is editable/focusable; <scroll> receives the wheel;
        // the dropdown header opens on click.
        assert_eq!(
            world.query::<&TextInput>().iter(&world).count(),
            1,
            "input in an if-body must carry TextInput"
        );
        assert_eq!(
            world
                .query::<(&Scroll, &ScrollOffset)>()
                .iter(&world)
                .count(),
            1,
            "scroll in an if-body must carry Scroll + ScrollOffset"
        );
        assert_eq!(
            world
                .query::<&lumen_primitives::DropdownButton>()
                .iter(&world)
                .count(),
            1,
            "dropdown header in an if-body must carry DropdownButton"
        );
        // Unstyled controls still get UA fallback visuals: without a
        // `Visuals` component they paint nothing at all, so a skinless
        // app shows no groove and no field chrome.
        for (label, e) in [("slider", slider_e), ("toggle", toggle_e)] {
            assert!(
                world.get::<Visuals>(e).is_some(),
                "unstyled {label} must carry UA fallback Visuals"
            );
        }
        let input_e = world
            .query_filtered::<Entity, With<TextInput>>()
            .iter(&world)
            .next()
            .unwrap();
        assert!(
            world.get::<Visuals>(input_e).is_some(),
            "unstyled input must carry UA fallback Visuals"
        );

        // Tab cycle: focusables carry TabIndex + DocumentOrder.
        assert_eq!(
            world
                .query::<(&TabIndex, &lumen_core::components::DocumentOrder)>()
                .iter(&world)
                .count(),
            3,
            "if-body focusables must carry TabIndex + DocumentOrder"
        );
    }
}

#[cfg(test)]
mod document_order_tests {
    //! `DocumentOrder` is a position, not a spawn timestamp. A subtree
    //! that mounts after the initial walk - an `<if>` body, a `<for>`
    //! row - takes the counter values that were left over, which puts it
    //! behind every element already in the world. Tab then skipped a
    //! gated button into the list beside it, and the longer the list,
    //! the further the jump.
    use super::*;
    use bevy_ecs::system::RunSystemOnce;

    fn el(tag: &str) -> Element {
        Element {
            tag: tag.to_string(),
            ..Element::default()
        }
    }

    fn order_of(world: &World, e: Entity) -> u32 {
        world
            .get::<lumen_core::components::DocumentOrder>(e)
            .expect("every spawned element carries DocumentOrder")
            .0
    }

    /// `<root>` = head button, `<if>` holding one button, a long list,
    /// tail button. The gated button mounts last and must still sort
    /// between the head and the list.
    fn tree_with_a_gate(rows: usize) -> (World, Entity, Entity, Entity, Entity) {
        let mut world = World::new();
        world.insert_resource(PropertyStore::default());
        world
            .resource_mut::<PropertyStore>()
            .set_global_str("open", "1");

        let mut gate = el("if");
        gate.attrs.if_signal = Some("open".to_string());
        gate.children = vec![el("button")];
        let mut list = el("column");
        list.children = (0..rows).map(|_| el("button")).collect();
        let mut root = el("root");
        root.children = vec![el("button"), gate, list, el("button")];

        let root_e = spawn_subtree(&mut world, &root, None, Placeholders::Unresolved);
        let kids: Vec<Entity> = world
            .get::<bevy_ecs::hierarchy::Children>(root_e)
            .map(|c| c.iter().collect())
            .expect("root has children");
        let (head, gate_e, list_e, tail) = (kids[0], kids[1], kids[2], kids[3]);

        world.run_system_once(reconcile_if_blocks).unwrap();
        let gated = world
            .get::<bevy_ecs::hierarchy::Children>(gate_e)
            .and_then(|c| c.iter().next())
            .expect("the if body mounted");
        let first_row = world
            .get::<bevy_ecs::hierarchy::Children>(list_e)
            .and_then(|c| c.iter().next())
            .expect("the list has rows");
        world.run_system_once(renumber_document_order).unwrap();
        (world, head, gated, first_row, tail)
    }

    #[test]
    fn a_mounted_if_body_sorts_where_it_sits_not_where_it_landed() {
        let (world, head, gated, first_row, tail) = tree_with_a_gate(500);
        assert!(
            order_of(&world, head) < order_of(&world, gated),
            "the gated button follows the head button"
        );
        assert!(
            order_of(&world, gated) < order_of(&world, first_row),
            "the gated button precedes the list beside it"
        );
        assert!(
            order_of(&world, first_row) < order_of(&world, tail),
            "the list precedes the tail button"
        );
    }

    /// The same tree with an almost-empty list. The defect used to hide
    /// here, because being a couple of stops out of place still looks
    /// right; the ordering must not depend on the list's size at all.
    #[test]
    fn list_size_does_not_change_the_order() {
        let (world, head, gated, first_row, tail) = tree_with_a_gate(1);
        assert!(order_of(&world, head) < order_of(&world, gated));
        assert!(order_of(&world, gated) < order_of(&world, first_row));
        assert!(order_of(&world, first_row) < order_of(&world, tail));
    }

    /// The walk is a fixed point: running it over a tree that did not
    /// move leaves every number where it was.
    #[test]
    fn a_settled_tree_is_left_alone() {
        let (mut world, _, gated, _, _) = tree_with_a_gate(4);
        let before = order_of(&world, gated);
        world.clear_trackers();
        world.run_system_once(renumber_document_order).unwrap();
        assert_eq!(order_of(&world, gated), before);
    }
}

#[cfg(test)]
mod escape_tests {
    //! `close_dialogs_on_escape` - one Esc peels off the top-most open
    //! popup layer (dropdown -> menu -> dialog). Driven directly via
    //! `run_system_once` against a bare `World`.
    use super::*;
    use bevy_ecs::message::Messages;
    use bevy_ecs::system::RunSystemOnce;
    use lumen_core::input::{Key, KeyPressed, Modifiers, NamedKey};

    fn if_marker(signal: &str) -> IfMarker {
        IfMarker {
            signal_name: signal.to_string(),
            body: Vec::new(),
            currently_mounted: true,
            mode: IfMode::Hide,
            eq: None,
            applied_visible: None,
        }
    }

    fn press_escape(world: &mut World) {
        world
            .resource_mut::<Messages<KeyPressed>>()
            .write(KeyPressed {
                key: Key::Named(NamedKey::Escape),
                code: lumen_core::input::KeyCode::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                time_stamp: lumen_core::time::Instant::now(),
            });
    }

    fn run(world: &mut World) {
        world.run_system_once(close_dialogs_on_escape).unwrap();
        world.resource_mut::<Messages<KeyPressed>>().clear();
    }

    #[test]
    fn escape_closes_dropdown_before_dialog() {
        let mut world = World::new();
        world.init_resource::<Messages<KeyPressed>>();
        world.insert_resource(PropertyStore::default());

        // Dropdown open on top of an open dialog.
        world
            .resource_mut::<PropertyStore>()
            .set_global_bool("__dropdown_open:fruit", true);
        world.spawn(if_marker("__dropdown_open:fruit"));
        world
            .resource_mut::<PropertyStore>()
            .set_global_str("show_dialog", "1");
        world.spawn((if_marker("show_dialog"), DialogMarker));

        // First Esc: only the dropdown collapses.
        press_escape(&mut world);
        run(&mut world);
        let store = world.resource::<PropertyStore>();
        assert_eq!(
            store.get_global_bool("__dropdown_open:fruit"),
            Some(false),
            "dropdown closed first"
        );
        assert_eq!(
            store.get_global_str("show_dialog").as_deref(),
            Some("1"),
            "dialog still open after one press"
        );

        // Second Esc: now the dialog closes.
        press_escape(&mut world);
        run(&mut world);
        assert_eq!(
            world
                .resource::<PropertyStore>()
                .get_global_str("show_dialog")
                .as_deref(),
            Some(""),
            "dialog closes on the second press"
        );
    }

    #[test]
    fn escape_closes_menu_before_dialog() {
        let mut world = World::new();
        world.init_resource::<Messages<KeyPressed>>();
        world.insert_resource(PropertyStore::default());

        world
            .resource_mut::<PropertyStore>()
            .set_global_bool("__menu_open:file", true);
        world.spawn(if_marker("__menu_open:file"));
        world
            .resource_mut::<PropertyStore>()
            .set_global_str("show_dialog", "1");
        world.spawn((if_marker("show_dialog"), DialogMarker));

        press_escape(&mut world);
        run(&mut world);
        let store = world.resource::<PropertyStore>();
        assert_eq!(store.get_global_bool("__menu_open:file"), Some(false));
        assert_eq!(store.get_global_str("show_dialog").as_deref(), Some("1"));
    }

    /// Wave 3: an Escape that cancelled an in-flight press
    /// (`lumen_input::cancel_press_on_escape` set the consumed flag
    /// earlier in the Input stage) must not also close the dialog.
    #[test]
    fn escape_consumed_by_press_cancel_leaves_dialog_open() {
        let mut world = World::new();
        world.init_resource::<Messages<KeyPressed>>();
        world.insert_resource(PropertyStore::default());
        world
            .resource_mut::<PropertyStore>()
            .set_global_str("show_dialog", "1");
        world.spawn((if_marker("show_dialog"), DialogMarker));

        // Press-cancel consumed this Escape.
        world.insert_resource(lumen_core::input::EscapePressCancel(true));
        press_escape(&mut world);
        run(&mut world);
        assert_eq!(
            world
                .resource::<PropertyStore>()
                .get_global_str("show_dialog")
                .as_deref(),
            Some("1"),
            "dialog stays open when the Escape cancelled a press"
        );

        // Next Escape (no press in flight) closes as usual.
        world.insert_resource(lumen_core::input::EscapePressCancel(false));
        press_escape(&mut world);
        run(&mut world);
        assert_eq!(
            world
                .resource::<PropertyStore>()
                .get_global_str("show_dialog")
                .as_deref(),
            Some(""),
            "un-consumed Escape still closes the dialog"
        );
    }
}

/// W5 dialog contract - initial focus, focus restore, default-button
/// Enter, and the exactly-once accepted/rejected close event. Driven
/// via `run_system_once` against a bare `World` (same style as
/// `escape_tests`).
#[cfg(test)]
mod dialog_contract_tests {
    use super::*;
    use bevy_ecs::message::Messages;
    use bevy_ecs::system::RunSystemOnce;
    use lumen_core::components::{DocumentOrder, LumenId, LumenTag, TabIndex, Visible};
    use lumen_core::input::{
        ClickEvent, DialogClosed, FocusTracker, Focused, Key, KeyPressed, Modifiers, NamedKey,
        PointerButton,
    };

    fn if_marker(signal: &str) -> IfMarker {
        IfMarker {
            signal_name: signal.to_string(),
            body: Vec::new(),
            currently_mounted: true,
            mode: IfMode::Hide,
            eq: None,
            applied_visible: None,
        }
    }

    /// Dialog with a body: an input (autofocus optional), and two
    /// buttons (Cancel, Confirm-with-default-marker).
    struct Fixture {
        dialog: Entity,
        input: Entity,
        cancel: Entity,
        confirm: Entity,
        opener: Entity,
    }

    fn build(world: &mut World, autofocus_input: bool) -> Fixture {
        world.init_resource::<Messages<DialogClosed>>();
        world.init_resource::<Messages<KeyPressed>>();
        world.init_resource::<Messages<ClickEvent>>();
        world.insert_resource(FocusTracker(None));
        let opener = world
            .spawn((LumenTag("button".into()), TabIndex(0), DocumentOrder(0)))
            .id();
        let dialog = world
            .spawn((DialogMarker, if_marker("dlg_open"), Visible(false)))
            .id();
        let mut input = world.spawn((
            LumenTag("input".into()),
            TabIndex(0),
            DocumentOrder(10),
            ChildOf(dialog),
        ));
        if autofocus_input {
            input.insert(AutoFocus);
        }
        let input = input.id();
        let cancel = world
            .spawn((
                LumenTag("button".into()),
                TabIndex(0),
                DocumentOrder(11),
                ChildOf(dialog),
            ))
            .id();
        let confirm = world
            .spawn((
                LumenTag("button".into()),
                TabIndex(0),
                DocumentOrder(12),
                DefaultButton,
                ChildOf(dialog),
            ))
            .id();
        Fixture {
            dialog,
            input,
            cancel,
            confirm,
            opener,
        }
    }

    fn run_lifecycle(world: &mut World) {
        world.run_system_once(manage_dialog_lifecycle).unwrap();
    }

    fn set_open(world: &mut World, dialog: Entity, open: bool) {
        world.entity_mut(dialog).insert(Visible(open));
    }

    fn drain_closed(world: &mut World) -> Vec<DialogClosed> {
        world
            .resource_mut::<Messages<DialogClosed>>()
            .drain()
            .collect()
    }

    #[test]
    fn open_focuses_autofocus_descendant() {
        let mut world = World::new();
        let fx = build(&mut world, true);
        world.insert_resource(FocusTracker(Some(fx.opener)));
        run_lifecycle(&mut world); // seed session (closed)
        set_open(&mut world, fx.dialog, true);
        run_lifecycle(&mut world); // open edge + focus pass
        assert_eq!(world.resource::<FocusTracker>().0, Some(fx.input));
        assert!(world.get::<Focused>(fx.input).is_some());
    }

    #[test]
    fn open_without_autofocus_focuses_first_focusable_descendant() {
        let mut world = World::new();
        let fx = build(&mut world, false);
        world.insert_resource(FocusTracker(Some(fx.opener)));
        run_lifecycle(&mut world);
        set_open(&mut world, fx.dialog, true);
        run_lifecycle(&mut world);
        assert_eq!(
            world.resource::<FocusTracker>().0,
            Some(fx.input),
            "input has the lowest DocumentOrder among focusables"
        );
    }

    #[test]
    fn close_restores_previous_focus_and_fires_rejected_once() {
        let mut world = World::new();
        let fx = build(&mut world, true);
        world.insert_resource(FocusTracker(Some(fx.opener)));
        world.entity_mut(fx.opener).insert(Focused);
        run_lifecycle(&mut world);
        set_open(&mut world, fx.dialog, true);
        run_lifecycle(&mut world);
        assert_eq!(world.resource::<FocusTracker>().0, Some(fx.input));
        // Close (e.g. Escape wrote the signal; Visible flipped).
        set_open(&mut world, fx.dialog, false);
        run_lifecycle(&mut world);
        assert_eq!(
            world.resource::<FocusTracker>().0,
            Some(fx.opener),
            "focus returns to the pre-open holder"
        );
        let closed = drain_closed(&mut world);
        assert_eq!(closed.len(), 1, "exactly one close event");
        assert!(!closed[0].accepted, "non-default close is rejected");
        // Further idle ticks: no repeats.
        run_lifecycle(&mut world);
        run_lifecycle(&mut world);
        assert!(drain_closed(&mut world).is_empty(), "never fires twice");
    }

    #[test]
    fn default_button_click_resolves_close_as_accepted_exactly_once() {
        let mut world = World::new();
        let fx = build(&mut world, true);
        run_lifecycle(&mut world);
        set_open(&mut world, fx.dialog, true);
        run_lifecycle(&mut world);
        // Pointer click lands on the confirm button's TEXT CHILD
        // (hit-shadowing) - the accept marker must still resolve.
        let text_child = world.spawn(ChildOf(fx.confirm)).id();
        world
            .resource_mut::<Messages<ClickEvent>>()
            .write(ClickEvent {
                entity: text_child,
                position: glam::Vec2::ZERO,
                button: PointerButton::Primary,
                local: None,
            });
        world
            .run_system_once(mark_dialog_accept_on_default_click)
            .unwrap();
        set_open(&mut world, fx.dialog, false);
        run_lifecycle(&mut world);
        let closed = drain_closed(&mut world);
        assert_eq!(closed.len(), 1);
        assert!(closed[0].accepted, "default-button close is accepted");
        assert_eq!(closed[0].id, "dlg_open", "falls back to the open signal");
        // Re-open + Escape-close: verdict resets to rejected.
        set_open(&mut world, fx.dialog, true);
        run_lifecycle(&mut world);
        set_open(&mut world, fx.dialog, false);
        run_lifecycle(&mut world);
        let closed = drain_closed(&mut world);
        assert_eq!(closed.len(), 1);
        assert!(
            !closed[0].accepted,
            "pending accept never leaks into the next cycle"
        );
    }

    #[test]
    fn dialog_id_attribute_wins_over_signal_name() {
        let mut world = World::new();
        let fx = build(&mut world, true);
        world
            .entity_mut(fx.dialog)
            .insert(LumenId("demo-dialog".into()));
        run_lifecycle(&mut world);
        set_open(&mut world, fx.dialog, true);
        run_lifecycle(&mut world);
        set_open(&mut world, fx.dialog, false);
        run_lifecycle(&mut world);
        let closed = drain_closed(&mut world);
        assert_eq!(closed[0].id, "demo-dialog");
    }

    fn press_enter(world: &mut World) {
        world
            .resource_mut::<Messages<KeyPressed>>()
            .write(KeyPressed {
                key: Key::Named(NamedKey::Enter),
                code: lumen_core::input::KeyCode::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                time_stamp: lumen_core::time::Instant::now(),
            });
    }

    fn run_enter(world: &mut World) {
        world
            .run_system_once(activate_dialog_default_on_enter)
            .unwrap();
        world.resource_mut::<Messages<KeyPressed>>().clear();
    }

    fn synthesized_clicks(world: &mut World) -> Vec<Entity> {
        world
            .resource_mut::<Messages<ClickEvent>>()
            .drain()
            .map(|c| c.entity)
            .collect()
    }

    #[test]
    fn enter_on_non_button_focus_activates_default() {
        let mut world = World::new();
        let fx = build(&mut world, true);
        run_lifecycle(&mut world);
        set_open(&mut world, fx.dialog, true);
        run_lifecycle(&mut world); // focus lands on the input
        press_enter(&mut world);
        run_enter(&mut world);
        assert_eq!(
            synthesized_clicks(&mut world),
            vec![fx.confirm],
            "Enter with focus on the (single-line) input clicks the default button"
        );
        assert!(
            world
                .get::<DialogSession>(fx.dialog)
                .unwrap()
                .pending_accept,
            "Enter-default marks the accept path"
        );
    }

    #[test]
    fn enter_on_focused_button_does_not_double_activate() {
        let mut world = World::new();
        let fx = build(&mut world, false);
        run_lifecycle(&mut world);
        set_open(&mut world, fx.dialog, true);
        run_lifecycle(&mut world);
        // Focus the CANCEL button: Enter must go to it (via the normal
        // activate_focused_on_enter path), not the default button.
        world.insert_resource(FocusTracker(Some(fx.cancel)));
        press_enter(&mut world);
        run_enter(&mut world);
        assert!(
            synthesized_clicks(&mut world).is_empty(),
            "focused button consumes Enter itself"
        );
    }

    #[test]
    fn enter_ignores_closed_dialogs() {
        let mut world = World::new();
        let fx = build(&mut world, false);
        run_lifecycle(&mut world);
        world.insert_resource(FocusTracker(None));
        press_enter(&mut world);
        run_enter(&mut world);
        assert!(synthesized_clicks(&mut world).is_empty());
        let _ = fx;
    }

    #[test]
    fn enter_falls_back_to_first_enabled_button_without_default_marker() {
        let mut world = World::new();
        let fx = build(&mut world, false);
        world.entity_mut(fx.confirm).remove::<DefaultButton>();
        run_lifecycle(&mut world);
        set_open(&mut world, fx.dialog, true);
        run_lifecycle(&mut world);
        world.insert_resource(FocusTracker(Some(fx.input)));
        press_enter(&mut world);
        run_enter(&mut world);
        assert_eq!(
            synthesized_clicks(&mut world),
            vec![fx.cancel],
            "Qt autoDefault: first enabled button in markup order"
        );
    }
}

#[cfg(test)]
mod css_spawn_wiring_tests {
    //! Phase 2 (skin-tokens): CSS-authored values resolved into
    //! `Attributes` must reach the runtime at SPAWN, not only via a live
    //! restyle - a value that only shows up after a theme flip and not on
    //! first launch is exactly the bug these tests pin.
    use super::*;

    fn el(tag: &str) -> Element {
        Element {
            tag: tag.to_string(),
            ..Element::default()
        }
    }

    #[test]
    fn input_gets_caret_width_and_password_character_from_css() {
        let mut world = World::new();
        let mut input = el("input");
        input.attrs.caret_width = Some(3.5);
        input.attrs.password_character = Some('#');
        let e = spawn_subtree(&mut world, &input, None, Placeholders::Unresolved);

        assert_eq!(
            world.get::<lumen_core::components::CaretWidth>(e),
            Some(&lumen_core::components::CaretWidth(3.5))
        );
        assert_eq!(
            world.get::<lumen_core::components::PasswordCharacter>(e),
            Some(&lumen_core::components::PasswordCharacter('#'))
        );
    }

    /// An unauthored `<input>` still carries both components, holding the
    /// `Default` fallback - inserted unconditionally, the same contract
    /// pattern as `KnobGeometry` / `PopupGap`, not left absent.
    #[test]
    fn input_gets_default_caret_width_and_password_character_when_unauthored() {
        let mut world = World::new();
        let e = spawn_subtree(&mut world, &el("input"), None, Placeholders::Unresolved);

        assert_eq!(
            world.get::<lumen_core::components::CaretWidth>(e),
            Some(&lumen_core::components::CaretWidth::default())
        );
        assert_eq!(
            world.get::<lumen_core::components::PasswordCharacter>(e),
            Some(&lumen_core::components::PasswordCharacter::default())
        );
    }

    /// An `<a href>` is interactive, so it takes the pointer whether or
    /// not it paints: hit-testing keys on the layout rect plus
    /// interactivity. `-1` keeps links out of the Tab chain, matching
    /// HTML's "focusable by pointer, not tabbable".
    #[test]
    fn anchor_is_a_pointer_target_without_a_background() {
        let mut world = World::new();
        let mut a = el("a");
        a.attrs.href = Some("about".to_string());
        let e = spawn_subtree(&mut world, &a, None, Placeholders::Unresolved);

        assert!(
            world.get::<Visuals>(e).is_none(),
            "an unstyled anchor paints nothing"
        );
        assert_eq!(
            world.get::<TabIndex>(e).map(|t| t.0),
            Some(-1),
            "an anchor is a pointer target but not a Tab stop"
        );
    }

    /// An authored `tab-index` on a link wins - that is how an author
    /// puts one in the Tab chain.
    #[test]
    fn authored_tab_index_on_an_anchor_wins() {
        let mut world = World::new();
        let mut a = el("a");
        a.attrs.href = Some("about".to_string());
        a.attrs.tab_index = Some(0);
        let e = spawn_subtree(&mut world, &a, None, Placeholders::Unresolved);

        assert_eq!(world.get::<TabIndex>(e).map(|t| t.0), Some(0));
    }

    /// A non-text-input element must not gain either component at all -
    /// they are only meaningful on `<input>` / `<textarea>`.
    #[test]
    fn non_input_does_not_get_caret_width_or_password_character() {
        let mut world = World::new();
        let e = spawn_subtree(&mut world, &el("column"), None, Placeholders::Unresolved);

        assert!(world.get::<lumen_core::components::CaretWidth>(e).is_none());
        assert!(
            world
                .get::<lumen_core::components::PasswordCharacter>(e)
                .is_none()
        );
    }

    /// `<textarea>` gets the same wiring as `<input>` - both share the
    /// gate.
    #[test]
    fn textarea_gets_caret_width_from_css() {
        let mut world = World::new();
        let mut textarea = el("textarea");
        textarea.attrs.caret_width = Some(4.0);
        let e = spawn_subtree(&mut world, &textarea, None, Placeholders::Unresolved);

        assert_eq!(
            world.get::<lumen_core::components::CaretWidth>(e),
            Some(&lumen_core::components::CaretWidth(4.0))
        );
    }

    /// `line-height` alone (see `lumen_ir::convert`'s
    /// `line_height_alone_produces_a_text_style` for the same case at the
    /// conversion layer) reaches the spawned `TextStyle`.
    #[test]
    fn text_style_carries_authored_line_height_at_spawn() {
        let mut world = World::new();
        let mut label = el("label");
        label.attrs.line_height = Some(lumen_ir::layout_ir::LineHeightSpec::Multiplier(1.6));
        let e = spawn_subtree(&mut world, &label, None, Placeholders::Unresolved);

        let ts = world
            .get::<TextStyle>(e)
            .expect("line-height alone must still spawn a TextStyle");
        assert_eq!(
            ts.line_height,
            Some(lumen_core::components::LineHeightSpec::Multiplier(1.6))
        );
    }

    /// Every new `scrollbar-*` field spawn was silently dropping (only
    /// `thumb` / `track` / `width` reached `ScrollbarStyle`) now converts
    /// and lands, including the ms -> s duration conversion for the fade
    /// timings.
    #[test]
    fn scrollbar_style_carries_the_new_css_fields_at_spawn() {
        let mut world = World::new();
        let mut column = el("column");
        column.attrs.scrollbar_thickness = Some(10.0);
        column.attrs.scrollbar_thickness_thin = Some(5.0);
        column.attrs.scrollbar_margin = Some(3.0);
        column.attrs.scrollbar_min_thumb = Some(24.0);
        column.attrs.scrollbar_hover_boost = Some(2.5);
        column.attrs.scrollbar_fade_delay_ms = Some(2000);
        column.attrs.scrollbar_fade_duration_ms = Some(500);
        let e = spawn_subtree(&mut world, &column, None, Placeholders::Unresolved);

        let sb = world
            .get::<lumen_core::input::ScrollbarStyle>(e)
            .expect("authored scrollbar-* properties must spawn a ScrollbarStyle");
        assert_eq!(sb.thickness, 10.0);
        assert_eq!(sb.thickness_thin, 5.0);
        assert_eq!(sb.margin, 3.0);
        assert_eq!(sb.min_thumb, 24.0);
        assert_eq!(sb.hover_boost, 2.5);
        assert_eq!(sb.fade_delay_secs, 2.0, "2000ms -> 2.0s");
        assert_eq!(sb.fade_secs, 0.5, "500ms -> 0.5s");
    }

    /// A field from this batch authored ALONE - nothing else
    /// scrollbar-related - must still spawn `ScrollbarStyle`. The guard
    /// used to check only `scrollbar_color` / `scrollbar_width`, so e.g.
    /// `scrollbar-thickness` on its own never got a component at all -
    /// the same silent-drop shape as the `TextStyle` guard bug.
    #[test]
    fn scrollbar_thickness_alone_spawns_scrollbar_style() {
        let mut world = World::new();
        let mut column = el("column");
        column.attrs.scrollbar_thickness = Some(12.0);
        let e = spawn_subtree(&mut world, &column, None, Placeholders::Unresolved);

        assert!(
            world.get::<lumen_core::input::ScrollbarStyle>(e).is_some(),
            "scrollbar-thickness alone must spawn ScrollbarStyle"
        );
    }

    /// A plain element with no scrollbar properties at all must not gain
    /// a `ScrollbarStyle` - the "harmless on non-scroll entities" claim
    /// in the spawn comment depends on absence, not a zeroed component.
    #[test]
    fn no_scrollbar_properties_spawns_no_scrollbar_style() {
        let mut world = World::new();
        let e = spawn_subtree(&mut world, &el("column"), None, Placeholders::Unresolved);

        assert!(world.get::<lumen_core::input::ScrollbarStyle>(e).is_none());
    }

    /// A world whose globals hold `name`, which is the state a page arrives
    /// with in a browser: the seed is applied before the tree is built.
    fn world_holding(pairs: &[(&str, &str)]) -> World {
        let mut world = World::new();
        let mut store = PropertyStore::default();
        for (name, value) in pairs {
            store.set_global_str(name, *value);
        }
        world.insert_resource(store);
        world
    }

    #[test]
    fn a_placeholder_naming_a_global_is_resolved_when_the_element_is_built() {
        let mut world = world_holding(&[("name", "Ada")]);
        let mut label = el("label");
        label.attrs.text = Some("hello {name}".to_string());
        label.attrs.classes = vec!["tier-{name}".to_string()];
        let e = spawn_subtree(&mut world, &label, None, Placeholders::Unresolved);

        assert_eq!(
            world.get::<TextContent>(e).map(|text| text.0.as_str()),
            Some("hello Ada"),
            "the web emitter writes the same string into the page"
        );
        let classes = world
            .get::<lumen_core::components::LumenClasses>(e)
            .expect("a class list");
        assert!(
            classes.0.iter().any(|class| &**class == "tier-Ada"),
            "{:?}",
            classes.0
        );
    }

    #[test]
    fn a_placeholder_no_global_answers_stays_in_the_text() {
        let mut world = world_holding(&[]);
        let mut label = el("label");
        label.attrs.text = Some("hello {name}".to_string());
        let e = spawn_subtree(&mut world, &label, None, Placeholders::Unresolved);

        assert_eq!(
            world.get::<TextContent>(e).map(|text| text.0.as_str()),
            Some("hello {name}")
        );
    }

    #[test]
    fn a_tree_a_row_already_walked_is_not_walked_again() {
        let mut world = world_holding(&[("name", "Ada")]);
        let mut label = el("label");
        // What a row field held, written in by the row walk. It is text, and
        // reading it as a placeholder would put the global in its place.
        label.attrs.text = Some("{name}".to_string());
        let e = spawn_subtree(&mut world, &label, None, Placeholders::Resolved);

        assert_eq!(
            world.get::<TextContent>(e).map(|text| text.0.as_str()),
            Some("{name}")
        );
    }
}

#[cfg(test)]
mod virtualized_for_tests {
    //! A virtualized `<for>` remembers each mounted row by its index into
    //! the array it was built from. When the array shrinks under the
    //! window (a search filter), those indices can point past its end.
    use super::*;
    use bevy_ecs::system::RunSystemOnce;
    use lumen_core::signals::{ArrayItem, ArraySignals};

    fn rows(ids: &[usize]) -> Vec<ArrayItem> {
        ids.iter()
            .map(|i| {
                let mut m = ArrayItem::default();
                m.insert("id".to_string(), i.to_string());
                m.insert("label".to_string(), format!("row {i}"));
                m
            })
            .collect()
    }

    #[test]
    fn a_filter_that_shrinks_the_array_under_the_window_keeps_the_surviving_row() {
        let mut world = World::new();
        let mut arrays = ArraySignals::default();
        arrays.set("rows", rows(&[0, 1, 2]));
        world.insert_resource(arrays);
        world.insert_resource(PropertyStore::default());

        let mut label = Element {
            tag: "label".to_string(),
            ..Element::default()
        };
        label.attrs.text = Some("{label}".to_string());
        let block = world
            .spawn((
                lumen_core::components::Style::default(),
                ForMarker {
                    array_name: "rows".into(),
                    body: vec![label],
                    key_field: Some("id".to_string()),
                    virtualized: true,
                    row_height: 20.0,
                    cell_width: None,
                    grid: None,
                    range: 0..0,
                    rows: Vec::new(),
                    cascaded_body: None,
                    row_items: Vec::new(),
                },
            ))
            .id();
        world.run_system_once(reconcile_for_blocks).unwrap();
        assert_eq!(world.get::<ForMarker>(block).unwrap().rows.len(), 3);

        // The filter keeps only the last row: it moves to index 0, and the
        // rows mounted at indices 1 and 2 have no record left.
        world.resource_mut::<ArraySignals>().set("rows", rows(&[2]));
        world.run_system_once(reconcile_for_blocks).unwrap();

        assert_eq!(
            world.get::<ForMarker>(block).unwrap().rows,
            vec![(0, "2".to_string())]
        );
        let kids: Vec<Entity> = world
            .get::<bevy_ecs::hierarchy::Children>(block)
            .map(|c| c.iter().collect())
            .unwrap_or_default();
        assert_eq!(kids.len(), 1);
        assert_eq!(
            world.get::<TextContent>(kids[0]).map(|t| t.0.as_str()),
            Some("row 2")
        );
    }
}

#[cfg(test)]
mod virtualized_grid_tests {
    //! `cell-width` lays a virtualized `<for>` out as a grid: the column
    //! count comes from the block's width and gap, the window is whole grid
    //! rows, and a width change re-slots the mounted cells.
    use super::*;
    use bevy_ecs::message::{MessageRegistry, Messages};
    use bevy_ecs::system::RunSystemOnce;
    use lumen_core::components::{Edges, Gap, Length, Style, Transform};
    use lumen_core::input::{Scroll, ScrollOffset};
    use lumen_core::signals::{ArrayItem, ArraySignals, MountedRangeChanged};

    const CELL_W: f32 = 84.0;
    const ROW_H: f32 = 92.0;
    const GAP: f32 = 8.0;

    fn items(n: usize) -> Vec<ArrayItem> {
        (0..n)
            .map(|i| {
                let mut m = ArrayItem::default();
                m.insert("id".to_string(), i.to_string());
                m
            })
            .collect()
    }

    /// A 300 px tall scroll holding a grid over `n` items, its block laid
    /// out `width` wide with an 8 px gap.
    fn grid(n: usize, width: f32) -> (World, Entity, Entity) {
        let mut world = World::new();
        let mut arrays = ArraySignals::default();
        arrays.set("items", items(n));
        world.insert_resource(arrays);
        world.insert_resource(PropertyStore::default());
        MessageRegistry::register_message::<MountedRangeChanged>(&mut world);
        let scroll = world
            .spawn((
                Scroll::default(),
                ScrollOffset::default(),
                Transform::new(glam::Vec2::ZERO, glam::Vec2::new(width, 300.0)),
            ))
            .id();
        let mut cell = Element {
            tag: "label".to_string(),
            ..Element::default()
        };
        cell.attrs.text = Some("{id}".to_string());
        let block = world
            .spawn((
                Style {
                    gap: Gap::all(GAP),
                    ..Style::default()
                },
                Transform::new(glam::Vec2::ZERO, glam::Vec2::new(width, 0.0)),
                ForMarker {
                    array_name: "items".into(),
                    body: vec![cell],
                    key_field: Some("id".to_string()),
                    virtualized: true,
                    row_height: ROW_H,
                    cell_width: Some(CELL_W),
                    grid: None,
                    range: 0..0,
                    rows: Vec::new(),
                    cascaded_body: None,
                    row_items: Vec::new(),
                },
                ChildOf(scroll),
            ))
            .id();
        world.run_system_once(reconcile_for_blocks).unwrap();
        (world, scroll, block)
    }

    fn kids(world: &World, block: Entity) -> Vec<Entity> {
        world
            .get::<bevy_ecs::hierarchy::Children>(block)
            .map(|c| c.iter().collect())
            .unwrap_or_default()
    }

    /// The `(left, top, width)` slot of the cell showing item `index`.
    fn slot(world: &World, block: Entity, index: usize) -> (f32, f32, Length) {
        let e = kids(world, block)
            .into_iter()
            .find(|&e| {
                world
                    .get::<TextContent>(e)
                    .is_some_and(|t| t.0 == index.to_string())
            })
            .unwrap_or_else(|| panic!("item {index} is mounted"));
        let style = world.get::<Style>(e).expect("a style");
        (style.inset.left, style.inset.top, style.width)
    }

    fn reported(world: &mut World) -> Vec<(usize, usize)> {
        world
            .resource_mut::<Messages<MountedRangeChanged>>()
            .drain()
            .map(|m| (m.first, m.last))
            .collect()
    }

    #[test]
    fn columns_are_as_many_cells_as_the_width_holds_and_never_none() {
        let columns =
            |width: f32, gap: f32| GridGeometry::new(CELL_W, width, Gap::all(gap)).columns;
        // (400 + 8) / (84 + 8) = 4.4
        assert_eq!(columns(400.0, GAP), 4);
        // Four cells and three gaps fill 360 exactly.
        assert_eq!(columns(360.0, GAP), 4);
        assert_eq!(columns(359.0, GAP), 3);
        assert_eq!(columns(420.0, 0.0), 5);
        assert_eq!(
            columns(10.0, GAP),
            1,
            "a block narrower than a cell still holds one"
        );
        let pct = Gap {
            column_pct: Some(2.0),
            ..Gap::all(0.0)
        };
        assert_eq!(GridGeometry::new(CELL_W, 400.0, pct).column_gap, 8.0);
    }

    #[test]
    fn a_grid_mounts_whole_grid_rows_of_the_window_and_slots_each_cell() {
        let (mut world, _, block) = grid(5000, 400.0);
        // 4 columns, a 100 px row pitch: the 300 px viewport shows 3 grid
        // rows, and the buffer is max(2, ceil(8 / 4)) = 2 rows below.
        assert_eq!(kids(&world, block).len(), 5 * 4);
        assert_eq!(slot(&world, block, 0), (0.0, 0.0, Length::Px(CELL_W)));
        assert_eq!(slot(&world, block, 5), (92.0, 100.0, Length::Px(CELL_W)));
        assert_eq!(slot(&world, block, 19), (276.0, 400.0, Length::Px(CELL_W)));
        // 1250 grid rows, 1249 gaps between them.
        let extent = Length::Px(1250.0 * ROW_H + 1249.0 * GAP);
        let style = world.get::<Style>(block).unwrap();
        assert_eq!((style.height, style.min_height), (extent, extent));
        assert_eq!(reported(&mut world), vec![(0, 20)]);
    }

    #[test]
    fn a_scroll_moves_the_window_by_grid_rows_and_reports_it() {
        let (mut world, scroll, block) = grid(5000, 400.0);
        reported(&mut world);
        world.get_mut::<ScrollOffset>(scroll).unwrap().0.y = 1000.0;
        world.run_system_once(reconcile_for_blocks).unwrap();
        // Grid rows 10..13 show; 8..15 mount with the buffer.
        assert_eq!(world.get::<ForMarker>(block).unwrap().range, 32..60);
        assert_eq!(kids(&world, block).len(), 28);
        assert_eq!(slot(&world, block, 33), (92.0, 800.0, Length::Px(CELL_W)));
        assert_eq!(reported(&mut world), vec![(32, 60)]);
        // A tick that moves nothing reports nothing.
        world.run_system_once(reconcile_for_blocks).unwrap();
        assert!(reported(&mut world).is_empty());
    }

    #[test]
    fn a_narrower_block_re_slots_the_cells_it_keeps() {
        let (mut world, scroll, block) = grid(5000, 400.0);
        reported(&mut world);
        let kept = kids(&world, block)[5];
        world.get_mut::<Transform>(block).unwrap().size.x = 200.0;
        world.get_mut::<Transform>(scroll).unwrap().size.x = 200.0;
        world.run_system_once(reconcile_for_blocks).unwrap();
        // 2 columns: 3 grid rows show, and the buffer grows to 4 rows.
        assert_eq!(kids(&world, block).len(), 7 * 2);
        assert!(kids(&world, block).contains(&kept), "item 5 keeps its cell");
        assert_eq!(slot(&world, block, 5), (92.0, 200.0, Length::Px(CELL_W)));
        assert_eq!(slot(&world, block, 0), (0.0, 0.0, Length::Px(CELL_W)));
        let extent = Length::Px(2500.0 * ROW_H + 2499.0 * GAP);
        assert_eq!(world.get::<Style>(block).unwrap().height, extent);
        assert_eq!(reported(&mut world), vec![(0, 14)]);
    }

    #[test]
    fn a_layout_that_changes_the_column_count_asks_for_a_tick() {
        let (mut world, _, block) = grid(50, 400.0);
        world.insert_resource(lumen_core::render_world::AnimationsActive::default());
        // Wider, but not by a whole cell: the grid is laid out as it was.
        world.get_mut::<Transform>(block).unwrap().size.x = 420.0;
        world.run_system_once(request_tick_on_grid_reflow).unwrap();
        assert!(
            !world
                .resource::<lumen_core::render_world::AnimationsActive>()
                .get()
        );
        world.get_mut::<Transform>(block).unwrap().size.x = 500.0;
        world.run_system_once(request_tick_on_grid_reflow).unwrap();
        assert!(
            world
                .resource::<lumen_core::render_world::AnimationsActive>()
                .get()
        );
    }

    #[test]
    fn a_grid_mounts_nothing_until_it_is_laid_out() {
        let (mut world, _, block) = grid(50, 0.0);
        assert!(kids(&world, block).is_empty());
        assert!(reported(&mut world).is_empty());
        world.insert_resource(lumen_core::render_world::AnimationsActive::default());
        world.get_mut::<Transform>(block).unwrap().size.x = 400.0;
        world.run_system_once(request_tick_on_grid_reflow).unwrap();
        assert!(
            world
                .resource::<lumen_core::render_world::AnimationsActive>()
                .get(),
            "the first layout asks for the tick that mounts the cells"
        );
        world.run_system_once(reconcile_for_blocks).unwrap();
        assert_eq!(kids(&world, block).len(), 20);
        assert_eq!(reported(&mut world), vec![(0, 20)]);
    }

    #[test]
    fn a_border_is_not_room_for_cells() {
        let (mut world, _, block) = grid(50, 400.0);
        world.get_mut::<Style>(block).unwrap().border = Edges {
            left: 30.0,
            right: 30.0,
            ..Edges::default()
        };
        world.get_mut::<ForMarker>(block).unwrap().grid = None;
        world.run_system_once(reconcile_for_blocks).unwrap();
        assert_eq!(
            world.get::<ForMarker>(block).unwrap().grid.unwrap().columns,
            3
        );
    }

    #[test]
    fn a_list_reports_its_range_and_keeps_its_row_slots() {
        let (mut world, _, block) = grid(5000, 400.0);
        world.get_mut::<ForMarker>(block).unwrap().cell_width = None;
        reported(&mut world);
        world.run_system_once(reconcile_for_blocks).unwrap();
        // ceil(300 / 92) rows plus the list's 8-row buffer.
        assert_eq!(world.get::<ForMarker>(block).unwrap().range, 0..12);
        assert_eq!(slot(&world, block, 5), (0.0, 460.0, Length::Percent(100.0)));
        assert_eq!(reported(&mut world), vec![(0, 12)]);
        assert_eq!(
            world.get::<Style>(block).unwrap().height,
            Length::Px(5000.0 * ROW_H)
        );
    }
}

#[cfg(test)]
mod keyed_for_tests {
    //! A `<for>` matches its rows to the array by key: a row whose key
    //! stays keeps its entities, wherever in the array the key went, and
    //! only rows whose keys came or went mount or despawn.
    use super::*;
    use bevy_ecs::system::RunSystemOnce;
    use lumen_core::signals::{ArrayItem, ArraySignals};

    fn rows(keys: &[&str]) -> Vec<ArrayItem> {
        keys.iter()
            .map(|k| {
                let mut m = ArrayItem::default();
                m.insert("id".to_string(), k.to_string());
                m.insert("label".to_string(), format!("row {k}"));
                m
            })
            .collect()
    }

    /// A block over `keys` whose body is one label reading `text`.
    fn block(
        keys: &[&str],
        key_field: Option<&str>,
        virtualized: bool,
        text: &str,
    ) -> (World, Entity) {
        let mut world = World::new();
        let mut arrays = ArraySignals::default();
        arrays.set("rows", rows(keys));
        world.insert_resource(arrays);
        world.insert_resource(PropertyStore::default());
        let mut label = Element {
            tag: "label".to_string(),
            ..Element::default()
        };
        label.attrs.text = Some(text.to_string());
        let block = world
            .spawn((
                lumen_core::components::Style::default(),
                ForMarker {
                    array_name: "rows".into(),
                    body: vec![label],
                    key_field: key_field.map(str::to_string),
                    virtualized,
                    row_height: 20.0,
                    cell_width: None,
                    grid: None,
                    range: 0..0,
                    rows: Vec::new(),
                    cascaded_body: None,
                    row_items: Vec::new(),
                },
            ))
            .id();
        world.run_system_once(reconcile_for_blocks).unwrap();
        (world, block)
    }

    fn set(world: &mut World, keys: &[&str]) {
        world.resource_mut::<ArraySignals>().set("rows", rows(keys));
        world.run_system_once(reconcile_for_blocks).unwrap();
    }

    fn kids(world: &World, block: Entity) -> Vec<Entity> {
        world
            .get::<bevy_ecs::hierarchy::Children>(block)
            .map(|c| c.iter().collect())
            .unwrap_or_default()
    }

    fn texts(world: &World, block: Entity) -> Vec<String> {
        kids(world, block)
            .into_iter()
            .map(|e| {
                world
                    .get::<TextContent>(e)
                    .map(|t| t.0.clone())
                    .unwrap_or_default()
            })
            .collect()
    }

    fn top(world: &World, e: Entity) -> f32 {
        world
            .get::<lumen_core::components::Style>(e)
            .expect("a style")
            .inset
            .top
    }

    #[test]
    fn a_key_changing_mid_list_rebuilds_only_its_row() {
        for virtualized in [false, true] {
            let (mut world, block) = block(
                &["a", "b", "c", "d", "e"],
                Some("id"),
                virtualized,
                "{label}",
            );
            let before = kids(&world, block);
            set(&mut world, &["a", "b", "x", "d", "e"]);
            let after = kids(&world, block);
            assert_eq!(
                texts(&world, block),
                ["row a", "row b", "row x", "row d", "row e"]
            );
            for i in [0, 1, 3, 4] {
                assert_eq!(
                    after[i], before[i],
                    "row {i} keeps its entity (virtualized: {virtualized})"
                );
            }
            assert_ne!(after[2], before[2]);
            assert!(
                world.get_entity(before[2]).is_err(),
                "the row whose key went despawns"
            );
        }
    }

    #[test]
    fn appending_keeps_every_row() {
        for virtualized in [false, true] {
            let (mut world, block) = block(&["a", "b"], Some("id"), virtualized, "{label}");
            let before = kids(&world, block);
            set(&mut world, &["a", "b", "c"]);
            let after = kids(&world, block);
            assert_eq!(after[..2], before[..]);
            assert_eq!(texts(&world, block), ["row a", "row b", "row c"]);
        }
    }

    #[test]
    fn removing_a_middle_row_keeps_the_rest_and_moves_them_up() {
        for virtualized in [false, true] {
            let (mut world, block) = block(
                &["a", "b", "c", "d"],
                Some("id"),
                virtualized,
                "{label} #{$index}",
            );
            let before = kids(&world, block);
            set(&mut world, &["a", "c", "d"]);
            let after = kids(&world, block);
            assert_eq!(after, [before[0], before[2], before[3]]);
            assert!(world.get_entity(before[1]).is_err());
            // The moved rows show their new index, and a virtualized row
            // takes the slot it gives.
            assert_eq!(texts(&world, block), ["row a #0", "row c #1", "row d #2"]);
            if virtualized {
                assert_eq!(top(&world, after[1]), 20.0);
                assert_eq!(top(&world, after[2]), 40.0);
            }
        }
    }

    #[test]
    fn inserting_a_middle_row_keeps_the_rest() {
        for virtualized in [false, true] {
            let (mut world, block) = block(&["a", "b", "c"], Some("id"), virtualized, "{label}");
            let before = kids(&world, block);
            set(&mut world, &["a", "n", "b", "c"]);
            let after = kids(&world, block);
            assert_eq!([after[0], after[2], after[3]], before[..]);
            assert_eq!(texts(&world, block), ["row a", "row n", "row b", "row c"]);
            if virtualized {
                assert_eq!(top(&world, after[1]), 20.0);
                assert_eq!(top(&world, after[3]), 60.0);
            }
        }
    }

    #[test]
    fn a_reorder_moves_the_rows_it_has() {
        for virtualized in [false, true] {
            let (mut world, block) = block(&["a", "b", "c"], Some("id"), virtualized, "{label}");
            let before = kids(&world, block);
            set(&mut world, &["c", "a", "b"]);
            assert_eq!(kids(&world, block), [before[2], before[0], before[1]]);
            assert_eq!(texts(&world, block), ["row c", "row a", "row b"]);
            if virtualized {
                assert_eq!(top(&world, before[2]), 0.0);
                assert_eq!(top(&world, before[1]), 40.0);
            }
        }
    }

    #[test]
    fn a_repeated_key_matches_its_rows_in_order() {
        let (mut world, block) = block(&["a", "a", "b"], Some("id"), false, "{label}");
        let before = kids(&world, block);
        set(&mut world, &["b", "a", "a"]);
        assert_eq!(kids(&world, block), [before[2], before[0], before[1]]);
    }

    #[test]
    fn without_a_key_a_row_is_its_position() {
        let (mut world, block) = block(&["a", "b", "c"], None, false, "{label}");
        let before = kids(&world, block);
        set(&mut world, &["c", "a", "b"]);
        assert_eq!(
            kids(&world, block),
            before,
            "rows follow their records in place"
        );
        assert_eq!(texts(&world, block), ["row c", "row a", "row b"]);
    }
}
