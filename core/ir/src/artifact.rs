//! AOT compiled-app artifact - the on-disk product of `lumenc build`.
//!
//! Today `lumenc run` parses `main.lmn` + `main.css` from source on every
//! launch. The AOT model resolves that work **once** at build time and bakes
//! the result - a fully cascaded [`LayoutIR`] plus the combined script
//! source - into a compact binary blob the runtime deserializes directly,
//! with the markup parser removed from the shipped binary (see the
//! `runtime-parse` cargo feature).
//!
//! This mirrors how other toolkits ship compiled UI:
//!
//! - **Qt** precompiles `.qml` into bytecode via `qmlcachegen` / the QML disk
//!   cache and bakes it into the binary, so the QML *parser* need not run (or
//!   even ship) at launch. This module is the direct analogue: the artifact
//!   is Lumen's "QML cache".
//! - **Slint** compiles `.slint` to Rust at build time. We keep Lumen's model
//!   data-driven rather than codegen (an artifact, not generated Rust) so the
//!   same runtime consumes it - but the "resolve markup once at build time"
//!   principle is identical.
//!
//! Where these conflict with Lumen philosophy, philosophy wins: the artifact
//! carries the *design-token-reachable* cascaded stylesheet
//! ([`LayoutIR::combined_stylesheet`]) verbatim, so colors/metrics stay
//! CSS-reachable at runtime (the `<for>` reconciler re-applies it) - the AOT
//! step resolves the cascade, it does not freeze visuals into hardcoded
//! values.
//!
//! ## Container layout
//!
//! ```text
//! magic  : 4 bytes  b"LMNA"   (Lumen Markup Native Artifact)
//! version: 2 bytes  u16 LE    (FORMAT_VERSION)
//! body   : bincode(CompiledApp)
//! ```
//!
//! bincode is used over RON/JSON because the artifact is shipped/embedded and
//! binary size is the priority: bincode stores no field names or schema, so a
//! cascaded stylesheet with hundreds of declarations costs a fraction of its
//! textual form. The magic + version prefix lets the loader reject a stale or
//! foreign file cleanly instead of failing deep inside the decoder.

use crate::fragment::FragmentTable;
use crate::layout_ir::LayoutIR;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Upper bound on the decoded bincode body, in bytes. The trust model is
/// "built by our own `lumenc`", so this is cheap hardening rather than a
/// security boundary: it stops a truncated/corrupt length prefix from making
/// the decoder pre-allocate an absurd buffer. 512 MiB is far above any real
/// compiled app.
const MAX_ARTIFACT_BODY: u64 = 512 * 1024 * 1024;

/// Container magic - "Lumen Markup Native Artifact".
pub const MAGIC: [u8; 4] = *b"LMNA";

