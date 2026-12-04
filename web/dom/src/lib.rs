//! The browser as a Lumen render backend.
//!
//! A Lumen app running in a page is the same app: the same world, the same
//! spawner, the same reconcilers. What changes is where the result goes.
//! Instead of a scene of rects handed to a rasteriser, each entity is bound
//! to a real element, and the page's own CSS engine lays it out and paints
//! it.
//!
//! The document is already there when this starts. `lumenc web` prerendered
//! it from the same IR the runtime loads, so the first thing that happens is
//! not a build but an adoption: the walk finds the element that carries each
//! node's path and binds the entity to it, writing nothing. An element the
//! walk cannot find is built from the entity instead. That second path is not
//! a fallback bolted on the side; it is what mounts a `<for>` row, an `<if>`
//! branch the reconciler just turned on, and every node of a page that was
//! emitted without a prerender at all.
//!
//! Events run the other way and stay in Lumen's hands. The browser is the
//! event source: one delegated listener per type turns a DOM event into the
//! typed message the desktop input pipeline would have produced, and
//! everything downstream (the widget primitives, the script event driver)
//! runs unchanged.

#![warn(missing_docs)]

mod events;
mod foreign;
mod head;
mod navigation;
mod nodes;
mod pointer;
mod project;
mod split;

use bevy_ecs::prelude::*;
use lumen_core::prelude::{App, Plugin, TickStage};
use lumen_core::property_store::PropertyStore;
use lumen_html::contract::NavigationMode;
use lumen_scene::routing::HostFollowsLinks;
use web_sys::Element;

pub use foreign::{ForeignElements, ForeignHooks, ForeignTag};
pub use navigation::{DocumentLoader, Routes};
pub use nodes::{HydrationReport, NodeTable};

/// Install the browser backend on an app whose scene has already been
/// spawned.
///
/// The elements the page's add-ons answer for go into the world before it,
/// as a [`ForeignElements`] non-send resource; without one, every tag is one
/// the backend builds itself.
///
/// `root` is the element the app lives in, which is the one the emitter gave
/// the page-root node path; a page that was emitted without a prerender
/// passes the container the app should fill. `root_entity` is what
/// [`lumen_scene::spawn::SpawnIntoWorld::spawn_into`] returned.
///
/// The plugin carries the two of them because a backend binds one scene to
/// one place in one document; there is nothing to look up and nothing to
/// guess.
pub struct WebDomPlugin {
    /// The element the app's root node is, or is built into.
    pub root: Element,
    /// The entity the app's root node was spawned as.
    pub root_entity: Entity,
    /// What the site's addresses look like. Every `<a href>` the backend
    /// mounts is written with the address from here, so a link the emitter
    /// never wrote points where the emitter would have pointed it.
    pub routes: Routes,
    /// How the app moves between pages in this document.
    pub navigation: Navigation,
}

/// How an app in a browser moves between pages.
///
/// `[web] navigation` names the first two. The third is what a document
/// with no page set to swap in runs as, whatever the key says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Navigation {
    /// `navigation = "soft"`: the app keeps running across a link, so the
    /// page it swaps to goes in the address bar and the browser's own back
    /// and forward buttons step the site.
    Soft,
    /// `navigation = "hard"`: every page is a document of its own. A
    /// navigation the app raises loads the target document, the same as
    /// following a link, and the address bar is the browser's.
    Hard,
    /// A single-file app, whose document carries no other page. A
    /// navigation resolves against the one page and swaps it in place,
    /// leaving the rest of the path on `route.segment`; links and the
    /// address bar are the browser's.
    InPlace,
}

impl From<NavigationMode> for Navigation {
    fn from(mode: NavigationMode) -> Self {
        match mode {
            NavigationMode::Soft => Navigation::Soft,
            NavigationMode::Hard => Navigation::Hard,
        }
    }
}