/// Container format version. Bump on any incompatible change to
/// [`CompiledApp`] or the framing. The loader refuses mismatches so a
/// runtime never mis-decodes an artifact built by a different toolchain.
///
/// `2`: the skin-tokens CSS batch adds a run of new fields to
/// [`crate::layout_ir::Attributes`] (`knob-inset`, `thumb-size`,
/// `popup-gap`, `progress-chunk`, `disabled-opacity`, `caret-width`,
/// `caret-blink`, `password-character`, `line-height`, and the
/// `scrollbar-*` geometry/timing/paint properties), changing the
/// bincode wire shape.
///
/// `3`: the `translatable="<key>"` attribute adds a field to
/// [`crate::layout_ir::Attributes`].
///
/// `4`: [`CompiledApp::scripts`] records which engine runs each part of the
/// app's script, so an app that ships more than one language keeps running
/// under one host per language after compilation, and
/// [`CompiledApp::pages`] carries a multi-page app's page set so navigation
/// works without the page files on disk.
///
/// `5`: the web target's three additions and the fragment table, which land
/// together because one bump costs the same as four.
/// [`crate::layout_ir::Attributes`] gains `markup_styles`, the styling
/// attributes an element was given in markup, so a surface where CSS outranks
/// markup can replay them and keep Lumen's precedence; `widget`, the authored
/// widget an element desugared from, so an emitter can write the semantic
/// form back; and `alt`, an image's own alternative text. [`CompiledScript`]
/// gains `bytecode`, the compiled `.cdlb` image of a candela program, so a
/// runtime without the compiler can run it. [`CompiledApp::fragments`]
/// carries the app's declared fragments, and [`crate::layout_ir::Element`]
/// gains the fragment-use slot that names one, so a shipped app instantiates
/// a fragment without the declaring source.
///
/// `6`: [`crate::fragment::Fragment`] gains `components`, the candela function
/// names that reach a fragment, so a `.lmn` file can write a component as a
/// tag.
///
/// `7`: [`crate::fragment::FragmentComponent`] gains `params`, and a use site
/// the build cannot stand in for stays in the tree as the marker a runtime
/// call fills, so a component that works a value out is usable from markup.
///
/// `8`: the `format="<spec>"` attribute adds a field to
/// [`crate::layout_ir::Attributes`], so an element's text can be rendered
/// for the app's locale.
///
/// `9`: [`crate::layout_ir::TooltipSpec`] gains `translatable`, so a
/// `<tooltip>` names its own catalogue key and a popup body reads in the
/// app's language rather than the one it was written in.
///
/// `10`: [`crate::css::Stylesheet`] gains `at_rules`, the at-rules the
/// cascade does not implement, so a `@keyframes` block an app wrote reaches
/// the web target instead of being dropped at parse time.
///
/// `11`: [`CompiledApp::i18n`] carries the app's translation catalogues and
/// the fallback chain, so an app, and a server rendering one, reads in every
/// language it ships with no `locale/` directory beside it.
///
/// `12`: [`CompiledApp::addons`] carries the browser add-ons the app depends
/// on, their functions and their elements, so every target that runs the
/// program binds the same names.
///
/// `13`: [`crate::layout_ir::BgSpec`] gains `Image` and
/// [`crate::layout_ir::Attributes`] gains `bg_fit`, so `bg` can name an
/// image and say how it fills the box.
///
/// `14`: [`CompiledApp::unlinked`] lists the optional subsystems the engine
/// shipped beside the app was linked without, so a script calling one of
/// their builtins is told why nothing happens.
///
/// `15`: [`CompiledScript`] gains `module`, the runtime module that runs the
/// program, and a program compiled to bytecode carries no source; the
/// flattened `script_source` field is gone.
///
/// `16`: [`CompiledScript`] gains `source_map`, and
/// [`crate::layout_ir::LayoutIR`] gains `script_map`, so an error in a program
/// shipped as source names the script file and line the author wrote rather
/// than the markup file.
///
/// `17`: a tag's defaults (a `<column>`'s direction, an `<overlay>`'s
/// placement) are user-agent rules in the combined stylesheet rather than
/// values the parser writes into [`crate::layout_ir::Attributes`], and the
/// parts a widget expands into carry their geometry in `markup_styles`. A
/// restyle rebuilds an element from those, so an artifact written before
/// would lose its tags' defaults the first time it restyled.
///
/// `18`: [`crate::layout_ir::Attributes`] gains `widget_attributes`, the
/// attributes an element with a registered custom tag was written with, so
/// the widget registered for the tag is handed them when the tree spawns.
///
/// `19`: [`crate::layout_ir::Attributes`] gains `image_rendering` and
/// `cursor`, so CSS `image-rendering` picks how an element's images are
/// sampled and CSS `cursor` picks the pointer over it.
///
/// `20`: [`crate::layout_ir::Attributes`] gains `input_type`, the `type` an
/// `<input>` that holds something other than text was written with, and
/// `alpha`, whether a color field picks alpha too; and `mask_image`,
/// `mask_size`, `mask_repeat` and `mask_position`, an element's CSS mask.
///
/// `21`: [`crate::layout_ir::Attributes`] gains `pointer_events`, an
/// element's CSS `pointer-events`; and `tab` and `active_signal`, which
/// replace `tab_strip` now that a `<tabs>` keeps its `<tab>` elements.
/// [`crate::layout_ir::WidgetPart`] gains the tab strip and its buttons, and
/// [`crate::layout_ir::WidgetRole`] loses `Tabs`.
///
/// `22`: a `<menu>` keeps its `menu`, `menuitem` and `separator` elements:
/// [`crate::layout_ir::Attributes`] loses `menu_item` and gains `shortcut`,
/// a menu item's accelerator, and [`crate::layout_ir::IfModeSpec`] gains
/// `Mounted`.
///
/// `23`: [`crate::css::CompoundSelector`] gains `pseudo_element`, the
/// `::placeholder` a selector can end in, and
/// [`crate::layout_ir::Attributes`] gains `placeholder_style`, what the
/// `::placeholder` rules matching an element set.
///
/// `24`: [`crate::layout_ir::Attributes`] gains `transform`, `translate`,
/// `rotate`, `scale` and `transform-origin`, an element's CSS transform;
/// `animation` and `state_animations`, its `animation-*` declarations; and
/// `important`, the properties an `!important` declaration set.
/// [`crate::layout_ir::EasingIr`] names its curves as CSS defines them and
/// gains `steps()` and `linear()`, and
/// [`crate::layout_ir::TransitionPropertyIr`] gains the paint properties
/// beyond the first four, and [`crate::css::MediaFeature`] gains
/// `StartingStyle`, which marks the rules inside `@starting-style`.
///
/// `25`: [`crate::layout_ir::Attributes`] loses `popup_panel` and gains
/// `popover`, `popover_target`, `anchor`, `popover_open`, `position_area`
/// and `position_try`: any element can be a popover, placed against an
/// anchor in the top layer. It also gains `cell_width`, the cell width that
/// lays a virtualized `<for>` out as a grid, and `drag_type`, the MIME kind a
/// `drag-payload` is published under. [`crate::layout_ir::MenuEntrySpec::Item`]
/// gains `command`, the command a menu bar item runs.
///
/// `26`: [`crate::layout_ir::Attributes`] gains `zoom`, an element's CSS
/// `zoom`, and [`crate::layout_ir::TransitionPropertyIr`] gains `Zoom`.
///
/// `27`: [`crate::layout_ir::Attributes`] gains `inline_style`, the
/// declarations of an element's `style` attribute, and its typography role
/// moves from `style` to `type-role` (`style_role` becomes `type_role`).
///
/// A second consumer rides this constant: compiler plugins (`lumenc-plugin`)
/// bake it into their descriptor and exchange bincode [`LayoutIR`] payloads
/// with the loader, so a bump obsoletes every built plugin until it is
/// rebuilt against the new tag.
pub const FORMAT_VERSION: u16 = 27;

/// The navigable page set of a compiled multi-page app.
///
/// The tree in [`CompiledApp::ir`] already holds every page, each behind the
/// gate that mounts it while it is the active one, exactly as a from-source
/// load assembles it. What a compiled app still needs is the routing data:
/// which page names exist, and which one is home. The run path reads that from
/// here rather than by looking for `.lmn` files, which a shipped app does not
/// carry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledPages {
    /// Home page key: the page that mounts before any navigation happens, and
    /// the fallback for a path matching no page.
    pub entry: String,
    /// Every navigable page key, longest first, which is the order path
    /// resolution walks them in.
    pub keys: Vec<String>,
}

/// The app's translations, as baked at build time.
///
/// Each catalogue is the Fluent source of one `locale/<tag>.ftl` file, kept as
/// text: which locale an app runs in is decided when it runs, and every
/// target parses a catalogue through the same function. The compiler parses
/// each one before writing it here, so a catalogue that is not Fluent fails
/// the build rather than the app. A loose file on disk
/// wins over the copy here, so a translator still edits the file beside an
/// app and sees the change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledI18n {
    /// Each locale's catalogue: its BCP-47 tag, and the Fluent source.
    /// Ordered by tag, so the same catalogues write the same bytes.
    pub catalogues: Vec<(String, String)>,
    /// The chain a key missing from the active catalogue falls through, as
    /// `[app] fallback_locale` names it. Empty when the app names none, which
    /// takes the default chain.
    pub fallback: Vec<String>,
}