impl Plugin for WebDomPlugin {
    fn build(self, app: &mut App) {
        // Soft navigation puts the page the app swapped to in the address
        // bar, so a reload or a copied link lands on the page shown, and the
        // browser's back and forward buttons step the site. Hard navigation
        // loads the page's document instead of swapping it in. Either is
        // ordered ahead of the resolver: it reads the same request, and back
        // and forward are the browser's to answer rather than the in-memory
        // stack's. In place leaves the request to the resolver alone.
        app.world.insert_resource(self.routes);
        match self.navigation {
            Navigation::Soft => {
                app.add_systems(
                    TickStage::Systems,
                    navigation::sync_history.before(lumen_scene::routing::apply_navigation),
                );
            }
            Navigation::Hard => {
                app.world.init_resource::<DocumentLoader>();
                // The browser follows a link click itself, so the router
                // raises no navigation from the same click.
                app.world.insert_resource(HostFollowsLinks);
                app.add_systems(
                    TickStage::Systems,
                    navigation::load_document.before(lumen_scene::routing::apply_navigation),
                );
            }
            Navigation::InPlace => {}
        }
        // The head follows the page the app is showing, whichever way it got
        // there: a soft swap, or an in-place one in a single-file app. Under
        // hard navigation the resolver never settles on another page, because
        // the next document is what shows it, so the head is written once
        // for the page this document opened on. After the resolver, which is
        // what settles it.
        app.add_systems(
            TickStage::Systems,
            head::sync_head.after(lumen_scene::routing::apply_navigation),
        );
        // A field the visitor edits raises the edit message a desktop field
        // raises, which is what a script's `input` handler runs off.
        bevy_ecs::message::MessageRegistry::register_message::<
            lumen_core::text_events::TextEditApplied,
        >(&mut app.world);
        // The animation events the browser raises reach a script as the
        // custom events the desktop raises.
        if !app
            .world
            .contains_resource::<bevy_ecs::message::Messages<lumen_script::CustomEvent>>()
        {
            bevy_ecs::message::MessageRegistry::register_message::<lumen_script::CustomEvent>(
                &mut app.world,
            );
        }
        let mut table = NodeTable::adopting(self.root, self.root_entity);
        // The plugin goes in once the page's tree is spawned and before the
        // first tick, so what the world holds now is the tree the page was
        // rendered from; whatever a script builds later is the app's own.
        table.spawned_with_page(app.world.query::<Entity>().iter(&app.world));
        app.world.insert_non_send(table);
        // A dialog the browser dismisses writes the signal it hangs off, so
        // the store has to be there before the first event is drained.
        app.world.init_resource::<PropertyStore>();
        // The browser runs an in-app drag; the page keeps the session the
        // desktop's drag plugin keeps and queues the same DOM events.
        app.world.init_resource::<lumen_os_dnd::ActiveDrag>();
        app.world.init_resource::<lumen_script::PendingDomEvents>();
        lumen_script::register_dom_event_messages(&mut app.world);

        // Reading the browser comes first, so a click this frame is a message
        // the app's own systems see this frame. After the message-buffer
        // cycle, which takes exclusive world access to retire every
        // registered message type: an executor is free to run two
        // conflicting unordered systems in either order, and writing before
        // the cycle puts this tick's clicks and keys in the buffer it is
        // about to throw away.
        app.add_systems(
            TickStage::Input,
            (
                events::drain_dom_events,
                events::drain_dismissed_dialogs,
                events::drain_animation_events,
                pointer::drain_pointer_events,
            )
                .after(bevy_ecs::message::message_update_system)
                .before(lumen_scene::spawn::close_dialogs_on_escape),
        );
        // A `<split>`'s panes, read off the browser's boxes once this tick's
        // presses and keys are in, so a gutter that starts to move starts
        // from the page as it is.
        app.add_systems(
            TickStage::Input,
            split::measure_splits_from_dom
                .after(events::drain_dom_events)
                .after(pointer::drain_pointer_events)
                .run_if(any_with_component::<lumen_primitives::Split>),
        );
        // Projecting it comes last, after every system that could have
        // changed what the page should show.
        app.add_systems(
            TickStage::A11ySync,
            (
                nodes::bind_new_nodes,
                events::publish_drag,
                nodes::release_dead_nodes,
                project::project_text,
                project::project_classes,
                nodes::hold_leaving_while_animating,
                project::project_attributes,
                project::project_inline_style,
                split::project_split_basis,
                project::project_visibility,
                project::project_control_state,
                project::project_focus,
                pointer::project_pointer_capture,
            )
                .chain(),
        );
    }
}

/// Start listening for the DOM events that drive the app.
///
/// Separate from the plugin because the listeners outlive the call that
/// installed them and the world does not own them: they are handed to the
/// browser, and they push onto a queue the app drains each tick.
///
/// `routes` is `[web] navigation = "soft"`: with `Some`, a click on a
/// same-page `<a href>` this crate spawned is kept from reaching the
/// browser's own navigation so the in-app router swaps the page in place,
/// and a `popstate` from the browser's back or forward button opens the page
/// the new address names. The click half belongs here rather than in
/// [`WebDomPlugin`] because only a listener has a browser event still in
/// hand to prevent. With `None` the browser follows every link click
/// itself.
///
/// The keys are the one set that listens on the document rather than on
/// `root`: a key pressed while focus sits outside the app never passes the
/// root at all.
///
/// # Errors
///
/// The browser refused a listener.
pub fn listen(root: &Element, routes: Option<&Routes>) -> Result<(), wasm_bindgen::JsValue> {
    events::listen(root, routes)
}

pub use events::set_run_now;