impl CompiledI18n {
    /// True when the app carries no catalogue.
    pub fn is_empty(&self) -> bool {
        self.catalogues.is_empty()
    }
}

/// One language's whole program, as baked at build time.
///
/// A script file belongs to the language its extension names, so an app that
/// mixes languages compiles to one entry per language. The language is stored
/// by name, the one its host module registers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledScript {
    /// The language's name.
    pub engine: String,
    /// The runtime module that runs the program: the host a shipped app
    /// loads for it. Empty when the build knew of none.
    pub module: String,
    /// Every source file the language owns, concatenated in source order.
    /// Empty for a program compiled to [`Self::bytecode`], which a shipped app
    /// runs without its source.
    pub source: String,
    /// The program compiled ahead of time, for a language that has a bytecode
    /// form; `None` for one that runs from [`Self::source`].
    pub bytecode: Option<Vec<u8>>,
    /// Where each piece of [`Self::source`] was read from. Empty for a program
    /// compiled to bytecode.
    pub source_map: crate::source_map::SourceMap,
}

/// The precompiled application: everything the runtime needs to spawn the UI
/// without touching the markup / CSS parser.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompiledApp {
    /// Fully-resolved layout IR: includes cascaded inline attributes plus the
    /// combined (skin + user) stylesheet on
    /// [`LayoutIR::combined_stylesheet`], with `<include>` / `@import`
    /// directives spliced away. A relative `<image src>` resolves against the
    /// directory the artifact is run with; an absolute one is used as written.
    pub ir: LayoutIR,
    /// The app's program split by the language that runs each part, sorted by
    /// language name. Empty when the app ships no script.
    pub scripts: Vec<CompiledScript>,
    /// The page set, for an app with more than one page. `None` for a
    /// single-page app, which needs no routing at all.
    pub pages: Option<CompiledPages>,
    /// Every fragment the app declares, from markup `<template>` elements
    /// and from `lmn!` blocks alike. The tree in [`Self::ir`] names them at
    /// its use sites, so the table travels with it. Empty for an app that
    /// declares none.
    pub fragments: FragmentTable,
    /// The app's translation catalogues and fallback chain. Empty for an app
    /// with no `locale/` directory.
    pub i18n: CompiledI18n,
    /// What the web halves of the modules the app depends on for the target
    /// it was compiled for declare, in the order its dependencies sort: the
    /// functions its program was compiled against. A page binds them to the
    /// modules it loads, and a build-time render or a server to a body that
    /// says they run only in a browser. A desktop run reads none of it: the
    /// module libraries it loads register the same functions. Empty for an
    /// app that declares none.
    pub addons: Vec<crate::addon::Addon>,
    /// The optional subsystems the engine packaged with this app was linked
    /// without, each with the builtin names that reach it. `lumenc package`
    /// fills it when it relinks the engine for the app; every other build
    /// leaves it empty. The names are opaque here: the runtime warns once
    /// when a script calls a builtin one of them names, and reads nothing
    /// else into them.
    pub unlinked: Vec<UnlinkedCapability>,
}

/// One optional subsystem an app's engine was linked without.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlinkedCapability {
    /// The name the app's `[capabilities]` table keys it by.
    pub name: String,
    /// The text a call to one of its builtins contains, the same markers the
    /// package step scanned the sources for. One ending in `(` names the
    /// builtin itself; one without names every builtin it is part of.
    pub markers: Vec<String>,
}

/// Errors from (de)serializing or reading/writing an artifact.
#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    /// I/O failure reading or writing the artifact file.
    #[error("artifact io {0}: {1}")]
    Io(std::path::PathBuf, std::io::Error),
    /// The file is too short to contain the container header.
    #[error("artifact too small ({0} bytes) - not a Lumen artifact")]
    TooSmall(usize),
    /// The 4-byte magic did not match [`MAGIC`].
    #[error("bad artifact magic - not a Lumen artifact")]
    BadMagic,
    /// The container version is not one this runtime understands.
    #[error("unsupported artifact version {found} (this build reads {expected})")]
    Version {
        /// Version read from the file.
        found: u16,
        /// Version this build supports ([`FORMAT_VERSION`]).
        expected: u16,
    },
    /// The bincode body failed to decode.
    #[error("artifact decode: {0}")]
    Decode(String),
    /// The [`CompiledApp`] failed to encode.
    #[error("artifact encode: {0}")]
    Encode(String),
}

/// Serialize a [`CompiledApp`] into the framed container bytes.
pub fn serialize(app: &CompiledApp) -> Result<Vec<u8>, ArtifactError> {
    let body = bincode::serialize(app).map_err(|e| ArtifactError::Encode(e.to_string()))?;
    let mut out = Vec::with_capacity(body.len() + MAGIC.len() + 2);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Deserialize framed container bytes back into a [`CompiledApp`], validating
/// the magic and version first.
pub fn deserialize(bytes: &[u8]) -> Result<CompiledApp, ArtifactError> {
    const HEADER: usize = 4 + 2;
    if bytes.len() < HEADER {
        return Err(ArtifactError::TooSmall(bytes.len()));
    }
    if bytes[0..4] != MAGIC {
        return Err(ArtifactError::BadMagic);
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != FORMAT_VERSION {
        return Err(ArtifactError::Version {
            found: version,
            expected: FORMAT_VERSION,
        });
    }
    // Match the wire format of `bincode::serialize` (fixint, little-endian,
    // reject-trailing) exactly - `DefaultOptions` alone defaults to *varint*,
    // which would mis-decode - while adding a size limit so a bad length
    // prefix can't trigger an enormous pre-allocation.
    use bincode::Options;
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_ARTIFACT_BODY)
        .deserialize(&bytes[HEADER..])
        .map_err(|e| ArtifactError::Decode(e.to_string()))
}

/// Write an artifact to `path`.
pub fn write(path: &Path, app: &CompiledApp) -> Result<(), ArtifactError> {
    let bytes = serialize(app)?;
    std::fs::write(path, bytes).map_err(|e| ArtifactError::Io(path.to_path_buf(), e))
}

/// Read and decode an artifact from `path`.
pub fn read(path: &Path) -> Result<CompiledApp, ArtifactError> {
    let bytes = std::fs::read(path).map_err(|e| ArtifactError::Io(path.to_path_buf(), e))?;
    deserialize(&bytes)
}

/// Decode an artifact from an in-memory byte slice: the byte-slice
/// counterpart of [`read`]. Used by the link-not-embed launcher path, where
/// the compiler produces LMNA bytes in-process and hands them across the
/// C-ABI (`lumen_app_new_from_lmna`) instead of writing a file. Thin alias
/// over [`deserialize`]; validates magic + version identically.
pub fn read_bytes(bytes: &[u8]) -> Result<CompiledApp, ArtifactError> {
    deserialize(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fragment::{Fragment, FragmentKind, FragmentOrigin, FragmentParam};
    use crate::layout_ir::{Attributes, Element, FragmentUse, InterpolationSlot};

    fn fragments() -> FragmentTable {
        let mut table = FragmentTable::new();
        table
            .insert(Fragment {
                key: "card".to_string(),
                params: vec![
                    FragmentParam {
                        name: "title".to_string(),
                        default: None,
                    },
                    FragmentParam {
                        name: "tone".to_string(),
                        default: Some("plain".to_string()),
                    },
                ],
                body: vec![Element {
                    tag: "label".to_string(),
                    attrs: Box::new(Attributes {
                        text: Some("{title}".to_string()),
                        ..Attributes::default()
                    }),
                    interpolations: vec![InterpolationSlot::Arg("title".to_string())],
                    ..Element::default()
                }],
                origins: vec![
                    FragmentOrigin {
                        file: "main.lmn".to_string(),
                        line: 12,
                        col: 3,
                    },
                    FragmentOrigin {
                        file: "parts.lmn".to_string(),
                        line: 4,
                        col: 1,
                    },
                ],
                kind: FragmentKind::Template,
                components: Vec::new(),
            })
            .expect("card is the first declaration");
        table
            .insert(Fragment {
                key: "badge".to_string(),
                params: Vec::new(),
                body: vec![Element {
                    tag: "tile".to_string(),
                    ..Element::default()
                }],
                origins: vec![FragmentOrigin {
                    file: "app.cdl".to_string(),
                    line: 30,
                    col: 9,
                }],
                kind: FragmentKind::Markup,
                components: vec![crate::fragment::FragmentComponent {
                    name: "Badge".to_string(),
                    params: vec!["tone".to_string()],
                    inlinable: true,
                }],
            })
            .expect("badge takes its own key");
        table
    }

    fn sample() -> CompiledApp {
        let mut ir = LayoutIR::default();
        ir.root.tag = "root".to_string();
        ir.root.children = vec![Element {
            tag: "card".to_string(),
            frag_use: Some(Box::new(FragmentUse {
                key: "card".to_string(),
                args: vec![("title".to_string(), "Inbox".to_string())],
                slot_children: true,
            })),
            ..Element::default()
        }];
        CompiledApp {
            ir,
            scripts: vec![
                CompiledScript {
                    engine: "toy".to_string(),
                    module: "toy-host".to_string(),
                    source: "let x = 1;".to_string(),
                    bytecode: None,
                    source_map: Default::default(),
                },
                CompiledScript {
                    engine: "candela".to_string(),
                    module: "lumen-candela".to_string(),
                    source: String::new(),
                    bytecode: Some(vec![0xCD, 0x1B, 0x00, 0xFF]),
                    source_map: Default::default(),
                },
            ],
            pages: Some(CompiledPages {
                entry: "index".to_string(),
                keys: vec!["settings".to_string(), "index".to_string()],
            }),
            fragments: fragments(),
            i18n: CompiledI18n {
                catalogues: vec![
                    ("de-DE".to_string(), "greeting = Hallo\n".to_string()),
                    ("en-US".to_string(), "greeting = Hello\n".to_string()),
                ],
                fallback: vec!["fr-FR".to_string()],
            },
            addons: vec![crate::addon::Addon {
                name: "echo".to_string(),
                namespace: "echo".to_string(),
                functions: vec![crate::addon::AddonFunction {
                    name: "later".to_string(),
                    params: vec![crate::addon::AddonParam {
                        name: "ms".to_string(),
                        ty: "int".to_string(),
                    }],
                    returns: "null".to_string(),
                    event: Some("on_echo".to_string()),
                    doc: String::new(),
                }],
                elements: vec![crate::addon::AddonElement {
                    tag: "echo-view".to_string(),
                    html: "div".to_string(),
                    void: false,
                    note: None,
                    not_inside: Vec::new(),
                }],
            }],
            unlinked: vec![UnlinkedCapability {
                name: "os-tray".to_string(),
                markers: vec!["tray_icon".to_string()],
            }],
        }
    }

    #[test]
    fn round_trip_bytes() {
        let app = sample();
        let bytes = serialize(&app).expect("serialize");
        assert_eq!(&bytes[0..4], &MAGIC);
        let back = deserialize(&bytes).expect("deserialize");
        assert_eq!(back.scripts.len(), 2);
        assert_eq!(back.scripts[0].engine, "toy");
        assert_eq!(back.scripts[0].module, "toy-host");
        assert_eq!(back.scripts[0].source, "let x = 1;");
        assert_eq!(back.scripts[0].bytecode, None);
        assert_eq!(back.scripts[1].module, "lumen-candela");
        assert_eq!(
            back.scripts[1].bytecode.as_deref(),
            Some([0xCD, 0x1B, 0x00, 0xFF].as_slice()),
            "a compiled candela image survives the round trip byte for byte"
        );
        let pages = back.pages.expect("the page set round-trips");
        assert_eq!(pages.entry, "index");
        assert_eq!(pages.keys.len(), 2);
        assert_eq!(back.i18n, app.i18n);
        assert_eq!(back.addons, app.addons);
        assert_eq!(
            back.unlinked, app.unlinked,
            "the subsystems the engine was linked without travel with the app"
        );
    }

    #[test]
    fn fragments_round_trip() {
        let bytes = serialize(&sample()).expect("serialize");
        let back = deserialize(&bytes).expect("deserialize");

        assert_eq!(back.fragments.len(), 2);
        let card = back.fragments.get("card").expect("card survives the codec");
        assert_eq!(card.kind, FragmentKind::Template);
        assert_eq!(card.params.len(), 2);
        assert_eq!(card.params[1].default.as_deref(), Some("plain"));
        assert_eq!(card.origins.len(), 2);
        assert_eq!(card.origins[1].file, "parts.lmn");
        assert_eq!(
            card.body[0].interpolations,
            vec![InterpolationSlot::Arg("title".to_string())]
        );

        let badge = back.fragments.get("badge").expect("badge survives too");
        assert_eq!(badge.kind, FragmentKind::Markup);
        assert!(badge.params.is_empty());
        // The component name travels too, so a use site that wrote the candela
        // function as a tag still resolves with no source in hand.
        assert_eq!(
            back.fragments.by_component("Badge").map(|(f, _)| &f.key),
            Some(&"badge".to_string())
        );

        let used = back.ir.root.children[0]
            .frag_use
            .as_ref()
            .expect("the use site survives");
        assert_eq!(used.key, "card");
        assert_eq!(used.args, vec![("title".to_string(), "Inbox".to_string())]);
        assert!(used.slot_children);
    }

    #[test]
    fn encoding_is_deterministic() {
        let first = serialize(&sample()).expect("serialize");
        let second = serialize(&sample()).expect("serialize again");
        assert_eq!(first, second);
    }

    #[test]
    fn rejects_the_previous_version() {
        let mut bytes = serialize(&sample()).expect("serialize");
        bytes[4..6].copy_from_slice(&4u16.to_le_bytes());
        assert!(matches!(
            deserialize(&bytes),
            Err(ArtifactError::Version {
                found: 4,
                expected: FORMAT_VERSION
            })
        ));
    }

    #[test]
    fn read_bytes_matches_deserialize() {
        let app = sample();
        let bytes = serialize(&app).expect("serialize");
        let back = read_bytes(&bytes).expect("read_bytes");
        assert_eq!(back.scripts[0].source, app.scripts[0].source);
    }

    #[test]
    fn rejects_foreign_bytes() {
        assert!(matches!(
            deserialize(b"not-an-artifact-blob"),
            Err(ArtifactError::BadMagic)
        ));
        assert!(matches!(
            deserialize(b"LM"),
            Err(ArtifactError::TooSmall(_))
        ));
    }

    #[test]
    fn rejects_bad_version() {
        let mut bytes = serialize(&sample()).expect("serialize");
        bytes[4] = 0xFF;
        bytes[5] = 0xFF;
        assert!(matches!(
            deserialize(&bytes),
            Err(ArtifactError::Version { .. })
        ));
    }
}
