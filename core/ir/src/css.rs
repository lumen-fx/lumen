//! CSS data model (AST) + Cascade-5 application, extracted from `lumenc`'s
//! `parse::css` front-end so the parser-free runtime and every other IR
//! consumer share the same cascade without pulling in the markup parser.
//!
//! The hand-rolled front-end (`parse_css` and its lexer) still lives in
//! `lumenc::parse::css` and produces the [`Stylesheet`] type defined here;
//! this crate owns the *data* + the code that *applies* it.
//!
//! ## Cascade ordering
//!
//! Per CSS Cascade-5 section 6.4: origin -> importance -> specificity -> source
//! order, and **later** rules win at equal weight (section 6.4.4). Within
//! [`apply_css`], HTML inline attrs (origin: inline) beat CSS attrs
//! (origin: user/UA) - preserving the long-standing rule that
//! `<tile width="50px"/>` overrides `.t { width: 100px }`. Inline
//! `!important` is not authorable; user `!important` lifts a CSS
//! declaration above its origin's normal block.

use crate::layout_ir::{
    Attributes, BgSpec, CursorSpec, DisplaySpec, EasingIr, Edges, Element, FlexAlign, FlexJustify,
    ImageRenderingSpec, LayoutIR, LengthSpec, LineHeightSpec, OverflowSpec, ParseError,
    PlaceholderStyle, PositionSpec, Rgba, ScrollAxisSpec, ScrollbarWidthSpec, ShadowSpec,
    TextAlignSpec, TextWrapSpec, TrackSizeSpec,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::layout_ir::{TransitionIr, TransitionPropertyIr};
use crate::values::{
    bad, parse_bg, parse_color, parse_edges, parse_f32, parse_font_weight, parse_i32,
    parse_inset_edges, parse_inset_term, parse_length,
};
use lumen_core::node::ElementState;
use std::borrow::Cow;
use std::rc::Rc;
// ---------------------------------------------------------------------------
// Public AST
// ---------------------------------------------------------------------------

/// Synthetic CSS source for the built-in [`lumen_core::palette::Palette`]
/// light/dark theme: a base `:root` block from `Palette::adwaita_light`
/// plus its differences wrapped in `@media (prefers-color-scheme: dark)`
/// from `Palette::adwaita_dark` - the same light-first-with-dark-override
/// shape every shipped skin file uses (`core/runtime/src/skins/*.css`).
///
/// Shared by both compile paths that build a combined stylesheet
/// (`lumen_runtime::run::loading::load_ir` and `lumenc::compile::compile_dir`)
/// so the two can never drift: each parses this once via its own front-end
/// and prepends the result to its cascade, at the lowest precedence -
/// beneath the always-on UA baseline, beneath any opted-in skin, and
/// beneath the app's own `main.css`. Sorted so the generated source (and
/// therefore `source_order`) is deterministic across runs.
///
/// This is a snapshot, not a live source: nothing re-runs the cascade when
/// a `Palette` value changes later. See [`lumen_core::palette`]'s module
/// doc comment for why (parity with the precompiled-artifact run path,
/// which ships with no CSS parser to re-run this against).
pub fn palette_root_css() -> String {
    use lumen_core::palette::Palette;
    let mut light: Vec<(String, String)> =
        Palette::adwaita_light().root_vars().into_iter().collect();
    light.sort();
    let mut dark: Vec<(String, String)> = Palette::adwaita_dark().root_vars().into_iter().collect();
    dark.sort();
    let mut out = String::from(":root {\n");
    for (name, value) in &light {
        out.push_str(&format!("  --{name}: {value};\n"));
    }
    out.push_str("}\n@media (prefers-color-scheme: dark) {\n  :root {\n");
    for (name, value) in &dark {
        out.push_str(&format!("    --{name}: {value};\n"));
    }
    out.push_str("  }\n}\n");
    out
}

/// An at-rule the cascade does not implement, kept as authored for a
/// consumer that does. The web target writes them back out; the desktop
/// runtime reads the fonts a `@font-face` names.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct AtRule {
    /// Lowercased, without the `@`: `keyframes`, `font-face`.
    pub name: String,
    /// Everything between the name and the `{`, trimmed: `spin`. Empty for
    /// an at-rule that takes no prelude, such as `@font-face`.
    pub prelude: String,
    /// Everything between the braces, verbatim.
    pub body: String,
    /// The `@media` block this was written inside, if any.
    pub media: Option<MediaQuery>,
    /// Byte offset of the first byte of [`Self::body`] in the source the
    /// parser was given, for a diagnostic about something inside the body.
    /// Not part of the compiled artifact.
    #[serde(skip)]
    pub at: usize,
}

/// At-rule names a [`Stylesheet`] carries verbatim instead of dropping.
/// Every other at-rule warns and is skipped.
///
/// A carried body is written in browser CSS and read by nothing here, so a
/// name belongs on this list only when Lumen reads no property inside it
/// differently from the way a browser does.
pub const CARRIED_AT_RULES: &[&str] = &["keyframes", "font-face"];

/// A parsed stylesheet.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Stylesheet {
    /// Rules in source order. Each rule may live inside a `@media`
    /// block (recorded via [`Rule::media`]).
    pub rules: Vec<Rule>,
    /// At-rules the cascade does not implement, in source order. See
    /// [`CARRIED_AT_RULES`] for which ones are kept.
    pub at_rules: Vec<AtRule>,
}

impl Stylesheet {
    /// Whether any rule sits inside `@starting-style`.
    pub fn has_starting_style(&self) -> bool {
        self.rules.iter().any(|r| {
            r.media
                .as_ref()
                .is_some_and(|m| m.features.contains(&MediaFeature::StartingStyle))
        })
    }

    /// Returns the union of class names appearing in any selector.
    /// The runtime class-change reapply path uses this as a fast-rejection
    /// set: when none of the changed classes are in the returned set, the
    /// respawn is skipped.
    pub fn class_invalidation_set(&self) -> std::collections::HashSet<String> {
        let mut set = std::collections::HashSet::new();
        for rule in &self.rules {
            for sel in &rule.selectors {
                sel.collect_classes(&mut set);
            }
        }
        set
    }

    /// Whether any selector steps across siblings (`+` or `~`), at the top
    /// level or inside `:is()` / `:where()` / `:not()`. Only then does a
    /// walk that re-resolves elements need to hand each one its siblings.
    pub fn uses_sibling_combinators(&self) -> bool {
        fn walk(sel: &SelectorBuf) -> bool {
            sel.chain.iter().any(|(link, compound)| {
                matches!(
                    link,
                    Combinator::AdjacentSibling | Combinator::GeneralSibling
                ) || compound.pseudo_classes.iter().any(|p| match p {
                    PseudoClass::Is(args) | PseudoClass::Where(args) | PseudoClass::Not(args) => {
                        args.iter().any(walk)
                    }
                    _ => false,
                })
            })
        }
        self.rules.iter().flat_map(|r| &r.selectors).any(walk)
    }

    /// Every top-level `:root { --name: value }` custom-property
    /// declaration in the stylesheet, folded in rule order (last wins).
    /// Structural variants (`:root.dark { ... }`) are excluded - only the
    /// plain, unconditional `:root` selector counts - so the result never
    /// depends on runtime class state. That is what a caller resolving
    /// `var()` before any element exists to run a real cascade against
    /// needs: parse-time inline-attribute substitution, and the window's
    /// initial GPU clear color.
    ///
    /// A `:root` rule inside `@media (...)` is excluded entirely, not
    /// folded in regardless of the query: there is no live `MediaContext`
    /// yet at this point (before any element, let alone a window, exists),
    /// so the honest answer is "unknown", under which no query matches -
    /// matching how the rest of the pre-window initial load already treats
    /// an unresolved `MediaContext` (`lumen_runtime::run::app_build`'s own
    /// comment: "no real OS theme / viewport yet ... apply with the
    /// best-guess default context"). Picking whichever `@media` variant
    /// happens to sort last in the source (typically the dark override,
    /// since skins write light-first) would silently prefer dark
    /// regardless of the real OS preference. The real per-element cascade
    /// (`apply_to_element`) is what actually honours `@media`, once
    /// elements exist for it to re-resolve against the live context.
    pub fn root_vars(&self) -> std::collections::HashMap<String, String> {
        let mut out = std::collections::HashMap::new();
        for rule in &self.rules {
            // Match the `:root` pseudo-class, not the `root` element. They
            // are different selectors and both appear in every skin: `:root`
            // carries the custom properties, `root { }` styles the `<root>`
            // tag. Testing the tag name matched the element rule, which has
            // no custom properties, so this returned nothing at all for
            // every shipped skin.
            let is_root_pseudo = rule.selectors.iter().any(|sel| {
                sel.chain.len() == 1
                    && sel.chain.iter().all(|(_, c)| {
                        c.tag.is_none()
                            && c.id.is_none()
                            && c.classes.is_empty()
                            && c.pseudo_classes.len() == 1
                            && matches!(c.pseudo_classes[0], PseudoClass::Root)
                    })
            });
            if rule.media.is_some() || !is_root_pseudo {
                continue;
            }
            for decl in &rule.declarations {
                if let Some(name) = decl.name.strip_prefix("--") {
                    out.insert(name.to_string(), decl.value.clone());
                }
            }
        }
        out
    }

    /// Resolve a single `:root` custom property to its fully-substituted
    /// value (following any nested `var()` chain via [`crate::css_vars`]),
    /// or `None` when no rule in the stylesheet defines it. See
    /// [`Self::root_vars`] for what counts as a defining rule.
    pub fn resolve_root_var(&self, name: &str) -> Option<String> {
        let vars = self.root_vars();
        crate::css_vars::resolve(vars.get(name)?, &vars, "").ok()
    }
}

/// Cascade origin per CSS Cascade 4 section 6.1. Lumen models the two
/// origins it actually mixes: the built-in skin sheet ships as the
/// **user-agent** origin, and the app's own CSS is the **author**
/// origin. For normal (non-`!important`) declarations author beats
/// user-agent regardless of specificity, so the variants are ordered
/// `UserAgent < Author` and the cascade sort keys on origin first.
///
/// (Lumen has no user origin, and `!important` origin inversion is not
/// modelled here.)
#[derive(
    Debug,
    Default,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum Origin {
    /// Built-in skin sheet. Loses to author CSS for normal declarations.
    UserAgent,
    /// The app's own CSS. Wins over the skin for normal declarations.
    #[default]
    Author,
}

/// One CSS rule (one `selector_list { decl* }` block).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Rule {
    /// Compound selector list (each entry is one selector in the
    /// comma-separated list).
    pub selectors: Vec<SelectorBuf>,
    /// `property: value` pairs in source order, with `!important`
    /// resolved at parse time.
    pub declarations: Vec<Declaration>,
    /// Cascade origin. Defaults to [`Origin::Author`]; the runtime tags
    /// the built-in skin sheet as [`Origin::UserAgent`] before the
    /// combined cascade pass. The first term of the cascade sort.
    #[serde(default)]
    pub origin: Origin,
    /// Source ordinal across the stylesheet (the last tiebreaker in
    /// the cascade sort).
    pub source_order: usize,
    /// `@media (...)` enclosing query, if any.
    pub media: Option<MediaQuery>,
    /// Back-compat shim that exposes the leftmost compound of the
    /// first selector under the old single-`Selector` shape - the
    /// [`Stylesheet::root_vars`] and `StyleInvalidationCache` paths
    /// still poke at `rule.selector.classes` / `rule.selector.tag`.
    pub selector: LegacySelectorShim,
}

/// Back-compat shim - see [`Rule::selector`].
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct LegacySelectorShim {
    /// Tag of the leftmost compound in the first selector.
    pub tag: Option<String>,
    /// Classes of the leftmost compound in the first selector.
    pub classes: Vec<String>,
}

/// One `property: value` pair.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Declaration {
    /// Property name.
    pub name: String,
    /// Raw textual value, trimmed and var()-unresolved.
    pub value: String,
    /// `true` when the source ended with `!important`.
    pub important: bool,
}

// ---------------------------------------------------------------------------
// Selector AST
// ---------------------------------------------------------------------------

/// Compiled selector: a chain of compound selectors joined by combinators.
///
/// The chain is stored *left-to-right* in CSS source order - so
/// `.outer .inner > .x` becomes:
///
/// `[(Subject, .outer), (Descendant, .inner), (Child, .x)]`
///
/// The *subject* of the selector (the element that the rule applies
/// to) is the **last** compound in the chain. The first entry's
/// combinator is always [`Combinator::Subject`] and records that
/// there is nothing to its left.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SelectorBuf {
    /// Compound chain in CSS source order (subject is the last entry).
    pub chain: Vec<(Combinator, CompoundSelector)>,
}

impl SelectorBuf {
    /// Specificity per Selectors-4 section 17 - `(a, b, c)` where
    /// `a` = #ids, `b` = #classes + #pseudo-classes + #attr selectors,
    /// `c` = #tags + #pseudo-elements.
    pub fn specificity(&self) -> Specificity {
        let mut spec = Specificity::default();
        for (_, c) in &self.chain {
            spec = spec.add(c.specificity());
        }
        spec
    }

    fn collect_classes(&self, out: &mut std::collections::HashSet<String>) {
        for (_, c) in &self.chain {
            c.collect_classes(out);
        }
    }
}

/// `(a, b, c)` triple, lexicographically ordered for cascade sort.
#[derive(
    Debug,
    Default,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct Specificity {
    /// IDs.
    pub a: u32,
    /// Classes + pseudo-classes + attribute selectors.
    pub b: u32,
    /// Element types + pseudo-elements.
    pub c: u32,
}

impl Specificity {
    /// Component-wise sum.
    pub const fn add(self, o: Self) -> Self {
        Self {
            a: self.a + o.a,
            b: self.b + o.b,
            c: self.c + o.c,
        }
    }

    /// Promote to the larger of the two. Used by `:is()` / `:not()`
    /// argument specificity per Selectors-4 section 17.
    fn promote(self, o: Self) -> Self {
        if self > o { self } else { o }
    }
}

/// Connector between two adjacent compounds in a selector chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Combinator {
    /// The first compound - nothing to its left.
    Subject,
    /// `A B` - descendant.
    Descendant,
    /// `A > B` - direct child.
    Child,
    /// `A + B` - adjacent sibling.
    AdjacentSibling,
    /// `A ~ B` - general sibling.
    GeneralSibling,
}

/// One compound selector - `tag#id.cls:pseudo`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CompoundSelector {
    /// Tag name. `None` matches any tag (universal `*`).
    pub tag: Option<String>,
    /// `#id`.
    pub id: Option<String>,
    /// Required class names.
    pub classes: Vec<String>,
    /// Required pseudo-classes (each is a [`PseudoClass`]).
    pub pseudo_classes: Vec<PseudoClass>,
    /// The pseudo-element the compound ends in, which only the subject
    /// compound of a selector can carry.
    pub pseudo_element: Option<PseudoElement>,
}

/// A part of an element a selector can style apart from the element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PseudoElement {
    /// `::placeholder` - the hint an empty `<input>` / `<textarea>` shows.
    Placeholder,
}

impl CompoundSelector {
    fn specificity(&self) -> Specificity {
        let mut spec = Specificity::default();
        if self.id.is_some() {
            spec.a += 1;
        }
        spec.b += self.classes.len() as u32;
        for p in &self.pseudo_classes {
            spec = spec.add(p.specificity());
        }
        if self.tag.is_some() {
            spec.c += 1;
        }
        if self.pseudo_element.is_some() {
            spec.c += 1;
        }
        spec
    }

    fn collect_classes(&self, out: &mut std::collections::HashSet<String>) {
        for c in &self.classes {
            out.insert(c.clone());
        }
        for p in &self.pseudo_classes {
            p.collect_classes(out);
        }
    }

    /// `true` when the compound has no tag, id, classes, or pseudo-classes
    /// (the empty universal). The parser front-end uses this to reject
    /// `.a  .b` with a dangling combinator.
    pub fn is_empty(&self) -> bool {
        self.tag.is_none()
            && self.id.is_none()
            && self.classes.is_empty()
            && self.pseudo_classes.is_empty()
    }
}

/// All pseudo-classes the engine recognises.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum PseudoClass {
    /// `:hover` - pointer over the element.
    Hover,
    /// `:focus` - focus from any input source (pointer or keyboard).
    Focus,
    /// `:focus-visible` - keyboard-only focus (Tab / Shift-Tab, roving
    /// arrows, assistive tech). The runtime tracks how focus arrived
    /// via the `FocusVisible` marker; pointer clicks focus without it.
    FocusVisible,
    /// `:active` - pressed.
    Active,
    /// `:disabled` - routes `bg` to the disabled fill; the runtime
    /// `Disabled` marker gates input.
    Disabled,
    /// `:checked` - routes `bg` to the `<toggle>` checked track fill.
    Checked,
    /// `:selected` - the active member of a selection group (tab
    /// strip button). Routes `bg` to `Attributes::selected_bg`;
    /// `lumen_primitives::tabs::sync_tab_button_visuals` swaps the fill
    /// at runtime as the `Selected` marker moves between siblings.
    Selected,
    /// `:drag-over` - an in-app drag is hovering this drop target with an
    /// acceptable payload (HTML5 `dragover` parity). The runtime
    /// `DropHovered` marker, maintained by `lumen-os-dnd`, gates it.
    DragOver,
    /// `:root` - matches only the root element.
    Root,
    /// `:first-child`.
    FirstChild,
    /// `:last-child`.
    LastChild,
    /// `:only-child`.
    OnlyChild,
    /// `:empty` - no element children, no non-whitespace text.
    Empty,
    /// `:nth-child(an+b)`.
    NthChild(AnB),
    /// `:is(...)`.
    Is(Vec<SelectorBuf>),
    /// `:where(...)`.
    Where(Vec<SelectorBuf>),
    /// `:not(...)`.
    Not(Vec<SelectorBuf>),
}

impl PseudoClass {
    fn specificity(&self) -> Specificity {
        match self {
            Self::Hover
            | Self::Focus
            | Self::FocusVisible
            | Self::Active
            | Self::Disabled
            | Self::Checked
            | Self::Selected
            | Self::DragOver
            | Self::Root
            | Self::FirstChild
            | Self::LastChild
            | Self::OnlyChild
            | Self::Empty
            | Self::NthChild(_) => Specificity { a: 0, b: 1, c: 0 },
            Self::Is(args) | Self::Not(args) => {
                let mut acc = Specificity::default();
                for s in args {
                    acc = acc.promote(s.specificity());
                }
                acc
            }
            Self::Where(_) => Specificity::default(),
        }
    }

    fn collect_classes(&self, out: &mut std::collections::HashSet<String>) {
        match self {
            Self::Is(args) | Self::Where(args) | Self::Not(args) => {
                for s in args {
                    s.collect_classes(out);
                }
            }
            _ => {}
        }
    }
}

/// `:nth-child(an+b)` coefficients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AnB {
    /// `a` (step).
    pub a: i32,
    /// `b` (offset).
    pub b: i32,
}

impl AnB {
    /// Test whether the 1-based child index matches `an + b`.
    pub fn matches(self, index: i32) -> bool {
        if self.a == 0 {
            return index == self.b;
        }
        // Widen to i64: `index - self.b` overflows when `b == i32::MIN`.
        let diff = index as i64 - self.b as i64;
        let a = self.a as i64;
        if (diff < 0 && a > 0) || (diff > 0 && a < 0) {
            return false;
        }
        diff % a == 0
    }
}

// ---------------------------------------------------------------------------
// @media - MQ-5 subset
// ---------------------------------------------------------------------------

/// `@media` condition.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MediaQuery {
    /// `and`-joined feature list.
    pub features: Vec<MediaFeature>,
}

/// One `(feature: value)` test inside an `@media` query.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MediaFeature {
    /// `(prefers-color-scheme: dark | light | no-preference)`.
    PrefersColorScheme(ColorSchemePreference),
    /// `(prefers-reduced-motion: reduce | no-preference)`.
    PrefersReducedMotion(MotionPreference),
    /// `(prefers-contrast: more | less | custom | no-preference)`.
    PrefersContrast(ContrastPreference),
    /// `(min-width: <px>)`.
    MinWidth(f32),
    /// `(max-width: <px>)`.
    MaxWidth(f32),
    /// `(width: <px>)`.
    Width(f32),
    /// Not a media feature: what an `@starting-style` block puts on the
    /// rules inside it. It matches only while the cascade resolves an
    /// element's starting style, the values an element entering the tree
    /// transitions from, and never in the ordinary cascade.
    StartingStyle,
}

/// `prefers-color-scheme` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ColorSchemePreference {
    /// `dark`.
    Dark,
    /// `light`.
    Light,
    /// `no-preference`.
    NoPreference,
}

/// `prefers-reduced-motion` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MotionPreference {
    /// `reduce`.
    Reduce,
    /// `no-preference`.
    NoPreference,
}

/// `prefers-contrast` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ContrastPreference {
    /// `more`.
    More,
    /// `less`.
    Less,
    /// `custom`.
    Custom,
    /// `no-preference`.
    NoPreference,
}

/// Runtime view of the OS-level theme + viewport state. Passed to
/// [`apply_css_with_media`] so `@media` blocks resolve consistently.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaContext {
    /// OS color scheme. `None` = unknown.
    pub color_scheme: Option<ColorSchemePreference>,
    /// User motion preference.
    pub reduced_motion: MotionPreference,
    /// User contrast preference.
    pub contrast: ContrastPreference,
    /// Viewport width in CSS pixels (used for width / min-width /
    /// max-width queries). `None` = no width-MQ matches.
    pub viewport_width: Option<f32>,
    /// The cascade is resolving an element's starting style: the rules
    /// inside `@starting-style` apply.
    pub starting_style: bool,
}

impl Default for MediaContext {
    fn default() -> Self {
        Self {
            color_scheme: None,
            reduced_motion: MotionPreference::NoPreference,
            contrast: ContrastPreference::NoPreference,
            viewport_width: None,
            starting_style: false,
        }
    }
}

impl MediaQuery {
    /// `true` when every feature matches the given context.
    pub fn matches(&self, ctx: &MediaContext) -> bool {
        self.features.iter().all(|f| f.matches(ctx))
    }
}

impl MediaFeature {
    fn matches(&self, ctx: &MediaContext) -> bool {
        match self {
            Self::PrefersColorScheme(want) => match (ctx.color_scheme, *want) {
                (Some(cs), w) => cs == w,
                (None, ColorSchemePreference::NoPreference) => true,
                (None, _) => false,
            },
            Self::PrefersReducedMotion(want) => ctx.reduced_motion == *want,
            Self::PrefersContrast(want) => ctx.contrast == *want,
            Self::MinWidth(min) => ctx.viewport_width.is_some_and(|w| w >= *min),
            Self::MaxWidth(max) => ctx.viewport_width.is_some_and(|w| w <= *max),
            Self::Width(w) => ctx.viewport_width.is_some_and(|vp| (vp - *w).abs() < 0.5),
            Self::StartingStyle => ctx.starting_style,
        }
    }
}
// ---------------------------------------------------------------------------
// Cascade application
// ---------------------------------------------------------------------------

/// Apply a stylesheet to a `LayoutIR`. Each property follows
/// `(origin, !important, specificity, source_order)` ordering and the
/// **last** matching declaration wins. HTML inline attrs always beat
/// CSS (origin precedence: inline > user/UA).
pub fn apply_css(ir: &mut LayoutIR, css: &Stylesheet) -> Result<Vec<CssWarning>, ParseError> {
    apply_css_with_media(ir, css, &MediaContext::default())
}

/// Same as [`apply_css`] but honours `@media` blocks against the given
/// [`MediaContext`].
///
/// A bad declaration (unknown property, unparseable value, unresolvable
/// `var()`) is skipped and reported as a [`CssWarning`] - it never takes
/// down the rest of the stylesheet, matching CSS error-recovery
/// semantics. The returned list is deduplicated, so a rule that matches
/// a thousand elements reports each defect once.
pub fn apply_css_with_media(
    ir: &mut LayoutIR,
    css: &Stylesheet,
    media: &MediaContext,
) -> Result<Vec<CssWarning>, ParseError> {
    let parents: Vec<ElementRef> = Vec::new();
    let mut warnings = Vec::new();
    state_pseudo_warnings(css, &mut warnings);
    apply_to_element(
        &mut ir.root,
        css,
        media,
        &Scope::default(),
        &parents,
        1,
        1,
        None,
        &mut warnings,
    );
    let mut seen = std::collections::HashSet::new();
    warnings.retain(|w| seen.insert((w.selector.clone(), w.property.clone(), w.message.clone())));
    Ok(warnings)
}

/// A skipped declaration, surfaced to the CLI / hot-reload log / LSP
/// instead of aborting the stylesheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssWarning {
    /// Selector text of the rule the declaration lives in.
    pub selector: String,
    /// Property name as written.
    pub property: String,
    /// Human-readable reason the declaration was skipped.
    pub message: String,
}

impl std::fmt::Display for CssWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.property.is_empty() {
            return write!(f, "css warning: {} - {}", self.selector, self.message);
        }
        write!(
            f,
            "css warning: {} {{ {} }} - {}",
            self.selector, self.property, self.message
        )
    }
}

/// The warning for a `zoom` declared on an element other than the document
/// root, which only a browser applies.
fn zoom_off_root(selector: String) -> CssWarning {
    CssWarning {
        selector,
        property: "zoom".to_string(),
        message: "zoom applies on :root only; on other elements it is ignored natively \
                  (a browser still zooms them)"
            .to_string(),
    }
}

/// `tag#id.class` for an element a warning names.
fn describe_element(el: &ElementRef) -> String {
    let mut out = el.tag.clone();
    if let Some(id) = &el.id {
        out.push('#');
        out.push_str(id);
    }
    for class in &el.classes {
        out.push('.');
        out.push_str(class);
    }
    out
}

/// Lightweight ancestor reference for parent/sibling matching. Avoids
/// cloning whole subtrees during cascade resolution.
#[derive(Debug, Clone)]
struct ElementRef {
    tag: String,
    classes: Vec<String>,
    id: Option<String>,
    /// 1-based position among element siblings.
    child_index: i32,
    /// Total siblings (including self).
    sibling_count: i32,
    /// Every element sibling of this node, self included, in document
    /// order; `child_index` locates the node inside it. `None` when the
    /// caller has no sibling identity to give, and `+` / `~` steps then
    /// fail rather than guess. Entries hold `None` here themselves: a
    /// sibling's sibling list is this same list, which the matcher
    /// carries in its cursor.
    siblings: Option<Rc<[ElementRef]>>,
    /// The element's live states, for a query. `None` is the cascade's
    /// view: a state pseudo-class matches, and the runtime applies what it
    /// routes only while the element is in that state.
    state: Option<ElementState>,
}

impl ElementRef {
    fn from_element(el: &Element, child_index: i32, sibling_count: i32) -> Self {
        Self {
            tag: el.tag.clone(),
            classes: el.attrs.classes.clone(),
            id: el.attrs.id.clone(),
            child_index,
            sibling_count,
            siblings: None,
            state: None,
        }
    }

    /// Attach the sibling list this node belongs to.
    fn with_siblings(mut self, siblings: Option<Rc<[ElementRef]>>) -> Self {
        self.siblings = siblings;
        self
    }

    /// 0-based position inside [`Self::siblings`].
    fn sibling_index(&self) -> usize {
        (self.child_index.max(1) - 1) as usize
    }
}

/// A node the matcher is currently standing on, with everything a
/// compound selector can ask about it: its identity, its ancestors
/// (root-first), and where it sits among its siblings.
#[derive(Clone, Copy)]
struct NodeCtx<'a> {
    el: &'a ElementRef,
    /// Ancestors of `el`, root-first.
    ancestors: &'a [ElementRef],
    /// Sibling list of `el` and the 0-based index of `el` inside it.
    /// `None` list = sibling identity unavailable.
    siblings: Option<&'a [ElementRef]>,
    sibling_index: usize,
    has_element_children: bool,
    text_body: Option<&'a str>,
    is_root: bool,
}

impl<'a> NodeCtx<'a> {
    /// Context for the ancestor at index `k` of a root-first chain. The
    /// ancestor pass assumes element children and no inline text, so
    /// `:empty` matches conservatively there.
    fn ancestor(parents: &'a [ElementRef], k: usize) -> Self {
        let a = &parents[k];
        Self {
            el: a,
            ancestors: &parents[..k],
            siblings: a.siblings.as_deref(),
            sibling_index: a.sibling_index(),
            has_element_children: true,
            text_body: None,
            is_root: k == 0,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_to_element(
    el: &mut Element,
    css: &Stylesheet,
    media: &MediaContext,
    scope: &Scope,
    parents: &[ElementRef],
    child_index: i32,
    sibling_count: i32,
    siblings: Option<Rc<[ElementRef]>>,
    warnings: &mut Vec<CssWarning>,
) {
    let me = ElementRef::from_element(el, child_index, sibling_count).with_siblings(siblings);
    let has_element_children = !el.children.is_empty();
    // Out of the attributes for the pass, so the cascade can borrow them
    // whole while `:empty` reads the text; no rule writes it.
    let text_body = el.attrs.text.take();
    // The element's `style` attribute is inline origin, applied the way a
    // restyle applies `element.style` (see [`RestyleWalk::resolve`]): above
    // every rule, with a value reading a `var()` resolved once the scope
    // above is known.
    let ctx = format!("<{} style>", el.tag);
    let authored = std::mem::take(&mut el.attrs.inline_style);
    let inline = apply_own_declarations(&ctx, &authored, &mut el.attrs, warnings);
    el.attrs.inline_style = authored;
    let child_scope = cascade_one(
        &mut el.attrs,
        css,
        media,
        scope,
        parents,
        &me,
        has_element_children,
        text_body.as_deref(),
        &OwnDeclarations {
            ctx: &ctx,
            declarations: &inline,
        },
        warnings,
    );
    el.attrs.text = text_body;

    // Recurse into children with the up-to-date var + text scope.
    let mut new_parents: Vec<ElementRef> = parents.to_vec();
    new_parents.push(me);
    let n = el.children.len() as i32;
    // One identity list per parent, shared by reference with every child,
    // so `+` / `~` steps can walk leftwards through real siblings.
    let child_refs: Option<Rc<[ElementRef]>> = if el.children.is_empty() {
        None
    } else {
        Some(
            el.children
                .iter()
                .enumerate()
                .map(|(i, c)| ElementRef::from_element(c, (i as i32) + 1, n))
                .collect(),
        )
    };
    for (i, child) in el.children.iter_mut().enumerate() {
        apply_to_element(
            child,
            css,
            media,
            &child_scope,
            &new_parents,
            (i as i32) + 1,
            n,
            child_refs.clone(),
            warnings,
        );
    }
}

/// What an element hands its children in the cascade: the custom
/// properties in force under it and the text properties they inherit.
#[derive(Debug, Clone, Default)]
struct Scope {
    vars: std::collections::HashMap<String, String>,
    text: Inherited,
}

/// The declarations an element makes itself that need its var scope to
/// resolve: its custom properties, and any value reading a `var()`. `ctx`
/// names the element in a warning.
struct OwnDeclarations<'a> {
    ctx: &'a str,
    declarations: &'a [(String, String)],
}

/// Apply what an element declares about itself onto `attrs`, as inline
/// origin, and hand back the declarations that wait for the element's var
/// scope: its custom properties and any value reading a `var()`. A
/// declaration that does not apply is reported against `ctx` the way a
/// stylesheet's is.
fn apply_own_declarations(
    ctx: &str,
    declarations: &[(String, String)],
    attrs: &mut Attributes,
    warnings: &mut Vec<CssWarning>,
) -> Vec<(String, String)> {
    let mut deferred = Vec::new();
    for (property, value) in declarations {
        if property.starts_with("--") || value.contains("var(") {
            deferred.push((property.clone(), value.clone()));
            continue;
        }
        match apply_declaration("markup", property, value, attrs) {
            Ok(true) => {}
            Ok(false) => warnings.push(CssWarning {
                selector: ctx.to_string(),
                property: property.clone(),
                message: "unknown property (declaration ignored)".to_string(),
            }),
            Err(e) => warnings.push(CssWarning {
                selector: ctx.to_string(),
                property: property.clone(),
                message: e.to_string(),
            }),
        }
    }
    deferred
}

/// Resolve one element's attributes against the stylesheet, in place, and
/// return the scope its children inherit.
///
/// `attrs` comes in holding what the element itself declares, which is
/// inline origin: it beats every rule, and the restore at the end puts it
/// back over them. `me` is the element's identity for selector matching,
/// `parents` its ancestors root-first, and `scope` what its parent hands
/// down.
#[allow(clippy::too_many_arguments)]
fn cascade_one(
    attrs: &mut Attributes,
    css: &Stylesheet,
    media: &MediaContext,
    scope: &Scope,
    parents: &[ElementRef],
    me: &ElementRef,
    has_element_children: bool,
    text_body: Option<&str>,
    own: &OwnDeclarations<'_>,
    warnings: &mut Vec<CssWarning>,
) -> Scope {
    let inherited_vars = &scope.vars;
    let inherited_text = &scope.text;
    let is_root = parents.is_empty();

    // Collect matching rules, cascade-sorted (ascending - later wins).
    let matched = collect_matching_rules(
        css,
        media,
        me,
        parents,
        has_element_children,
        text_body,
        is_root,
    );

    // Var pass: cascade-ordered, per-declaration importance, last-wins.
    // Custom-property declarations are ordered by their own `!important`
    // flag (a stable sort floats important decls after normal ones), so
    // an `!important` var beats a normal one at equal position.
    let mut vars = inherited_vars.clone();
    {
        let mut var_units: Vec<&Declaration> = Vec::new();
        for m in &matched {
            for decl in &css.rules[m.rule_idx].declarations {
                if decl.name.starts_with("--") {
                    var_units.push(decl);
                }
            }
        }
        lumen_core::order::sort_by_rank(&mut var_units, |d| u64::from(d.important));
        for decl in var_units {
            if let Some(name) = decl.name.strip_prefix("--") {
                vars.insert(name.to_string(), decl.value.clone());
            }
        }
    }
    // The element's own custom properties are inline origin, so they beat
    // every rule's, as `style.setProperty("--x", ...)` does on the web.
    for (name, value) in own.declarations {
        if let Some(var) = name.strip_prefix("--") {
            vars.insert(var.to_string(), value.clone());
        }
    }
    // Its own declarations that read a `var()` wait for the scope above;
    // once resolved they join the inline origin like any other.
    for (name, value) in own.declarations {
        if name.starts_with("--") {
            continue;
        }
        let applied = resolve_vars(own.ctx, name, value, &vars)
            .and_then(|resolved| apply_declaration("markup", name, &resolved, attrs));
        match applied {
            Ok(true) => {}
            Ok(false) => warnings.push(CssWarning {
                selector: own.ctx.to_string(),
                property: name.clone(),
                message: "unknown property (declaration ignored)".to_string(),
            }),
            Err(e) => warnings.push(CssWarning {
                selector: own.ctx.to_string(),
                property: name.clone(),
                message: e.to_string(),
            }),
        }
    }

    // Snapshot pre-CSS (inline-set) attrs so origin precedence still
    // beats user CSS on a per-field basis.
    let inline_snapshot = attrs.clone();

    // Inheritance base (CSS-inherited text props): apply the parent's
    // computed value as a specificity-0 base, only where this element
    // has no inline value yet. Any matching rule (applied below) or the
    // inline origin (restored below) overrides it.
    inherited_text.apply_base(attrs);

    // Apply pass: per-declaration cascade. CSS Cascade section 6.4 makes
    // `!important` participate at the declaration level, not the rule
    // level - a normal declaration sitting next to an important sibling
    // must not be promoted with it. We flatten (rule, decl) units in
    // cascade order (specificity, source_order, selector_idx) then
    // stable-sort by importance so all `!important` decls float to the
    // end (last-wins) while normal decls keep their relative order.
    let mut units: Vec<(&MatchedRule, &Declaration)> = Vec::new();
    for m in &matched {
        for decl in &css.rules[m.rule_idx].declarations {
            if decl.name.starts_with("--") {
                continue;
            }
            units.push((m, decl));
        }
    }
    lumen_core::order::sort_by_rank(&mut units, |(_, decl)| u64::from(decl.important));

    // Which origin last set the plain `bg`, and which last set a
    // pointer-state `bg`. The two land in different `Attributes` slots, so
    // the cascade sort above never gets to compare them; see the cleanup
    // below the loop.
    let mut plain_bg_origin: Option<Origin> = None;
    let mut hover_bg_origin: Option<Origin> = None;
    let mut press_bg_origin: Option<Origin> = None;

    // A bad declaration is skipped with a warning - never fatal.
    for (m, decl) in units {
        let ctx = describe_selector_for_error(&css.rules[m.rule_idx].selectors, m.selector_idx);
        let resolved = match resolve_vars(&ctx, &decl.name, &decl.value, &vars) {
            Ok(v) => v,
            Err(e) => {
                warnings.push(CssWarning {
                    selector: ctx.clone(),
                    property: decl.name.clone(),
                    message: e.to_string(),
                });
                continue;
            }
        };
        match apply_decl_for_pseudo(&ctx, &decl.name, &resolved, &m.matched_pseudo, attrs) {
            Ok(true) => {
                if !is_root && canonical_property_name(&decl.name) == "zoom" {
                    warnings.push(zoom_off_root(ctx.clone()));
                }
                if decl.important && !m.matched_pseudo.any() {
                    let canonical = canonical_property_name(&decl.name);
                    if !attrs.important.iter().any(|n| n == canonical) {
                        attrs.important.push(canonical.to_string());
                    }
                }
                if canonical_property_name(&decl.name) == "bg" {
                    let p = &m.matched_pseudo;
                    if !p.any() {
                        plain_bg_origin = Some(m.origin);
                    } else if p.active {
                        press_bg_origin = Some(m.origin);
                    } else if !(p.checked || p.selected || p.disabled || p.drag_over) {
                        hover_bg_origin = Some(m.origin);
                    }
                }
            }
            Ok(false) => warnings.push(CssWarning {
                selector: ctx.clone(),
                property: decl.name.clone(),
                message: "unknown property (declaration ignored)".to_string(),
            }),
            Err(e) => warnings.push(CssWarning {
                selector: ctx.clone(),
                property: decl.name.clone(),
                message: e.to_string(),
            }),
        }
    }

    // Origin precedence: inline > CSS. Restore any field the inline
    // pass had populated.
    restore_inline_origin(attrs, &inline_snapshot);
    if !is_root && inline_snapshot.zoom.is_some() {
        warnings.push(zoom_off_root(describe_element(me)));
    }

    // An author background wins over a user-agent one, whatever state the
    // skin attached its rule to. `bg` and `:hover { bg }` live in separate
    // `Attributes` slots, so the cascade sort above compares neither
    // against the other and both survive; the hover slot then repaints the
    // element as soon as the pointer arrives. On a text field the pointer
    // is over the element the whole time the user types, so the skin's
    // fill, not the author's, is what gets seen.
    //
    // Only the transient pointer states yield. `:checked` / `:selected` /
    // `:disabled` / `:drag-over` describe a different element state rather
    // than a different rendering of the resting one, so the skin's default
    // for those stands until the author names that state.
    let authored_bg =
        matches!(plain_bg_origin, Some(Origin::Author)) || inline_snapshot.bg.is_some();
    if authored_bg {
        if hover_bg_origin == Some(Origin::UserAgent) {
            attrs.hover_bg = None;
        }
        if press_bg_origin == Some(Origin::UserAgent) {
            attrs.press_bg = None;
        }
    }

    // Tooltip skin tokens: `<tooltip>` collapses onto its trigger at
    // parse time, so no selector can reach it - the dwell / cursor-gap
    // metrics are instead routed through the `--lumen-tooltip-delay` /
    // `--lumen-tooltip-offset` custom properties (declared in the
    // built-in skins' `:root`, overridable by any app `:root` block).
    // Inline `delay=` / `offset=` attrs parsed as `Some` and win; the
    // runtime default (500 ms / 12 px) is the single Rust-side
    // fallback when neither the author nor a skin supplied a value.
    if let Some(tooltip) = attrs.tooltip.as_mut() {
        if tooltip.delay_ms.is_none() {
            tooltip.delay_ms = vars
                .get("lumen-tooltip-delay")
                .and_then(|v| v.trim().parse::<u32>().ok());
        }
        if tooltip.offset.is_none() {
            tooltip.offset = vars
                .get("lumen-tooltip-offset")
                .and_then(|v| v.trim().parse::<f32>().ok());
        }
    }

    // Compute the inherited text scope for children from this element's
    // now-resolved values (which already fold in the inherited base).
    let text = Inherited::from_computed(attrs, inherited_text);
    Scope { vars, text }
}

/// CSS-inherited properties carried down the element tree. Per the CSS
/// cascade, `color`/`font-size`/`text-align`/`text-wrap`/`max-lines`/
/// `line-height`/`image-rendering` inherit from parent to child; custom
/// properties inherit separately via the var map. Only slots that
/// [`Attributes`] supports are modelled.
#[derive(Debug, Clone, Default)]
struct Inherited {
    text_color: Option<Rgba>,
    selection_color: Option<Rgba>,
    caret_color: Option<Rgba>,
    selection_text_color: Option<Rgba>,
    font_size: Option<f32>,
    font_family: Option<String>,
    font_weight: Option<u16>,
    text_align: Option<TextAlignSpec>,
    text_wrap: Option<TextWrapSpec>,
    max_lines: Option<u32>,
    line_height: Option<LineHeightSpec>,
    image_rendering: Option<ImageRenderingSpec>,
}

impl Inherited {
    /// Write inherited values as a specificity-0 base - only into fields
    /// the element hasn't already set inline. Matching rules (applied
    /// afterwards) and the inline-origin restore both override this.
    fn apply_base(&self, attrs: &mut Attributes) {
        if attrs.text_color.is_none() {
            attrs.text_color = self.text_color;
        }
        if attrs.selection_color.is_none() {
            attrs.selection_color = self.selection_color;
        }
        if attrs.caret_color.is_none() {
            attrs.caret_color = self.caret_color;
        }
        if attrs.selection_text_color.is_none() {
            attrs.selection_text_color = self.selection_text_color;
        }
        if attrs.font_size.is_none() {
            attrs.font_size = self.font_size;
        }
        if attrs.font_family.is_none() {
            attrs.font_family = self.font_family.clone();
        }
        if attrs.font_weight.is_none() {
            attrs.font_weight = self.font_weight;
        }
        if attrs.text_align.is_none() {
            attrs.text_align = self.text_align;
        }
        if attrs.text_wrap.is_none() {
            attrs.text_wrap = self.text_wrap;
        }
        if attrs.max_lines.is_none() {
            attrs.max_lines = self.max_lines;
        }
        if attrs.line_height.is_none() {
            attrs.line_height = self.line_height;
        }
        if attrs.image_rendering.is_none() {
            attrs.image_rendering = self.image_rendering;
        }
    }

    /// The inherited scope handed to children: the element's computed
    /// value for each prop, falling back to what this element itself
    /// inherited when it set nothing.
    fn from_computed(attrs: &Attributes, parent: &Inherited) -> Self {
        Self {
            text_color: attrs.text_color.or(parent.text_color),
            selection_color: attrs.selection_color.or(parent.selection_color),
            caret_color: attrs.caret_color.or(parent.caret_color),
            selection_text_color: attrs.selection_text_color.or(parent.selection_text_color),
            font_size: attrs.font_size.or(parent.font_size),
            font_family: attrs
                .font_family
                .clone()
                .or_else(|| parent.font_family.clone()),
            font_weight: attrs.font_weight.or(parent.font_weight),
            text_align: attrs.text_align.or(parent.text_align),
            text_wrap: attrs.text_wrap.or(parent.text_wrap),
            max_lines: attrs.max_lines.or(parent.max_lines),
            line_height: attrs.line_height.or(parent.line_height),
            image_rendering: attrs.image_rendering.or(parent.image_rendering),
        }
    }
}

#[derive(Debug, Clone)]
struct MatchedRule {
    rule_idx: usize,
    selector_idx: usize,
    origin: Origin,
    source_order: usize,
    specificity: Specificity,
    matched_pseudo: SubjectPseudo,
}

#[derive(Debug, Clone, Default)]
struct SubjectPseudo {
    hover: bool,
    focus: bool,
    focus_visible: bool,
    active: bool,
    disabled: bool,
    checked: bool,
    selected: bool,
    drag_over: bool,
    /// The rule styles the element's `::placeholder`, not the element.
    placeholder: bool,
}

impl SubjectPseudo {
    fn any(&self) -> bool {
        self.hover
            || self.focus
            || self.focus_visible
            || self.active
            || self.disabled
            || self.checked
            || self.selected
            || self.drag_over
    }
}

fn collect_matching_rules(
    css: &Stylesheet,
    media: &MediaContext,
    me: &ElementRef,
    parents: &[ElementRef],
    has_element_children: bool,
    text_body: Option<&str>,
    is_root: bool,
) -> Vec<MatchedRule> {
    let subject_ctx = NodeCtx {
        el: me,
        ancestors: parents,
        siblings: me.siblings.as_deref(),
        sibling_index: me.sibling_index(),
        has_element_children,
        text_body,
        is_root,
    };
    let mut matched: Vec<MatchedRule> = Vec::new();
    for (rule_idx, rule) in css.rules.iter().enumerate() {
        if let Some(mq) = &rule.media
            && !mq.matches(media)
        {
            continue;
        }
        for (sel_idx, sel) in rule.selectors.iter().enumerate() {
            if let Some(subject) = match_selector(sel, &subject_ctx) {
                matched.push(MatchedRule {
                    rule_idx,
                    selector_idx: sel_idx,
                    origin: rule.origin,
                    source_order: rule.source_order,
                    specificity: sel.specificity(),
                    matched_pseudo: subject,
                });
            }
        }
    }
    // Position order: (origin, specificity, source_order, selector_idx),
    // ascending, so the last write wins. Origin dominates - a
    // user-agent (skin) rule loses to an author rule regardless of
    // specificity, per CSS Cascade section 6.1 (so an author `.editor` beats a
    // skin `textarea:hover`). Importance is not folded in here - per
    // CSS Cascade section 6.4 it participates at the declaration level, and the
    // apply/var passes stable-sort each declaration by its own
    // `!important` flag on top of this base ordering.
    //
    // Two stable passes through the shared rank sort, the less significant
    // key first, so the cascade adds no sort code of its own.
    use lumen_core::order::sort_by_rank;
    sort_by_rank(&mut matched, |m| {
        let low = |n: usize| (n as u64).min(u64::from(u32::MAX));
        (low(m.source_order) << 32) | low(m.selector_idx)
    });
    sort_by_rank(&mut matched, |m| {
        // 21 bits a component: a selector would need two million ids,
        // classes or types in one compound list to reach the cap.
        let part = |n: u32| u64::from(n.min((1 << 21) - 1));
        let origin = u64::from(matches!(m.origin, Origin::Author));
        (origin << 63)
            | (part(m.specificity.a) << 42)
            | (part(m.specificity.b) << 21)
            | part(m.specificity.c)
    });
    matched
}

/// Try to match `sel` against `subject`, walking leftwards through the
/// chain: ancestors for descendant / child steps, the sibling list for
/// `+` / `~` steps. Returns the subject compound's pseudo
/// classification.
///
/// Each step takes the nearest candidate that matches and does not
/// backtrack, so a chain whose left half could only match via a farther
/// candidate can miss. This is the same greediness the descendant walk
/// has always had.
fn match_selector(sel: &SelectorBuf, subject: &NodeCtx) -> Option<SubjectPseudo> {
    let last = sel.chain.last()?;
    let subject_compound = &last.1;
    let subject_pseudo = extract_subject_pseudo(subject_compound);
    if !match_compound(subject_compound, subject) {
        return None;
    }
    let parents = subject.ancestors;
    // `anc_cursor` is the index of the next ancestor to try (counting
    // from the IMMEDIATE parent = parents.len() - 1 and going up).
    // `sibs` / `sib_idx` track where the cursor stands among its
    // siblings; a `+` / `~` step moves inside that list, and a
    // descendant / child step replaces it with the ancestor's own.
    let mut anc_cursor: isize = parents.len() as isize - 1;
    let mut sibs: Option<&[ElementRef]> = subject.siblings;
    let mut sib_idx: usize = subject.sibling_index;
    for i in (0..sel.chain.len().saturating_sub(1)).rev() {
        // The combinator that linked the *previous* compound on the
        // right side (sel.chain[i+1]) to this compound on the left
        // (sel.chain[i]) is stored on sel.chain[i+1].0.
        let link = sel.chain[i + 1].0;
        let compound = &sel.chain[i].1;
        match link {
            Combinator::Subject => unreachable!("only leftmost is Subject"),
            Combinator::Descendant => {
                let mut found = false;
                while anc_cursor >= 0 {
                    let k = anc_cursor as usize;
                    anc_cursor -= 1;
                    let ctx = NodeCtx::ancestor(parents, k);
                    if match_context_compound(compound, &ctx) {
                        sibs = ctx.siblings;
                        sib_idx = ctx.sibling_index;
                        found = true;
                        break;
                    }
                }
                if !found {
                    return None;
                }
            }
            Combinator::Child => {
                if anc_cursor < 0 {
                    return None;
                }
                let k = anc_cursor as usize;
                anc_cursor -= 1;
                let ctx = NodeCtx::ancestor(parents, k);
                if !match_context_compound(compound, &ctx) {
                    return None;
                }
                sibs = ctx.siblings;
                sib_idx = ctx.sibling_index;
            }
            Combinator::AdjacentSibling | Combinator::GeneralSibling => {
                // Siblings share the cursor's ancestors, so the ancestor
                // cursor stays put; only the position inside the sibling
                // list moves.
                let list = sibs?;
                if sib_idx == 0 || sib_idx > list.len() {
                    return None;
                }
                let anc_len = (anc_cursor + 1).max(0) as usize;
                let mut hit: Option<usize> = None;
                let mut j = sib_idx;
                while j > 0 {
                    j -= 1;
                    let ctx = NodeCtx {
                        el: &list[j],
                        ancestors: &parents[..anc_len],
                        siblings: Some(list),
                        sibling_index: j,
                        has_element_children: true,
                        text_body: None,
                        is_root: false,
                    };
                    if match_context_compound(compound, &ctx) {
                        hit = Some(j);
                        break;
                    }
                    if link == Combinator::AdjacentSibling {
                        break;
                    }
                }
                sib_idx = hit?;
            }
        }
    }
    Some(subject_pseudo)
}

fn extract_subject_pseudo(c: &CompoundSelector) -> SubjectPseudo {
    let mut sp = SubjectPseudo::default();
    for p in &c.pseudo_classes {
        match p {
            PseudoClass::Hover => sp.hover = true,
            PseudoClass::Focus => sp.focus = true,
            PseudoClass::FocusVisible => sp.focus_visible = true,
            PseudoClass::Active => sp.active = true,
            PseudoClass::Disabled => sp.disabled = true,
            PseudoClass::Checked => sp.checked = true,
            PseudoClass::Selected => sp.selected = true,
            PseudoClass::DragOver => sp.drag_over = true,
            _ => {}
        }
    }
    sp.placeholder = c.pseudo_element == Some(PseudoElement::Placeholder);
    sp
}

/// Match a compound left of the subject: an ancestor or a sibling.
///
/// The cascade knows no element's live state, and only the subject's state
/// pseudo-classes are routed to a state slot the runtime applies while the
/// state holds. One on an ancestor or sibling has nowhere to go, so in the
/// cascade it never matches rather than matching at rest
/// ([`state_pseudo_warnings`] reports the rule). A query knows every
/// element's state and tests it.
fn match_context_compound(compound: &CompoundSelector, node: &NodeCtx) -> bool {
    (node.el.state.is_some() || !has_state_pseudo(compound)) && match_compound(compound, node)
}

/// Whether `compound` carries a pseudo-class that names a live state.
fn has_state_pseudo(compound: &CompoundSelector) -> bool {
    compound.pseudo_classes.iter().any(|p| {
        matches!(
            p,
            PseudoClass::Hover
                | PseudoClass::Focus
                | PseudoClass::FocusVisible
                | PseudoClass::Active
                | PseudoClass::Disabled
                | PseudoClass::Checked
                | PseudoClass::Selected
                | PseudoClass::DragOver
        )
    })
}

/// One warning per selector that puts a state pseudo-class left of its
/// subject (`.tool:hover .icon`): the cascade never matches it.
fn state_pseudo_warnings(css: &Stylesheet, warnings: &mut Vec<CssWarning>) {
    for rule in &css.rules {
        for (idx, sel) in rule.selectors.iter().enumerate() {
            let left = &sel.chain[..sel.chain.len().saturating_sub(1)];
            if sel
                .chain
                .last()
                .is_some_and(|(_, c)| c.pseudo_element.is_some() && has_state_pseudo(c))
            {
                warnings.push(CssWarning {
                    selector: describe_selector_for_error(&rule.selectors, idx),
                    property: String::new(),
                    message: "a state pseudo-class with ::placeholder does not apply on the \
                              desktop; rule ignored there"
                        .to_string(),
                });
            }
            if left.iter().any(|(_, c)| has_state_pseudo(c)) {
                warnings.push(CssWarning {
                    selector: describe_selector_for_error(&rule.selectors, idx),
                    property: String::new(),
                    message: "a state pseudo-class on an ancestor or sibling never \
                              matches on the desktop; rule ignored there"
                        .to_string(),
                });
            }
        }
    }
}

fn match_compound(compound: &CompoundSelector, node: &NodeCtx) -> bool {
    let el = node.el;
    if let Some(t) = &compound.tag
        && t != &el.tag
    {
        return false;
    }
    if let Some(id) = &compound.id
        && el.id.as_deref() != Some(id.as_str())
    {
        return false;
    }
    for c in &compound.classes {
        if !el.classes.iter().any(|x| x == c) {
            return false;
        }
    }
    for p in &compound.pseudo_classes {
        if !matches_pseudo(p, node) {
            return false;
        }
    }
    true
}

fn matches_pseudo(p: &PseudoClass, node: &NodeCtx) -> bool {
    let el = node.el;
    let is_root = node.is_root;
    let has_element_children = node.has_element_children;
    let text_body = node.text_body;
    // A state pseudo-class matches in the cascade, which routes what it sets
    // to the runtime to apply only while the element is in that state (the
    // subject side feeds `SubjectPseudo` for that routing). A query knows the
    // element's live states and tests them.
    let in_state = |flag: ElementState| el.state.is_none_or(|s| s.contains(flag));
    match p {
        PseudoClass::Hover => in_state(ElementState::HOVER),
        PseudoClass::Focus => in_state(ElementState::FOCUS),
        PseudoClass::FocusVisible => in_state(ElementState::FOCUS_VISIBLE),
        PseudoClass::Active => in_state(ElementState::ACTIVE),
        PseudoClass::Disabled => in_state(ElementState::DISABLED),
        PseudoClass::Checked => in_state(ElementState::CHECKED),
        PseudoClass::Selected => in_state(ElementState::SELECTED),
        PseudoClass::DragOver => in_state(ElementState::DRAG_OVER),
        PseudoClass::Root => is_root || el.tag == "root",
        PseudoClass::FirstChild => el.child_index == 1,
        PseudoClass::LastChild => el.child_index == el.sibling_count,
        PseudoClass::OnlyChild => el.sibling_count == 1,
        PseudoClass::Empty => {
            let no_text = text_body.is_none_or(|s| s.trim().is_empty());
            !has_element_children && no_text
        }
        PseudoClass::NthChild(anb) => anb.matches(el.child_index),
        // Selectors-4: the argument of `:is()` / `:where()` / `:not()` is
        // a full complex-selector list whose subject is this element, so
        // each argument runs back through the matcher with this node's
        // own ancestor / sibling context. `.a:not(.b > .a)` therefore
        // asks whether the element is a child of `.b`, not merely
        // whether it carries `.b`.
        PseudoClass::Is(args) => args.iter().any(|s| match_selector(s, node).is_some()),
        PseudoClass::Where(args) => args.iter().any(|s| match_selector(s, node).is_some()),
        PseudoClass::Not(args) => !args.iter().any(|s| match_selector(s, node).is_some()),
    }
}

// ---------------------------------------------------------------------------
// Public query surface (read side of the dynamic DOM API)
// ---------------------------------------------------------------------------

/// Parse a CSS selector list (`"#save, .row > .cell"`) into a
/// [`SelectorBuf`] chain. The stylesheet front-end parses every rule's
/// selector through this, and the runtime query engine (`query(sel)`)
/// parses a script's, so both speak one selector grammar.
///
/// The grammar is the Selectors-4 subset Lumen implements: tag / `#id` /
/// `.class` / pseudo-classes, descendant / `>` / `+` / `~` combinators,
/// `:is()` / `:where()` / `:not()` / `:nth-child()` nesting, and a
/// trailing `::placeholder`. Errors return a message string.
pub fn parse_selector_list(src: &str) -> Result<Vec<SelectorBuf>, String> {
    sel_parse_list(src, 0)
}

/// Test whether `sel` matches `subject`, consulting `ancestors`
/// (root-first, the same order [`RestyleWalk::new`] takes) for
/// descendant / child combinators. Wraps the cascade matcher
/// ([`match_selector`]) so `query()` and traversal share the exact match
/// semantics of the live cascade.
///
/// Sibling combinators (`+`, `~`) walk `subject.siblings` and each
/// ancestor's; without them a selector with a sibling step never matches.
/// `:empty` reads `subject.has_element_children` and `subject.text`.
pub fn selector_matches(
    sel: &SelectorBuf,
    subject: &AncestorInfo,
    ancestors: &[AncestorInfo],
) -> bool {
    let me = subject.to_ref();
    let parents: Vec<ElementRef> = ancestors.iter().map(AncestorInfo::to_ref).collect();
    let is_root = ancestors.is_empty();
    let ctx = NodeCtx {
        el: &me,
        ancestors: &parents,
        siblings: me.siblings.as_deref(),
        sibling_index: me.sibling_index(),
        has_element_children: subject.has_element_children,
        text_body: subject.text.as_deref(),
        is_root,
    };
    // A pseudo-element is a part of an element, not an element, so a query
    // for one finds nothing, as `querySelector` does.
    if sel
        .chain
        .last()
        .is_some_and(|(_, c)| c.pseudo_element.is_some())
    {
        return false;
    }
    match_selector(sel, &ctx).is_some()
}

/// Selector-nesting depth cap for `:is()` / `:where()` / `:not()`. Past
/// it the parser returns an error rather than recursing further: the
/// recursion is unbounded on hostile input, and a stack overflow is a
/// SIGSEGV, not a catchable panic.
const SELECTOR_MAX_NEST_DEPTH: u32 = 32;

fn sel_parse_list(src: &str, depth: u32) -> Result<Vec<SelectorBuf>, String> {
    if depth > SELECTOR_MAX_NEST_DEPTH {
        return Err(format!(
            "css: selector nesting (:not/:is/:where) exceeded depth {SELECTOR_MAX_NEST_DEPTH}"
        ));
    }
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return Err("css: empty selector".into());
    }
    let mut out = Vec::new();
    for piece in split_top_level_commas(trimmed) {
        let p = piece.trim();
        if p.is_empty() {
            return Err("css: empty selector in list".into());
        }
        out.push(sel_parse_one(p, depth)?);
    }
    Ok(out)
}

fn sel_parse_one(src: &str, depth: u32) -> Result<SelectorBuf, String> {
    let tokens = sel_tokenize(src)?;
    if tokens.is_empty() {
        return Err(format!("css: empty selector '{src}'"));
    }
    let mut chain: Vec<(Combinator, CompoundSelector)> = Vec::new();
    let mut pending = Combinator::Subject;
    let mut i = 0usize;
    loop {
        while matches!(tokens.get(i), Some(SelTok::Whitespace)) {
            i += 1;
        }
        if i >= tokens.len() {
            break;
        }
        let (compound, consumed) = sel_read_compound(&tokens[i..], depth)?;
        if compound.tag.is_none()
            && compound.id.is_none()
            && compound.classes.is_empty()
            && compound.pseudo_classes.is_empty()
            && compound.pseudo_element.is_none()
        {
            return Err(format!("css: empty compound in '{src}'"));
        }
        if compound.pseudo_element.is_some() {
            if depth > 0 {
                return Err(format!(
                    "css: a pseudo-element cannot sit inside :is(), :where() or :not() in '{src}'"
                ));
            }
            if tokens[i + consumed..]
                .iter()
                .any(|t| !matches!(t, SelTok::Whitespace))
            {
                return Err(format!(
                    "css: a pseudo-element ends its selector; nothing may follow it in '{src}'"
                ));
            }
        }
        chain.push((pending, compound));
        i += consumed;
        let mut ws_seen = false;
        while matches!(tokens.get(i), Some(SelTok::Whitespace)) {
            ws_seen = true;
            i += 1;
        }
        if i >= tokens.len() {
            break;
        }
        pending = match tokens.get(i) {
            Some(SelTok::ChildCombinator) => {
                i += 1;
                Combinator::Child
            }
            Some(SelTok::AdjacentSibling) => {
                i += 1;
                Combinator::AdjacentSibling
            }
            Some(SelTok::GeneralSibling) => {
                i += 1;
                Combinator::GeneralSibling
            }
            _ if ws_seen => Combinator::Descendant,
            _ => Combinator::Descendant,
        };
        while matches!(tokens.get(i), Some(SelTok::Whitespace)) {
            i += 1;
        }
    }
    if chain.is_empty() {
        return Err(format!("css: empty selector '{src}'"));
    }
    Ok(SelectorBuf { chain })
}

#[derive(Debug, Clone)]
enum SelTok {
    Whitespace,
    Tag(String),
    Class(String),
    Id(String),
    Pseudo(String, Option<String>),
    PseudoElement(PseudoElement),
    ChildCombinator,
    AdjacentSibling,
    GeneralSibling,
}

fn sel_tokenize(src: &str) -> Result<Vec<SelTok>, String> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => {
                out.push(SelTok::Whitespace);
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'>' => {
                out.push(SelTok::ChildCombinator);
                i += 1;
            }
            b'+' => {
                out.push(SelTok::AdjacentSibling);
                i += 1;
            }
            b'~' => {
                out.push(SelTok::GeneralSibling);
                i += 1;
            }
            b'.' => {
                i += 1;
                let s = sel_read_ident(bytes, &mut i)?;
                out.push(SelTok::Class(s));
            }
            b'#' => {
                i += 1;
                let s = sel_read_ident(bytes, &mut i)?;
                out.push(SelTok::Id(s));
            }
            b':' => {
                i += 1;
                if i < bytes.len() && bytes[i] == b':' {
                    i += 1;
                    let name = sel_read_ident(bytes, &mut i)?;
                    match name.as_str() {
                        "placeholder" => {
                            out.push(SelTok::PseudoElement(PseudoElement::Placeholder))
                        }
                        other => {
                            return Err(format!(
                                "css: pseudo-element '::{other}' not supported (supported: ::placeholder) in '{src}'"
                            ));
                        }
                    }
                    continue;
                }
                let name = sel_read_ident(bytes, &mut i)?;
                let args = if i < bytes.len() && bytes[i] == b'(' {
                    let close = sel_find_matching_paren(&src[i..])
                        .ok_or_else(|| format!("css: unterminated '(' in pseudo ':{name}'"))?;
                    let inner = src[i + 1..i + close].to_string();
                    i += close + 1;
                    Some(inner)
                } else {
                    None
                };
                out.push(SelTok::Pseudo(name, args));
            }
            b'*' => {
                out.push(SelTok::Tag("*".into()));
                i += 1;
            }
            _ if sel_is_ident_start(c) => {
                let s = sel_read_ident(bytes, &mut i)?;
                out.push(SelTok::Tag(s));
            }
            other => {
                return Err(format!(
                    "css: unexpected char '{}' in selector '{src}'",
                    other as char
                ));
            }
        }
    }
    Ok(out)
}

fn sel_is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c == b'-'
}

fn sel_is_ident_cont(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

fn sel_read_ident(bytes: &[u8], i: &mut usize) -> Result<String, String> {
    let start = *i;
    while *i < bytes.len() && sel_is_ident_cont(bytes[*i]) {
        *i += 1;
    }
    if *i == start {
        return Err(format!("css: expected identifier at byte {start}"));
    }
    Ok(std::str::from_utf8(&bytes[start..*i])
        .map_err(|e| format!("css: non-utf8 selector: {e}"))?
        .to_string())
}

fn sel_find_matching_paren(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth: i32 = 0;
    for (i, &c) in bytes.iter().enumerate() {
        match c {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn sel_read_compound(toks: &[SelTok], depth: u32) -> Result<(CompoundSelector, usize), String> {
    let mut out = CompoundSelector::default();
    let mut i = 0;
    while i < toks.len() {
        if out.pseudo_element.is_some()
            && matches!(toks[i], SelTok::Tag(_) | SelTok::Class(_) | SelTok::Id(_))
        {
            return Err("css: a pseudo-element ends its compound; write it last".to_string());
        }
        match &toks[i] {
            SelTok::Tag(t) => {
                if out.tag.is_some() || !out.classes.is_empty() || out.id.is_some() {
                    break;
                }
                out.tag = if t == "*" { None } else { Some(t.clone()) };
                i += 1;
            }
            SelTok::Class(c) => {
                out.classes.push(c.clone());
                i += 1;
            }
            SelTok::Id(id) => {
                out.id = Some(id.clone());
                i += 1;
            }
            SelTok::Pseudo(name, args) => {
                if out.pseudo_element.is_some() {
                    return Err(format!(
                        "css: ':{name}' after a pseudo-element; write the pseudo-class first"
                    ));
                }
                let p = sel_parse_pseudo(name, args.as_deref(), depth)?;
                out.pseudo_classes.push(p);
                i += 1;
            }
            SelTok::PseudoElement(element) => {
                if out.pseudo_element.is_some() {
                    return Err("css: one pseudo-element per selector".to_string());
                }
                out.pseudo_element = Some(*element);
                i += 1;
            }
            _ => break,
        }
    }
    Ok((out, i))
}

fn sel_parse_pseudo(name: &str, args: Option<&str>, depth: u32) -> Result<PseudoClass, String> {
    match name {
        "hover" => sel_no_args(name, args).map(|_| PseudoClass::Hover),
        "focus" => sel_no_args(name, args).map(|_| PseudoClass::Focus),
        "focus-visible" => sel_no_args(name, args).map(|_| PseudoClass::FocusVisible),
        "active" => sel_no_args(name, args).map(|_| PseudoClass::Active),
        "disabled" => sel_no_args(name, args).map(|_| PseudoClass::Disabled),
        "checked" => sel_no_args(name, args).map(|_| PseudoClass::Checked),
        "selected" => sel_no_args(name, args).map(|_| PseudoClass::Selected),
        "drag-over" => sel_no_args(name, args).map(|_| PseudoClass::DragOver),
        "root" => sel_no_args(name, args).map(|_| PseudoClass::Root),
        "first-child" => sel_no_args(name, args).map(|_| PseudoClass::FirstChild),
        "last-child" => sel_no_args(name, args).map(|_| PseudoClass::LastChild),
        "only-child" => sel_no_args(name, args).map(|_| PseudoClass::OnlyChild),
        "empty" => sel_no_args(name, args).map(|_| PseudoClass::Empty),
        "nth-child" => {
            let a = args.ok_or_else(|| "css: :nth-child requires '(an+b)'".to_string())?;
            Ok(PseudoClass::NthChild(sel_parse_anb(a)?))
        }
        "is" => {
            let a = args.ok_or_else(|| "css: :is requires '(selector-list)'".to_string())?;
            Ok(PseudoClass::Is(sel_parse_list(a, depth + 1)?))
        }
        "where" => {
            let a = args.ok_or_else(|| "css: :where requires '(selector-list)'".to_string())?;
            Ok(PseudoClass::Where(sel_parse_list(a, depth + 1)?))
        }
        "not" => {
            let a = args.ok_or_else(|| "css: :not requires '(selector-list)'".to_string())?;
            Ok(PseudoClass::Not(sel_parse_list(a, depth + 1)?))
        }
        other => Err(format!(
            "css: unknown pseudo-class ':{other}' (supported: :hover, :focus, :focus-visible, :active, :disabled, :checked, :selected, :drag-over, :root, :first-child, :last-child, :only-child, :empty, :nth-child, :is, :where, :not)"
        )),
    }
}

fn sel_no_args(name: &str, args: Option<&str>) -> Result<(), String> {
    if args.is_some() {
        Err(format!("css: ':{name}' takes no arguments"))
    } else {
        Ok(())
    }
}

fn sel_parse_anb(src: &str) -> Result<AnB, String> {
    let s = src.trim().to_ascii_lowercase();
    match s.as_str() {
        "odd" => return Ok(AnB { a: 2, b: 1 }),
        "even" => return Ok(AnB { a: 2, b: 0 }),
        _ => {}
    }
    if let Some(idx) = s.find('n') {
        let a_part = s[..idx].trim();
        let b_part = s[idx + 1..].trim();
        let a = if a_part.is_empty() || a_part == "+" {
            1
        } else if a_part == "-" {
            -1
        } else {
            a_part
                .parse::<i32>()
                .map_err(|e| format!("css: bad :nth-child a-coefficient '{a_part}': {e}"))?
        };
        let b = if b_part.is_empty() {
            0
        } else {
            let bp = b_part.replace(' ', "");
            bp.parse::<i32>()
                .map_err(|e| format!("css: bad :nth-child b-coefficient '{b_part}': {e}"))?
        };
        Ok(AnB { a, b })
    } else {
        let b = s
            .parse::<i32>()
            .map_err(|e| format!("css: bad :nth-child '{s}': {e}"))?;
        Ok(AnB { a: 0, b })
    }
}

/// Inline-set fields (origin: inline) beat CSS. Restore any field the
/// inline snapshot had populated.
fn restore_inline_origin(target: &mut Attributes, inline: &Attributes) {
    overlay_set_fields(target, inline);
}

/// Copy every style field `src` sets onto `target`, leaving the fields
/// `src` leaves unset as they are.
///
/// Every property the cascade can write is listed here, and both the
/// inline-origin restore and the restyle copy-back go through it, so
/// "markup beats CSS" and "a restyle reaches what the first resolution
/// reached" hold for the whole attribute surface rather than for two
/// lists that drift apart.
fn overlay_set_fields(target: &mut Attributes, inline: &Attributes) {
    if inline.flex.is_some() {
        target.flex = inline.flex;
    }
    if inline.width.is_some() {
        target.width = inline.width;
    }
    if inline.height.is_some() {
        target.height = inline.height;
    }
    if inline.bg.is_some() {
        target.bg = inline.bg.clone();
    }
    if inline.image_rendering.is_some() {
        target.image_rendering = inline.image_rendering;
    }
    if inline.cursor.is_some() {
        target.cursor = inline.cursor.clone();
    }
    if inline.pointer_events.is_some() {
        target.pointer_events = inline.pointer_events;
    }
    if inline.radius.is_some() {
        target.radius = inline.radius;
    }
    if inline.padding.is_some() {
        target.padding = inline.padding;
    }
    if inline.margin.is_some() {
        target.margin = inline.margin;
    }
    if inline.text_color.is_some() {
        target.text_color = inline.text_color;
    }
    if inline.selection_color.is_some() {
        target.selection_color = inline.selection_color;
    }
    if inline.caret_color.is_some() {
        target.caret_color = inline.caret_color;
    }
    if inline.selection_text_color.is_some() {
        target.selection_text_color = inline.selection_text_color;
    }
    if inline.placeholder_style.is_some() {
        target.placeholder_style = inline.placeholder_style.clone();
    }
    if inline.hover_bg.is_some() {
        target.hover_bg = inline.hover_bg;
    }
    if inline.scroll.is_some() {
        target.scroll = inline.scroll;
    }
    if inline.sensitivity.is_some() {
        target.sensitivity = inline.sensitivity;
    }
    if inline.inertia.is_some() {
        target.inertia = inline.inertia;
    }
    if inline.tab_index.is_some() {
        target.tab_index = inline.tab_index;
    }
    if inline.press_bg.is_some() {
        target.press_bg = inline.press_bg;
    }
    if inline.font_size.is_some() {
        target.font_size = inline.font_size;
    }
    if inline.font_family.is_some() {
        target.font_family = inline.font_family.clone();
    }
    if inline.font_weight.is_some() {
        target.font_weight = inline.font_weight;
    }
    if inline.knob_color.is_some() {
        target.knob_color = inline.knob_color;
    }
    if inline.radius_corners.is_some() {
        target.radius_corners = inline.radius_corners;
    }
    if inline.gap.is_some() {
        target.gap = inline.gap;
    }
    if inline.gap_row.is_some() {
        target.gap_row = inline.gap_row;
    }
    if inline.gap_column.is_some() {
        target.gap_column = inline.gap_column;
    }
    if inline.display.is_some() {
        target.display = inline.display;
    }
    if inline.grid_template.is_some() {
        target.grid_template = inline.grid_template.clone();
    }
    if inline.grid_row.is_some() {
        target.grid_row = inline.grid_row;
    }
    if inline.grid_column.is_some() {
        target.grid_column = inline.grid_column;
    }
    if inline.align_self.is_some() {
        target.align_self = inline.align_self;
    }
    if inline.justify_items.is_some() {
        target.justify_items = inline.justify_items;
    }
    if inline.justify_self.is_some() {
        target.justify_self = inline.justify_self;
    }
    if inline.grow.is_some() {
        target.grow = inline.grow;
    }
    if inline.align.is_some() {
        target.align = inline.align;
    }
    if inline.justify.is_some() {
        target.justify = inline.justify;
    }
    if inline.text_align.is_some() {
        target.text_align = inline.text_align;
    }
    if inline.focus_outline.is_some() {
        target.focus_outline = inline.focus_outline;
    }
    if inline.border_width.is_some() {
        target.border_width = inline.border_width;
    }
    if inline.border_color.is_some() {
        target.border_color = inline.border_color;
    }
    if inline.border_style.is_some() {
        target.border_style = inline.border_style;
    }
    if inline.box_sizing.is_some() {
        target.box_sizing = inline.box_sizing;
    }
    if inline.hover_border.is_some() {
        target.hover_border = inline.hover_border;
    }
    if inline.focus_border.is_some() {
        target.focus_border = inline.focus_border;
    }
    if inline.shrink.is_some() {
        target.shrink = inline.shrink;
    }
    if inline.basis.is_some() {
        target.basis = inline.basis;
    }
    if inline.flex_wrap.is_some() {
        target.flex_wrap = inline.flex_wrap;
    }
    if inline.align_content.is_some() {
        target.align_content = inline.align_content;
    }
    if inline.z_index.is_some() {
        target.z_index = inline.z_index;
    }
    if inline.gap_pct.is_some() {
        target.gap_pct = inline.gap_pct;
    }
    if inline.gap_row_pct.is_some() {
        target.gap_row_pct = inline.gap_row_pct;
    }
    if inline.gap_column_pct.is_some() {
        target.gap_column_pct = inline.gap_column_pct;
    }
    if inline.text_wrap.is_some() {
        target.text_wrap = inline.text_wrap;
    }
    if inline.max_lines.is_some() {
        target.max_lines = inline.max_lines;
    }
    if inline.position.is_some() {
        target.position = inline.position;
    }
    if inline.inset.is_some() {
        target.inset = inline.inset;
    }
    if inline.min_width.is_some() {
        target.min_width = inline.min_width;
    }
    if inline.min_height.is_some() {
        target.min_height = inline.min_height;
    }
    if inline.max_width.is_some() {
        target.max_width = inline.max_width;
    }
    if inline.max_height.is_some() {
        target.max_height = inline.max_height;
    }
    if inline.aspect_ratio.is_some() {
        target.aspect_ratio = inline.aspect_ratio;
    }
    if inline.zoom.is_some() {
        target.zoom = inline.zoom;
    }
    if inline.opacity.is_some() {
        target.opacity = inline.opacity;
    }
    if inline.transform.is_some() {
        target.transform = inline.transform.clone();
    }
    if inline.translate.is_some() {
        target.translate = inline.translate;
    }
    if inline.rotate.is_some() {
        target.rotate = inline.rotate;
    }
    if inline.scale.is_some() {
        target.scale = inline.scale;
    }
    if inline.transform_origin.is_some() {
        target.transform_origin = inline.transform_origin;
    }
    if inline.image_fit.is_some() {
        target.image_fit = inline.image_fit;
    }
    if inline.bg_fit.is_some() {
        target.bg_fit = inline.bg_fit;
    }
    if inline.mask_image.is_some() {
        target.mask_image = inline.mask_image.clone();
    }
    if inline.mask_size.is_some() {
        target.mask_size = inline.mask_size;
    }
    if inline.mask_repeat.is_some() {
        target.mask_repeat = inline.mask_repeat;
    }
    if inline.mask_position.is_some() {
        target.mask_position = inline.mask_position;
    }
    if inline.type_role.is_some() {
        target.type_role = inline.type_role.clone();
    }
    if inline.draggable {
        target.draggable = true;
    }
    if !inline.shadows.is_empty() {
        target.shadows = inline.shadows.clone();
    }
    if !inline.transitions.is_empty() {
        target.transitions = inline.transitions.clone();
    }
    if inline.transition_property.is_some() {
        target.transition_property = inline.transition_property.clone();
    }
    if inline.transition_duration.is_some() {
        target.transition_duration = inline.transition_duration.clone();
    }
    if inline.transition_timing.is_some() {
        target.transition_timing = inline.transition_timing.clone();
    }
    // A page's runtime stores no motion (see `is_motion_property`).
    #[cfg(not(target_arch = "wasm32"))]
    if !inline.animation.is_empty() {
        target.animation.overlay(&inline.animation);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if inline.state_animations != Default::default() {
        let (t, i) = (&mut target.state_animations, &inline.state_animations);
        t.hover.overlay(&i.hover);
        t.focus.overlay(&i.focus);
        t.focus_visible.overlay(&i.focus_visible);
        t.active.overlay(&i.active);
        t.drag_over.overlay(&i.drag_over);
        t.disabled.overlay(&i.disabled);
    }
    for name in &inline.important {
        if !target.important.contains(name) {
            target.important.push(name.clone());
        }
    }
    if inline.scrollbar_color.is_some() {
        target.scrollbar_color = inline.scrollbar_color;
    }
    if inline.scrollbar_width.is_some() {
        target.scrollbar_width = inline.scrollbar_width;
    }
    if inline.overflow.is_some() {
        target.overflow = inline.overflow;
    }
    if inline.overflow_x.is_some() {
        target.overflow_x = inline.overflow_x;
    }
    if inline.overflow_y.is_some() {
        target.overflow_y = inline.overflow_y;
    }
    if inline.line_height.is_some() {
        target.line_height = inline.line_height;
    }
    if inline.text_overflow.is_some() {
        target.text_overflow = inline.text_overflow;
    }
    if inline.layout_boundary {
        target.layout_boundary = true;
    }
    if inline.border_color_top.is_some() {
        target.border_color_top = inline.border_color_top;
    }
    if inline.border_color_right.is_some() {
        target.border_color_right = inline.border_color_right;
    }
    if inline.border_color_bottom.is_some() {
        target.border_color_bottom = inline.border_color_bottom;
    }
    if inline.border_color_left.is_some() {
        target.border_color_left = inline.border_color_left;
    }
    if inline.outline_offset.is_some() {
        target.outline_offset = inline.outline_offset;
    }
    if inline.focus_visible_outline.is_some() {
        target.focus_visible_outline = inline.focus_visible_outline;
    }
    if inline.caret_width.is_some() {
        target.caret_width = inline.caret_width;
    }
    if inline.caret_blink_ms.is_some() {
        target.caret_blink_ms = inline.caret_blink_ms;
    }
    if inline.password_character.is_some() {
        target.password_character = inline.password_character;
    }
    if inline.knob_inset.is_some() {
        target.knob_inset = inline.knob_inset;
    }
    if inline.thumb_size.is_some() {
        target.thumb_size = inline.thumb_size;
    }
    if inline.popup_gap.is_some() {
        target.popup_gap = inline.popup_gap;
    }
    if inline.position_area.is_some() {
        target.position_area = inline.position_area;
    }
    if inline.position_try.is_some() {
        target.position_try = inline.position_try;
    }
    if inline.disabled_opacity_default.is_some() {
        target.disabled_opacity_default = inline.disabled_opacity_default;
    }
    if inline.progress_duration.is_some() {
        target.progress_duration = inline.progress_duration;
    }
    if inline.progress_chunk.is_some() {
        target.progress_chunk = inline.progress_chunk;
    }
    if inline.scrollbar_thickness.is_some() {
        target.scrollbar_thickness = inline.scrollbar_thickness;
    }
    if inline.scrollbar_thickness_thin.is_some() {
        target.scrollbar_thickness_thin = inline.scrollbar_thickness_thin;
    }
    if inline.scrollbar_margin.is_some() {
        target.scrollbar_margin = inline.scrollbar_margin;
    }
    if inline.scrollbar_min_thumb.is_some() {
        target.scrollbar_min_thumb = inline.scrollbar_min_thumb;
    }
    if inline.scrollbar_track_hover.is_some() {
        target.scrollbar_track_hover = inline.scrollbar_track_hover;
    }
    if inline.scrollbar_hover_boost.is_some() {
        target.scrollbar_hover_boost = inline.scrollbar_hover_boost;
    }
    if inline.scrollbar_fade_delay_ms.is_some() {
        target.scrollbar_fade_delay_ms = inline.scrollbar_fade_delay_ms;
    }
    if inline.scrollbar_fade_duration_ms.is_some() {
        target.scrollbar_fade_duration_ms = inline.scrollbar_fade_duration_ms;
    }
    // State slots (`:hover` / `:active` / `:focus` / `:focus-visible` /
    // `:checked` / `:selected` / `:disabled` / `:drag-over`). Markup can
    // write `hover-bg` / `press-bg` / `focus-outline` directly; the rest
    // are reachable only from CSS today, and are listed so a future
    // inline spelling inherits the same precedence.
    if inline.hover_text_color.is_some() {
        target.hover_text_color = inline.hover_text_color;
    }
    if inline.active_text_color.is_some() {
        target.active_text_color = inline.active_text_color;
    }
    if inline.focus_text_color.is_some() {
        target.focus_text_color = inline.focus_text_color;
    }
    if inline.focus_visible_text_color.is_some() {
        target.focus_visible_text_color = inline.focus_visible_text_color;
    }
    if inline.disabled_text_color.is_some() {
        target.disabled_text_color = inline.disabled_text_color;
    }
    if inline.drag_over_text_color.is_some() {
        target.drag_over_text_color = inline.drag_over_text_color;
    }
    if inline.hover_opacity.is_some() {
        target.hover_opacity = inline.hover_opacity;
    }
    if inline.active_opacity.is_some() {
        target.active_opacity = inline.active_opacity;
    }
    if inline.focus_opacity.is_some() {
        target.focus_opacity = inline.focus_opacity;
    }
    if inline.focus_visible_opacity.is_some() {
        target.focus_visible_opacity = inline.focus_visible_opacity;
    }
    if inline.disabled_opacity.is_some() {
        target.disabled_opacity = inline.disabled_opacity;
    }
    if inline.drag_over_opacity.is_some() {
        target.drag_over_opacity = inline.drag_over_opacity;
    }
    if inline.hover_shadows.is_some() {
        target.hover_shadows = inline.hover_shadows.clone();
    }
    if inline.active_shadows.is_some() {
        target.active_shadows = inline.active_shadows.clone();
    }
    if inline.focus_shadows.is_some() {
        target.focus_shadows = inline.focus_shadows.clone();
    }
    if inline.focus_visible_shadows.is_some() {
        target.focus_visible_shadows = inline.focus_visible_shadows.clone();
    }
    if inline.disabled_shadows.is_some() {
        target.disabled_shadows = inline.disabled_shadows.clone();
    }
    if inline.drag_over_shadows.is_some() {
        target.drag_over_shadows = inline.drag_over_shadows.clone();
    }
    if inline.checked_bg.is_some() {
        target.checked_bg = inline.checked_bg;
    }
    if inline.selected_bg.is_some() {
        target.selected_bg = inline.selected_bg;
    }
    if inline.disabled_bg.is_some() {
        target.disabled_bg = inline.disabled_bg;
    }
    if inline.drag_over_bg.is_some() {
        target.drag_over_bg = inline.drag_over_bg;
    }
}

/// Resolve a detached element (one with no ancestors to hand it a scope,
/// such as a `<for>` row being built before it joins the tree) against the
/// stylesheet, and write what the cascade resolved over its attributes.
///
/// The element's own declarations ([`Attributes::markup_styles`], then its
/// [`Attributes::inline_style`]) rank above every rule, as they did in the
/// first cascade. Every `--*` property any
/// rule declares seeds the scope, first value wins, so a `var()` still
/// resolves against globals the missing ancestors would have carried. A
/// property no rule and no declaration sets keeps the value `el` already
/// had: the element's place in the tree decides the rest, and the restyle
/// that runs once it is in place resolves it whole.
pub fn reapply_detached(el: &mut Element, css: &Stylesheet, media: &MediaContext) {
    let mut seed = Scope::default();
    for rule in &css.rules {
        for decl in &rule.declarations {
            if let Some(name) = decl.name.strip_prefix("--") {
                seed.vars
                    .entry(name.to_string())
                    .or_insert_with(|| decl.value.clone());
            }
        }
    }
    let node = AncestorInfo::new(
        el.tag.clone(),
        el.attrs.classes.clone(),
        el.attrs.id.clone(),
    )
    .with_content(!el.children.is_empty(), el.attrs.text.clone())
    .with_declarations(
        el.attrs
            .markup_styles
            .iter()
            .chain(&el.attrs.inline_style)
            .cloned()
            .collect(),
    );
    let mut walk = RestyleWalk {
        css,
        media: *media,
        parents: Vec::new(),
        scopes: vec![seed],
        last: None,
        warnings: Vec::new(),
    };
    let resolved = walk.resolve(&node);
    overlay_set_fields(&mut el.attrs, &resolved);
}

/// Where an element sits among its element siblings. The structural
/// pseudo-classes (`:first-child`, `:last-child`, `:only-child`,
/// `:nth-child()`) are decided from this, so a caller that re-runs the
/// cascade for a single element has to supply it: a wrong position is a
/// rule matching the wrong sibling, not a rule that quietly fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SiblingPosition {
    /// 1-based position among element siblings.
    pub child_index: i32,
    /// Total element siblings, self included.
    pub sibling_count: i32,
}

impl SiblingPosition {
    /// Position `child_index` of `sibling_count`, both 1-based.
    pub fn new(child_index: i32, sibling_count: i32) -> Self {
        Self {
            child_index,
            sibling_count,
        }
    }
}

impl Default for SiblingPosition {
    /// An only child. This is the position of a document root, and the
    /// honest answer for a caller with no sibling information at all.
    fn default() -> Self {
        Self::new(1, 1)
    }
}

/// The element siblings sharing one parent, in document order: what a `+`
/// or `~` step walks leftwards through. Built once per parent and shared by
/// every child of it.
#[derive(Clone)]
pub struct Siblings(Rc<[ElementRef]>);

impl Siblings {
    /// The siblings' identities, `(tag, classes, id)` in document order.
    pub fn new(items: impl IntoIterator<Item = (String, Vec<String>, Option<String>)>) -> Self {
        let items: Vec<(String, Vec<String>, Option<String>)> = items.into_iter().collect();
        let count = items.len() as i32;
        Self(
            items
                .into_iter()
                .enumerate()
                .map(|(i, (tag, classes, id))| ElementRef {
                    tag,
                    classes,
                    id,
                    child_index: i as i32 + 1,
                    sibling_count: count,
                    siblings: None,
                    state: None,
                })
                .collect(),
        )
    }
}

impl std::fmt::Debug for Siblings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|s| (&s.tag, &s.classes, &s.id)))
            .finish()
    }
}

/// One element of a live tree as the cascade sees it: what selectors match
/// on, and what the element itself declares. The runtime builds these from
/// an entity's components to re-resolve it, and to walk the ancestors of
/// the element a selector query or `computed_style` asks about.
#[derive(Debug, Clone)]
pub struct AncestorInfo {
    /// Markup tag (`root`, `tile`, ...). Empty for a plain layout
    /// container that carries no `LumenTag`; such an ancestor then
    /// matches only tagless compound selectors, which is correct.
    pub tag: String,
    /// Class list assigned in markup via `class="..."`.
    pub classes: Vec<String>,
    /// Stable `id="..."`, if any.
    pub id: Option<String>,
    /// 1-based position among element siblings. Defaults to 1 when the
    /// caller can't cheaply supply it - `:first-child` / `:nth-child`
    /// on ancestors then match conservatively.
    pub child_index: i32,
    /// Total sibling count including self. Defaults to 1.
    pub sibling_count: i32,
    /// Every element sibling, self included, for `+` / `~`. `None` makes
    /// those steps fail rather than guess.
    pub siblings: Option<Siblings>,
    /// Whether the element has element children, for `:empty`.
    pub has_element_children: bool,
    /// The element's own text, for `:empty`.
    pub text: Option<String>,
    /// What the element declares about itself, `(property, value)` in the
    /// order they apply: its markup's styling attributes, then what a
    /// script set with `set_style`. These outrank every rule.
    pub declarations: Vec<(String, String)>,
    /// The element's live states, which a query's state pseudo-classes test.
    /// `None` for the cascade, where they match and the runtime applies what
    /// they set while the state holds.
    pub state: Option<ElementState>,
}

impl AncestorInfo {
    /// Construct from tag / classes / id with sibling position defaulted
    /// to `1 of 1`, element children assumed and no declarations of its
    /// own. The `with_*` builders fill in the rest when the caller has it.
    pub fn new(tag: impl Into<String>, classes: Vec<String>, id: Option<String>) -> Self {
        Self {
            tag: tag.into(),
            classes,
            id,
            child_index: 1,
            sibling_count: 1,
            siblings: None,
            has_element_children: true,
            text: None,
            declarations: Vec::new(),
            state: None,
        }
    }

    /// Builder: set the sibling position, for `:nth-child` /
    /// `:first-child` ancestor matching.
    pub fn with_position(mut self, position: SiblingPosition) -> Self {
        self.child_index = position.child_index;
        self.sibling_count = position.sibling_count;
        self
    }

    /// Builder: set the sibling list, for `+` / `~`.
    pub fn with_siblings(mut self, siblings: Option<Siblings>) -> Self {
        self.siblings = siblings;
        self
    }

    /// Builder: say whether the element has element children and what text
    /// it holds, for `:empty`.
    pub fn with_content(mut self, has_element_children: bool, text: Option<String>) -> Self {
        self.has_element_children = has_element_children;
        self.text = text;
        self
    }

    /// Builder: set what the element declares about itself.
    pub fn with_declarations(mut self, declarations: Vec<(String, String)>) -> Self {
        self.declarations = declarations;
        self
    }

    /// Builder: set the element's live states, so a state pseudo-class
    /// matches only while the element is in that state.
    pub fn with_state(mut self, state: ElementState) -> Self {
        self.state = Some(state);
        self
    }

    fn to_ref(&self) -> ElementRef {
        ElementRef {
            tag: self.tag.clone(),
            classes: self.classes.clone(),
            id: self.id.clone(),
            child_index: self.child_index,
            sibling_count: self.sibling_count,
            siblings: self.siblings.as_ref().map(|s| s.0.clone()),
            state: self.state,
        }
    }
}

/// A walk down a live tree that resolves each element from scratch: from
/// its identity, its place in the tree, and what it declares about itself,
/// against the stylesheet. It is the first cascade's walk over the document,
/// one element at a time, so an element resolved here comes out as it did
/// then, and a property nothing sets any more is unset.
///
/// Resolve an element, [`enter`](Self::enter) it to resolve its children,
/// and [`leave`](Self::leave) it after. Each child sees the custom
/// properties and inherited text its parent resolved, and ancestor
/// selectors match on the chain entered so far.
pub struct RestyleWalk<'a> {
    css: &'a Stylesheet,
    media: MediaContext,
    /// The elements entered, root-first.
    parents: Vec<ElementRef>,
    /// What each level hands down; the last is the current one's.
    scopes: Vec<Scope>,
    /// The element resolved last, and the scope its children inherit.
    last: Option<(ElementRef, Scope)>,
    warnings: Vec<CssWarning>,
}

impl<'a> RestyleWalk<'a> {
    /// A walk whose next element is a child of `ancestors` (root-first);
    /// with none, the next element is a document root. Each ancestor is
    /// resolved on the way down, so the scope it hands on is the one the
    /// first cascade handed on.
    pub fn new(css: &'a Stylesheet, media: &'a MediaContext, ancestors: &[AncestorInfo]) -> Self {
        let mut walk = Self {
            css,
            media: *media,
            parents: Vec::with_capacity(ancestors.len() + 8),
            scopes: vec![Scope::default()],
            last: None,
            warnings: Vec::new(),
        };
        for ancestor in ancestors {
            walk.resolve(ancestor);
            walk.enter();
        }
        walk
    }

    /// Resolve `node`, a child of the element entered last.
    ///
    /// The result holds the element's identity and every style property
    /// the cascade gave it, and nothing else.
    pub fn resolve(&mut self, node: &AncestorInfo) -> Attributes {
        let mut attrs = Attributes {
            classes: node.classes.clone(),
            id: node.id.clone(),
            ..Default::default()
        };
        let ctx = format!("<{}>", node.tag);
        let deferred =
            apply_own_declarations(&ctx, &node.declarations, &mut attrs, &mut self.warnings);
        let me = node.to_ref();
        let scope = cascade_one(
            &mut attrs,
            self.css,
            &self.media,
            self.scopes.last().expect("a walk always has a scope"),
            &self.parents,
            &me,
            node.has_element_children,
            node.text.as_deref(),
            &OwnDeclarations {
                ctx: &ctx,
                declarations: &deferred,
            },
            &mut self.warnings,
        );
        self.last = Some((me, scope));
        attrs
    }

    /// The media `@media` rules match against from here on.
    pub fn media(&self) -> MediaContext {
        self.media
    }

    /// Match `@media` rules against `media` from the next element on: what a
    /// walk entering a subtree shown in another window, at another width,
    /// does, and restores on the way out.
    pub fn set_media(&mut self, media: MediaContext) {
        self.media = media;
    }

    /// `node`'s starting style: what it resolves to with the rules inside
    /// `@starting-style` matching too. What an element entering the tree
    /// transitions from. Resolve the element itself after this, with
    /// [`Self::resolve`], before entering it.
    pub fn resolve_starting(&mut self, node: &AncestorInfo) -> Attributes {
        let media = self.media;
        self.media.starting_style = true;
        let attrs = self.resolve(node);
        self.media = media;
        attrs
    }

    /// Descend into the element resolved last.
    pub fn enter(&mut self) {
        let (me, scope) = self
            .last
            .take()
            .expect("enter() follows the resolve() of the element entered");
        self.parents.push(me);
        self.scopes.push(scope);
    }

    /// Climb back out of the element entered last.
    pub fn leave(&mut self) {
        self.parents.pop();
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
        self.last = None;
    }

    /// The declarations skipped so far, deduplicated, emptying the list.
    pub fn take_warnings(&mut self) -> Vec<CssWarning> {
        let mut seen = std::collections::HashSet::new();
        let mut out = std::mem::take(&mut self.warnings);
        out.retain(|w| seen.insert((w.selector.clone(), w.property.clone(), w.message.clone())));
        out
    }
}

/// Resolve one element of a live tree from scratch, given its ancestors
/// root-first; see [`RestyleWalk`]. What the dynamic DOM's
/// `computed_style` answers with.
pub fn resolve_element(
    node: &AncestorInfo,
    css: &Stylesheet,
    media: &MediaContext,
    ancestors: &[AncestorInfo],
) -> Attributes {
    RestyleWalk::new(css, media, ancestors).resolve(node)
}

/// Apply one inline-style declaration (`element.style` layer) onto
/// `attrs`, overriding whatever the stylesheet cascade resolved. A restyle
/// passes these to [`RestyleWalk`] after the markup's own, so an inline
/// value beats every author / UA rule, mirroring DOM inline-style
/// precedence.
/// Returns `Ok(true)` when the property was recognized and applied,
/// `Ok(false)` for an unknown property (ignored), `Err` for an
/// unparseable value.
pub fn apply_inline_declaration(
    name: &str,
    value: &str,
    attrs: &mut Attributes,
) -> Result<bool, ParseError> {
    apply_declaration("inline-style", name, value, attrs)
}

/// Give an element a style as its markup would: the value lands in `attrs`,
/// and the declaration joins [`Attributes::markup_styles`] under the
/// spelling the cascade files it under.
///
/// For the boxes a compiler builds itself (the parts of a `<dropdown>` or a
/// `<menu>`, a page's gate) rather than ones an author wrote. The record is
/// what a restyle rebuilds an element's markup tier from, so a value written
/// into an `Attributes` field alone is gone the first time a class, a theme
/// or a breakpoint re-resolves the element. Returns what
/// [`apply_inline_declaration`] returns; nothing is recorded unless the
/// declaration applied.
pub fn apply_markup_declaration(
    name: &str,
    value: &str,
    attrs: &mut Attributes,
) -> Result<bool, ParseError> {
    let applied = apply_declaration("markup", name, value, attrs)?;
    if applied {
        let property = canonical_style_property(name).unwrap_or(name);
        attrs
            .markup_styles
            .push((property.to_string(), value.to_string()));
    }
    Ok(applied)
}

/// Read one resolved CSS property off `attrs` as a canonical string, for
/// the dynamic DOM `computed_style("prop")` getter. Covers the common
/// layout / paint / text properties; an unmodeled property returns `None`.
/// Colors render as `#rrggbb` / `#rrggbbaa`, lengths as `Npx` / `N%` /
/// `auto`, scalars as their decimal form.
pub fn computed_property(attrs: &Attributes, name: &str) -> Option<String> {
    fn hex(c: &Rgba) -> String {
        let to = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let (r, g, b, a) = (to(c.r), to(c.g), to(c.b), to(c.a));
        if a == 0xff {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        }
    }
    fn len(l: &LengthSpec) -> String {
        match l {
            LengthSpec::Auto => "auto".to_string(),
            LengthSpec::Px(v) => format!("{v}px"),
            LengthSpec::Percent(v) => format!("{v}%"),
        }
    }
    fn edges(e: &Edges) -> String {
        format!("{}px {}px {}px {}px", e.top, e.right, e.bottom, e.left)
    }
    match canonical_property_name(name) {
        "text-color" => attrs.text_color.as_ref().map(hex),
        "selection-color" => attrs.selection_color.as_ref().map(hex),
        "caret-color" => attrs.caret_color.as_ref().map(hex),
        "bg" => attrs.bg.as_ref().and_then(|b| match b {
            BgSpec::Solid(c) => Some(hex(c)),
            BgSpec::Image(path) => Some(format!("url(\"{path}\")")),
            _ => None,
        }),
        "width" => attrs.width.as_ref().map(len),
        "height" => attrs.height.as_ref().map(len),
        "padding" => attrs.padding.as_ref().map(edges),
        "margin" => attrs.margin.as_ref().map(edges),
        "font-size" => attrs.font_size.map(|v| format!("{v}px")),
        "font-weight" => attrs.font_weight.map(|v| v.to_string()),
        "font-family" => attrs.font_family.clone(),
        "text-align" => attrs.text_align.map(|a| match a {
            TextAlignSpec::Start => "start".to_string(),
            TextAlignSpec::Center => "center".to_string(),
            TextAlignSpec::End => "end".to_string(),
        }),
        "opacity" => attrs.opacity.map(|v| v.to_string()),
        "zoom" => attrs.zoom.map(|v| v.to_string()),
        "radius" => attrs.radius.map(|v| format!("{v}px")),
        "image-rendering" => attrs.image_rendering.map(|r| r.keyword().to_string()),
        "cursor" => attrs.cursor.as_ref().map(CursorSpec::to_css),
        "pointer-events" => attrs.pointer_events.map(|p| p.keyword().to_string()),
        _ => None,
    }
}

/// Property names [`computed_style_map`] enumerates for the full-map
/// `computed_style()` getter. Covers the layout / paint / text properties
/// the cascade models; unmodeled CSS properties are absent from the map.
pub const COMPUTED_STYLE_PROPERTIES: &[&str] = &[
    "width",
    "height",
    "padding",
    "margin",
    "bg",
    "text-color",
    "selection-color",
    "caret-color",
    "font-size",
    "font-weight",
    "font-family",
    "text-align",
    "opacity",
    "zoom",
    "radius",
    "image-rendering",
    "cursor",
    "pointer-events",
];

/// Every resolved property in [`COMPUTED_STYLE_PROPERTIES`] that the
/// cascade set on `attrs`, as `(name, value)` pairs: the full-map form
/// of [`computed_property`] backing the dynamic DOM `computed_style()`
/// getter. An inspection call, not a per-frame path.
pub fn computed_style_map(attrs: &Attributes) -> Vec<(String, String)> {
    COMPUTED_STYLE_PROPERTIES
        .iter()
        .filter_map(|&p| computed_property(attrs, p).map(|v| (p.to_string(), v)))
        .collect()
}

/// The names a browser knows a Lumen element by.
///
/// Two things Lumen spells in the selector itself have no browser
/// equivalent: an element's tag, which survives into the document only as
/// a class, and the four states no CSS pseudo-class covers. The web target
/// owns both names, and this crate must not depend on it, so
/// [`selector_to_web`] takes them from the caller. Hand it
/// `lumen_html::web_names()` rather than writing the strings out again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebNames<'a> {
    /// Prefix of the class every element carries for its tag: with
    /// `lm-`, a `<row>` is `.lm-row`.
    pub tag_class_prefix: &'a str,
    /// Attribute mirroring `:selected`.
    pub selected: &'a str,
    /// Attribute mirroring `:checked` on an element that is not a real
    /// HTML checkbox.
    pub checked: &'a str,
    /// Attribute mirroring `:disabled` on an element that takes no HTML
    /// `disabled`.
    pub disabled: &'a str,
    /// Attribute mirroring `:drag-over`.
    pub drag_over: &'a str,
    /// Class of the indicator a `<checkbox>` is drawn with, which is the
    /// element its checked state lands on.
    pub checkbox_part: &'a str,
    /// Class of the indicator a `<radio>` is drawn with.
    pub radio_part: &'a str,
}

/// Which spelling of a selector [`write_selector`] writes.
enum Spelling<'a> {
    /// Lumen's own, as authored.
    Lumen,
    /// The browser's, for the web target.
    Web(WebNames<'a>),
}

/// Serialize a compiled [`SelectorBuf`] back to CSS-ish text for the
/// dynamic DOM `matched_rules()` provenance view. Reconstructs
/// `tag#id.class:pseudo` compounds joined by their combinators. Pseudo
/// arguments (`:nth-child(2n)`, `:is(...)`) render their canonical form.
pub fn selector_to_css(sel: &SelectorBuf) -> String {
    let mut out = String::new();
    write_selector(&mut out, sel, &Spelling::Lumen);
    out
}

/// Serialize a compiled [`SelectorBuf`] as the selector that picks the
/// same elements out of an emitted HTML document.
///
/// Three things change and nothing else does. A tag becomes the class the
/// document carries it as, wrapped in `:where()` so it keeps contributing
/// nothing to specificity: Lumen orders a tag rule under a class rule, and
/// without the wrapper the shift from `row` to `.lm-row` would invert that.
/// The four states the browser has no selector for become the attributes
/// the runtime mirrors them onto. `:checked` and `:disabled` become
/// `:is(<the real one>, <the mirror>)`, because a real checkbox is checked
/// in the browser's own eyes and a `<toggle>` is not.
///
/// A `<checkbox>` and a `<radio>` are two elements here, a row around the
/// control the browser draws, so a selector for one of them says which of
/// the two it means: the checked state moves to the control, the way it
/// routes into the indicator's fill on the desktop, and focus is read
/// through the row, because the browser focuses the control inside it.
///
/// Everything else, structural pseudo-classes and selector-list arguments
/// included, is the same text [`selector_to_css`] writes.
pub fn selector_to_web(sel: &SelectorBuf, names: &WebNames<'_>) -> String {
    let mut out = String::new();
    write_selector(&mut out, sel, &Spelling::Web(*names));
    out
}

fn write_selector(out: &mut String, sel: &SelectorBuf, spelling: &Spelling<'_>) {
    for (comb, comp) in &sel.chain {
        match comb {
            Combinator::Subject => {}
            Combinator::Descendant => out.push(' '),
            Combinator::Child => out.push_str(" > "),
            Combinator::AdjacentSibling => out.push_str(" + "),
            Combinator::GeneralSibling => out.push_str(" ~ "),
        }
        write_compound(out, comp, spelling);
    }
}

fn write_compound(out: &mut String, c: &CompoundSelector, spelling: &Spelling<'_>) {
    // The class of the indicator this compound's tag is drawn with, for the
    // two tags that have one. It is the element the state sits on, and the
    // rest of the compound still describes the row around it.
    let part = match (spelling, c.tag.as_deref()) {
        (Spelling::Web(names), Some("checkbox")) => Some(names.checkbox_part),
        (Spelling::Web(names), Some("radio")) => Some(names.radio_part),
        _ => None,
    };
    if let Some(tag) = &c.tag {
        match spelling {
            Spelling::Lumen => out.push_str(tag),
            Spelling::Web(names) => {
                out.push_str(":where(.");
                out.push_str(names.tag_class_prefix);
                out.push_str(tag);
                out.push(')');
            }
        }
    } else if c.id.is_none() && c.classes.is_empty() && c.pseudo_classes.is_empty() {
        out.push('*');
    }
    if let Some(id) = &c.id {
        out.push('#');
        out.push_str(id);
    }
    for class in &c.classes {
        out.push('.');
        out.push_str(class);
    }
    let (on_control, on_element): (Vec<&PseudoClass>, Vec<&PseudoClass>) = c
        .pseudo_classes
        .iter()
        .partition(|p| part.is_some() && matches!(p, PseudoClass::Checked | PseudoClass::Selected));
    for p in on_element {
        match p {
            // The browser focuses the control, so a rule the desktop draws
            // on the row is read from the row through what is inside it.
            PseudoClass::Focus if part.is_some() => out.push_str(":focus-within"),
            PseudoClass::FocusVisible if part.is_some() => out.push_str(":has(:focus-visible)"),
            _ => write_pseudo(out, p, spelling),
        }
    }
    if let Some(part) = part.filter(|_| !on_control.is_empty()) {
        out.push_str(" > .");
        out.push_str(part);
        for p in on_control {
            write_pseudo(out, p, spelling);
        }
    }
    if let Some(element) = c.pseudo_element {
        out.push_str(pseudo_element_text(element));
    }
}

/// How a pseudo-element is written, which is the same on both targets.
fn pseudo_element_text(element: PseudoElement) -> &'static str {
    match element {
        PseudoElement::Placeholder => "::placeholder",
    }
}

fn write_pseudo(out: &mut String, p: &PseudoClass, spelling: &Spelling<'_>) {
    let names = match spelling {
        Spelling::Lumen => None,
        Spelling::Web(names) => Some(names),
    };
    match p {
        PseudoClass::Hover => out.push_str(":hover"),
        PseudoClass::Focus => out.push_str(":focus"),
        PseudoClass::FocusVisible => out.push_str(":focus-visible"),
        PseudoClass::Active => out.push_str(":active"),
        PseudoClass::Disabled => match names {
            Some(names) => {
                out.push_str(":is(:disabled, [");
                out.push_str(names.disabled);
                out.push_str("])");
            }
            None => out.push_str(":disabled"),
        },
        PseudoClass::Checked => match names {
            Some(names) => {
                out.push_str(":is(:checked, [");
                out.push_str(names.checked);
                out.push_str("])");
            }
            None => out.push_str(":checked"),
        },
        PseudoClass::Selected => match names {
            Some(names) => {
                out.push('[');
                out.push_str(names.selected);
                out.push(']');
            }
            None => out.push_str(":selected"),
        },
        PseudoClass::DragOver => match names {
            Some(names) => {
                out.push('[');
                out.push_str(names.drag_over);
                out.push(']');
            }
            None => out.push_str(":drag-over"),
        },
        PseudoClass::Root => out.push_str(":root"),
        PseudoClass::FirstChild => out.push_str(":first-child"),
        PseudoClass::LastChild => out.push_str(":last-child"),
        PseudoClass::OnlyChild => out.push_str(":only-child"),
        PseudoClass::Empty => out.push_str(":empty"),
        PseudoClass::NthChild(anb) => {
            out.push_str(":nth-child(");
            out.push_str(&anb_to_css(*anb));
            out.push(')');
        }
        PseudoClass::Is(args) => write_pseudo_list(out, ":is(", args, spelling),
        PseudoClass::Where(args) => write_pseudo_list(out, ":where(", args, spelling),
        PseudoClass::Not(args) => write_pseudo_list(out, ":not(", args, spelling),
    }
}

fn write_pseudo_list(out: &mut String, open: &str, args: &[SelectorBuf], spelling: &Spelling<'_>) {
    out.push_str(open);
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write_selector(out, arg, spelling);
    }
    out.push(')');
}

/// `an+b` as CSS writes it: no `n` term when `a` is zero, and a negative
/// `b` written as the subtraction it is rather than as `+-`.
fn anb_to_css(anb: AnB) -> String {
    if anb.a == 0 {
        return anb.b.to_string();
    }
    let sign = if anb.b < 0 { '-' } else { '+' };
    format!("{}n{sign}{}", anb.a, anb.b.unsigned_abs())
}

/// Serialize a [`MediaQuery`] back to the condition text that follows
/// `@media`, the at-rule counterpart of [`selector_to_css`]. Features keep
/// the spelling the parser accepts and are `and`-joined in source order, so
/// the result parses back to the same query.
///
/// A query with no features serializes to `all`: the condition that always
/// matches, which is what [`MediaQuery::matches`] answers for an empty
/// feature list.
pub fn media_query_to_css(mq: &MediaQuery) -> String {
    fn feature(f: &MediaFeature) -> String {
        match f {
            MediaFeature::PrefersColorScheme(v) => {
                let v = match v {
                    ColorSchemePreference::Dark => "dark",
                    ColorSchemePreference::Light => "light",
                    ColorSchemePreference::NoPreference => "no-preference",
                };
                format!("(prefers-color-scheme: {v})")
            }
            MediaFeature::PrefersReducedMotion(v) => {
                let v = match v {
                    MotionPreference::Reduce => "reduce",
                    MotionPreference::NoPreference => "no-preference",
                };
                format!("(prefers-reduced-motion: {v})")
            }
            MediaFeature::PrefersContrast(v) => {
                let v = match v {
                    ContrastPreference::More => "more",
                    ContrastPreference::Less => "less",
                    ContrastPreference::Custom => "custom",
                    ContrastPreference::NoPreference => "no-preference",
                };
                format!("(prefers-contrast: {v})")
            }
            MediaFeature::MinWidth(px) => format!("(min-width: {px}px)"),
            MediaFeature::MaxWidth(px) => format!("(max-width: {px}px)"),
            MediaFeature::Width(px) => format!("(width: {px}px)"),
            MediaFeature::StartingStyle => unreachable!("filtered out above"),
        }
    }
    // `@starting-style` is a block of its own, not a condition `@media`
    // can write; a caller that writes a rule out wraps it separately.
    let features: Vec<&MediaFeature> = mq
        .features
        .iter()
        .filter(|f| **f != MediaFeature::StartingStyle)
        .collect();
    if features.is_empty() {
        return "all".to_string();
    }
    features
        .into_iter()
        .map(feature)
        .collect::<Vec<_>>()
        .join(" and ")
}

/// One stylesheet rule that matched an element, with its cascade
/// provenance, for the dynamic DOM `matched_rules()` inspection getter.
#[derive(Debug, Clone)]
pub struct MatchedRuleInfo {
    /// The specific selector (of the rule's selector list) that matched,
    /// serialized back to CSS text.
    pub selector: String,
    /// Selectors-4 specificity of the matched selector.
    pub specificity: Specificity,
    /// Cascade origin (user-agent skin vs author sheet).
    pub origin: Origin,
    /// Source order of the rule within the stylesheet.
    pub source_order: usize,
    /// The rule's declarations as `(property, value)` pairs (raw,
    /// var()-unresolved), in source order.
    pub declarations: Vec<(String, String)>,
}

/// Rules that match `subject` given its `ancestors` (root-first), with
/// cascade provenance, ascending in cascade order (last wins). Reuses the
/// cascade matcher's own `collect_matching_rules`, so this is the same
/// match set the restyle pass resolves; no second selector engine. An
/// inspection call backing `matched_rules()`.
pub fn matched_rules_for(
    subject: &AncestorInfo,
    css: &Stylesheet,
    media: &MediaContext,
    ancestors: &[AncestorInfo],
    has_element_children: bool,
    text_body: Option<&str>,
) -> Vec<MatchedRuleInfo> {
    let me = subject.to_ref();
    let parents: Vec<ElementRef> = ancestors.iter().map(AncestorInfo::to_ref).collect();
    let is_root = ancestors.is_empty();
    let matched = collect_matching_rules(
        css,
        media,
        &me,
        &parents,
        has_element_children,
        text_body,
        is_root,
    );
    matched
        .into_iter()
        .map(|m| {
            let rule = &css.rules[m.rule_idx];
            MatchedRuleInfo {
                selector: selector_to_css(&rule.selectors[m.selector_idx]),
                specificity: m.specificity,
                origin: m.origin,
                source_order: m.source_order,
                declarations: rule
                    .declarations
                    .iter()
                    .map(|d| (d.name.clone(), d.value.clone()))
                    .collect(),
            }
        })
        .collect()
}

fn resolve_vars(
    ctx: &str,
    decl_name: &str,
    value: &str,
    vars: &std::collections::HashMap<String, String>,
) -> Result<String, ParseError> {
    let prefix = format!("{ctx} '{decl_name}' = '{value}': ");
    crate::css_vars::resolve(value, vars, &prefix).map_err(ParseError::Xml)
}

fn describe_selector_for_error(sels: &[SelectorBuf], idx: usize) -> String {
    let Some(sel) = sels.get(idx) else {
        return "*".into();
    };
    let mut out = String::new();
    for (i, (combinator, c)) in sel.chain.iter().enumerate() {
        if i > 0 {
            match combinator {
                Combinator::Descendant => out.push(' '),
                Combinator::Child => out.push_str(" > "),
                Combinator::AdjacentSibling => out.push_str(" + "),
                Combinator::GeneralSibling => out.push_str(" ~ "),
                Combinator::Subject => {}
            }
        }
        if let Some(t) = &c.tag {
            out.push_str(t);
        }
        if let Some(id) = &c.id {
            out.push('#');
            out.push_str(id);
        }
        for cls in &c.classes {
            out.push('.');
            out.push_str(cls);
        }
        for p in &c.pseudo_classes {
            out.push(':');
            out.push_str(pseudo_name(p));
        }
        if let Some(element) = c.pseudo_element {
            out.push_str(pseudo_element_text(element));
        }
    }
    if out.is_empty() {
        out = "*".into();
    }
    out
}

fn pseudo_name(p: &PseudoClass) -> &'static str {
    match p {
        PseudoClass::Hover => "hover",
        PseudoClass::Focus => "focus",
        PseudoClass::FocusVisible => "focus-visible",
        PseudoClass::Active => "active",
        PseudoClass::Disabled => "disabled",
        PseudoClass::Checked => "checked",
        PseudoClass::Selected => "selected",
        PseudoClass::DragOver => "drag-over",
        PseudoClass::Root => "root",
        PseudoClass::FirstChild => "first-child",
        PseudoClass::LastChild => "last-child",
        PseudoClass::OnlyChild => "only-child",
        PseudoClass::Empty => "empty",
        PseudoClass::NthChild(_) => "nth-child",
        PseudoClass::Is(_) => "is",
        PseudoClass::Where(_) => "where",
        PseudoClass::Not(_) => "not",
    }
}

/// Apply one declaration of a `::placeholder` rule to the element's
/// placeholder style.
///
/// The properties are the text ones a browser applies to the pseudo-element
/// and Lumen draws: `color`, `opacity` and the font properties. The value is
/// read the way the same property on the element reads it.
fn apply_placeholder_declaration(
    ctx: &str,
    name: &str,
    value: &str,
    attrs: &mut Attributes,
) -> Result<bool, ParseError> {
    // Each value is parsed before the style is created, so a declaration
    // that fails to parse leaves the element as it was.
    fn style(attrs: &mut Attributes) -> &mut PlaceholderStyle {
        attrs.placeholder_style.get_or_insert_with(Default::default)
    }
    match name {
        "text-color" => style(attrs).text_color = Some(parse_color(ctx, name, value)?),
        "opacity" => style(attrs).opacity = Some(parse_opacity(ctx, name, value)?),
        "font-size" => style(attrs).font_size = Some(parse_f32(ctx, name, value)?),
        "font-weight" => style(attrs).font_weight = Some(parse_font_weight(ctx, name, value)?),
        "font-family" => style(attrs).font_family = Some(value.trim().to_string()),
        _ => {
            return Err(bad(
                ctx,
                name,
                value,
                "::placeholder takes color, opacity, font-size, font-weight and font-family; \
                 declaration ignored"
                    .into(),
            ));
        }
    }
    Ok(true)
}

/// Route a CSS declaration to the correct [`Attributes`] field based on
/// the subject compound's matched pseudo state.
/// Returns `Ok(true)` when the declaration was recognised (applied or
/// deliberately consumed for the pseudo state), `Ok(false)` for an
/// unknown property so the caller can warn.
/// Whether `name` (canonical) is one of the motion properties: the
/// transforms, the transitions and the animations.
fn is_motion_property(name: &str) -> bool {
    matches!(
        name,
        "transform"
            | "translate"
            | "rotate"
            | "scale"
            | "transform-origin"
            | "transition"
            | "transition-property"
            | "transition-delay"
            | "transition-duration"
            | "transition-timing-function"
            | "animation"
            | "animation-name"
            | "animation-duration"
            | "animation-timing-function"
            | "animation-delay"
            | "animation-iteration-count"
            | "animation-direction"
            | "animation-fill-mode"
            | "animation-play-state"
            | "animation-composition"
            | "animation-timeline"
    )
}

/// Apply one of the [motion properties](is_motion_property).
#[cfg(not(target_arch = "wasm32"))]
fn apply_motion_declaration(
    ctx: &str,
    name: &str,
    value: &str,
    attrs: &mut Attributes,
) -> Result<(), ParseError> {
    match name {
        "transform" => attrs.transform = Some(crate::transform::parse_transform(ctx, name, value)?),
        "translate" => attrs.translate = Some(crate::transform::parse_translate(ctx, name, value)?),
        "rotate" => attrs.rotate = Some(crate::transform::parse_rotate(ctx, name, value)?),
        "scale" => attrs.scale = Some(crate::transform::parse_scale(ctx, name, value)?),
        "transform-origin" => {
            attrs.transform_origin =
                Some(crate::transform::parse_transform_origin(ctx, name, value)?)
        }
        "transition" => {
            attrs.transitions = parse_transition(ctx, name, value)?;
        }
        // Longhand trio - combined by `Attributes::effective_transitions`
        // (duration / timing cycle over the property list per CSS).
        "transition-property" => {
            let v = value.trim();
            if v == "none" {
                attrs.transition_property = Some(Vec::new());
            } else {
                let mut props = Vec::new();
                for entry in v.split(',') {
                    let entry = entry.trim();
                    if entry.is_empty() {
                        continue;
                    }
                    props.extend(transition_properties_for(entry));
                }
                attrs.transition_property = Some(props);
            }
        }
        // Parsed and ignored: a transition always starts on the tick the
        // value changes. Kept out of the unknown-property path so the
        // warning says what happened, and so it matches the shorthand,
        // which also warns on a delay term and drops it.
        "transition-delay" => {
            tracing::warn!(
                target: "lumenc::css",
                "transition-delay '{}' ignored - transitions start immediately",
                value.trim()
            );
        }
        "transition-duration" => {
            let mut out = Vec::new();
            for entry in value.split(',') {
                let entry = entry.trim();
                if entry.is_empty() {
                    continue;
                }
                out.push(parse_duration_ms(ctx, name, entry)?);
            }
            attrs.transition_duration = Some(out);
        }
        "transition-timing-function" => {
            let mut out = Vec::new();
            for entry in split_top_level_commas(value) {
                let entry = entry.trim();
                if entry.is_empty() {
                    continue;
                }
                out.push(parse_easing(ctx, name, entry)?);
            }
            attrs.transition_timing = Some(out);
        }
        "animation"
        | "animation-name"
        | "animation-duration"
        | "animation-timing-function"
        | "animation-delay"
        | "animation-iteration-count"
        | "animation-direction"
        | "animation-fill-mode"
        | "animation-play-state"
        | "animation-composition"
        | "animation-timeline" => {
            attrs.animation.apply(ctx, name, value)?;
        }
        _ => {}
    }
    Ok(())
}

fn apply_decl_for_pseudo(
    ctx: &str,
    name: &str,
    value: &str,
    pseudo: &SubjectPseudo,
    attrs: &mut Attributes,
) -> Result<bool, ParseError> {
    let name = canonical_property_name(name);
    let value = &*fold_calc(ctx, name, value)?;
    if pseudo.placeholder {
        // A state rule for the placeholder has no slot to go to; the
        // stylesheet reports it once (see `state_pseudo_warnings`).
        if pseudo.any() {
            return Ok(true);
        }
        return apply_placeholder_declaration(ctx, name, value, attrs);
    }
    if !pseudo.any() {
        return apply_declaration(ctx, name, value, attrs);
    }
    if is_motion_property(name) && cfg!(target_arch = "wasm32") {
        return Ok(true);
    }
    // State-routed properties. `:focus-visible` shares the `:focus`
    // slots for everything except `outline` (which gets its own
    // keyboard-only slot); `:checked` / `:selected` route `bg` only.
    match name {
        "bg" => {
            let c = parse_color(ctx, name, value)?;
            if pseudo.active {
                attrs.press_bg = Some(c);
            } else if pseudo.checked {
                attrs.checked_bg = Some(c);
            } else if pseudo.selected {
                attrs.selected_bg = Some(c);
            } else if pseudo.disabled {
                attrs.disabled_bg = Some(c);
            } else if pseudo.drag_over {
                attrs.drag_over_bg = Some(c);
            } else {
                // hover / focus / focus-visible share one slot -
                // preserves the existing API surface.
                attrs.hover_bg = Some(c);
            }
            Ok(true)
        }
        "outline" if pseudo.focus || pseudo.focus_visible => {
            let parts: Vec<&str> = value.split_whitespace().collect();
            if parts.len() != 2 {
                return Err(crate::values::bad(
                    ctx,
                    name,
                    value,
                    "expected '<width-px> <#color>'".into(),
                ));
            }
            let spec = crate::layout_ir::OutlineSpec {
                width: parse_f32(ctx, name, parts[0])?,
                color: parse_color(ctx, name, parts[1])?,
                offset: attrs.outline_offset.unwrap_or(0.0),
            };
            if pseudo.focus_visible {
                attrs.focus_visible_outline = Some(spec);
            } else {
                attrs.focus_outline = Some(spec);
            }
            Ok(true)
        }
        "outline-offset" if pseudo.focus || pseudo.focus_visible => {
            let off = parse_f32(ctx, name, value)?;
            attrs.outline_offset = Some(off);
            // Retro-apply onto outlines already parsed in this or an
            // earlier rule (declaration order within a rule is free).
            if let Some(o) = attrs.focus_outline.as_mut() {
                o.offset = off;
            }
            if let Some(o) = attrs.focus_visible_outline.as_mut() {
                o.offset = off;
            }
            Ok(true)
        }
        "border" if pseudo.hover || pseudo.focus || pseudo.focus_visible => {
            // `:hover { border: ... }` / `:focus { border: ... }` - state
            // border swap, resolved to concrete widths + color here.
            let sh = crate::values::parse_border_shorthand(ctx, name, value)?;
            let spec = border_shorthand_to_paint(&sh);
            if pseudo.focus || pseudo.focus_visible {
                attrs.focus_border = spec;
            } else {
                attrs.hover_border = spec;
            }
            Ok(true)
        }
        "text-color" => {
            let c = parse_color(ctx, name, value)?;
            if pseudo.active {
                attrs.active_text_color = Some(c);
            } else if pseudo.disabled {
                attrs.disabled_text_color = Some(c);
            } else if pseudo.drag_over {
                attrs.drag_over_text_color = Some(c);
            } else if pseudo.focus_visible {
                attrs.focus_visible_text_color = Some(c);
            } else if pseudo.focus {
                attrs.focus_text_color = Some(c);
            } else if pseudo.hover {
                attrs.hover_text_color = Some(c);
            }
            Ok(true)
        }
        "opacity" => {
            let v = parse_f32(ctx, name, value)?.clamp(0.0, 1.0);
            if pseudo.active {
                attrs.active_opacity = Some(v);
            } else if pseudo.disabled {
                attrs.disabled_opacity = Some(v);
            } else if pseudo.drag_over {
                attrs.drag_over_opacity = Some(v);
            } else if pseudo.focus_visible {
                attrs.focus_visible_opacity = Some(v);
            } else if pseudo.focus {
                attrs.focus_opacity = Some(v);
            } else if pseudo.hover {
                attrs.hover_opacity = Some(v);
            }
            Ok(true)
        }
        "shadow" | "box-shadow" => {
            let shadows = parse_box_shadow(ctx, name, value)?;
            if pseudo.active {
                attrs.active_shadows = Some(shadows);
            } else if pseudo.disabled {
                attrs.disabled_shadows = Some(shadows);
            } else if pseudo.drag_over {
                attrs.drag_over_shadows = Some(shadows);
            } else if pseudo.focus_visible {
                attrs.focus_visible_shadows = Some(shadows);
            } else if pseudo.focus {
                attrs.focus_shadows = Some(shadows);
            } else if pseudo.hover {
                attrs.hover_shadows = Some(shadows);
            }
            Ok(true)
        }
        #[cfg(not(target_arch = "wasm32"))]
        animation if animation.starts_with("animation") => {
            let slot = if pseudo.active {
                &mut attrs.state_animations.active
            } else if pseudo.disabled {
                &mut attrs.state_animations.disabled
            } else if pseudo.drag_over {
                &mut attrs.state_animations.drag_over
            } else if pseudo.focus_visible {
                &mut attrs.state_animations.focus_visible
            } else if pseudo.focus {
                &mut attrs.state_animations.focus
            } else if pseudo.hover {
                &mut attrs.state_animations.hover
            } else {
                // `:checked` / `:selected` route `bg` only.
                return Ok(true);
            };
            slot.apply(ctx, animation, value)
        }
        // Any other property under a state pseudo is consumed silently
        // (not routable yet) - matches the pre-existing behavior.
        _ => Ok(true),
    }
}

/// Every property name [`apply_declaration`] applies, in the canonical
/// spelling its match arms use; alias spellings reach this list through
/// [`canonical_property_name`]. A property added to the cascade is added
/// here in the same change, or a consumer that sorts declarations by kind
/// takes it for something the cascade ignores.
///
/// Names here are canonical, so a consumer walking the list to prove it
/// handles every property runs its own input through
/// [`canonical_property_name`] first.
pub const STYLE_PROPERTIES: &[&str] = &[
    "width",
    "height",
    "bg",
    "radius",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-bottom-right-radius",
    "border-bottom-left-radius",
    "padding",
    "margin",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "text-color",
    "selection-color",
    "caret-color",
    "selection-text-color",
    "caret-width",
    "caret-blink",
    "password-character",
    "hover-bg",
    "scroll",
    "sensitivity",
    "inertia",
    "tab-index",
    "draggable",
    "press-bg",
    "font-size",
    "font-family",
    "font-weight",
    "line-height",
    "gap",
    "row-gap",
    "column-gap",
    "grow",
    "flex-shrink",
    "flex-basis",
    "flex-wrap",
    "align-content",
    "flex-direction",
    "flex",
    "z-index",
    "border",
    "border-width",
    "border-color",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "border-top",
    "border-right",
    "border-bottom",
    "border-left",
    "border-style",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "box-sizing",
    "hover-border",
    "focus-border",
    "focus-outline",
    "outline-offset",
    "knob-color",
    "knob-inset",
    "thumb-size",
    "popup-gap",
    "position-area",
    "position-try-fallbacks",
    "display",
    "grid-template-rows",
    "grid-template-columns",
    "grid-row",
    "grid-column",
    "align",
    "align-items",
    "align-self",
    "justify-items",
    "justify-self",
    "justify",
    "text-align",
    "wrap",
    "max-lines",
    "progress-duration",
    "progress-chunk",
    "text-overflow",
    "position",
    "inset",
    "top",
    "right",
    "bottom",
    "left",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "aspect-ratio",
    "opacity",
    "zoom",
    "disabled-opacity",
    "transform",
    "translate",
    "rotate",
    "scale",
    "transform-origin",
    "shadow",
    "box-shadow",
    "fit",
    "bg-fit",
    "image-rendering",
    "cursor",
    "pointer-events",
    "mask-image",
    "mask-size",
    "mask-repeat",
    "mask-position",
    "transition",
    "transition-property",
    "transition-delay",
    "transition-duration",
    "transition-timing-function",
    "animation",
    "animation-name",
    "animation-duration",
    "animation-timing-function",
    "animation-delay",
    "animation-iteration-count",
    "animation-direction",
    "animation-fill-mode",
    "animation-play-state",
    "animation-composition",
    "animation-timeline",
    "scrollbar-color",
    "scrollbar-width",
    "scrollbar-thickness",
    "scrollbar-thickness-thin",
    "scrollbar-margin",
    "scrollbar-min-thumb",
    "scrollbar-track-hover",
    "scrollbar-hover-boost",
    "scrollbar-fade-delay",
    "scrollbar-fade-duration",
    "padding-inline-start",
    "padding-inline-end",
    "padding-block-start",
    "padding-block-end",
    "margin-inline-start",
    "margin-inline-end",
    "margin-block-start",
    "margin-block-end",
    "inset-inline-start",
    "inset-inline-end",
    "inset-block-start",
    "inset-block-end",
    "border-inline-start-width",
    "border-inline-end-width",
    "border-block-start-width",
    "border-block-end-width",
    "overflow",
    "overflow-x",
    "overflow-y",
    "layout-boundary",
];

/// `true` when `name` is a style property the cascade applies, under either
/// its Lumen spelling or its standard-CSS one. Consumers that sort authored
/// declarations by kind ask this before they hand one to the cascade;
/// anything else in a rule (a `--custom` property, a typo) answers `false`.
pub fn is_style_property(name: &str) -> bool {
    canonical_style_property(name).is_some()
}

/// The one spelling the cascade files `name` under, or `None` when it is not
/// a style property at all.
///
/// A property has two accepted spellings whenever Lumen's short name and the
/// standard CSS one differ (`bg` / `background`, `radius` / `border-radius`).
/// Both answer with the same string here, so a consumer recording what an
/// element was styled with records one name per property rather than whichever
/// the author happened to type.
pub fn canonical_style_property(name: &str) -> Option<&'static str> {
    let canonical = canonical_property_name(name);
    STYLE_PROPERTIES.iter().copied().find(|p| *p == canonical)
}

/// Map standard CSS property names onto Lumen's native slots so real-world
/// stylesheets work as written. The Lumen short names stay accepted.
pub fn canonical_property_name(name: &str) -> &str {
    match name {
        "color" => "text-color",
        "background" | "background-color" => "bg",
        "border-radius" => "radius",
        "flex-grow" => "grow",
        // The house name and the standard name are interchangeable in
        // both directions: `justify` / `justify-content`, `fit` /
        // `object-fit`, `shrink` / `flex-shrink`. Each pair collapses
        // onto the spelling the property table below matches on.
        "justify-content" => "justify",
        "object-fit" => "fit",
        "shrink" => "flex-shrink",
        // `white-space: nowrap | normal` shares the wrap slot - the
        // `wrap` parser already accepts both spellings as values.
        "white-space" => "wrap",
        n => n,
    }
}

/// Resolve a parsed `border` shorthand into the state-border paint spec
/// used by `hover-border:` / `focus-border:` / `:hover { border }`.
/// `border: none` (or width 0) clears the state override.
fn border_shorthand_to_paint(
    sh: &crate::values::BorderShorthand,
) -> Option<crate::layout_ir::BorderPaintSpec> {
    use crate::layout_ir::{BorderStyleSpec, Edges, Rgba};
    match sh.style {
        Some(BorderStyleSpec::Solid) => {
            let w = sh.width.unwrap_or(3.0);
            if w <= 0.0 {
                return None;
            }
            Some(crate::layout_ir::BorderPaintSpec {
                widths: Edges::all(w),
                color: sh.color.unwrap_or(Rgba {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                }),
            })
        }
        _ => None,
    }
}

/// Write one physical side (`top`, `right`, `bottom`, `left`) of an
/// edge set: its px value and its percentage, as [`parse_edges`] writes a
/// side. The block-axis logical field naming the same side is cleared, so
/// the later declaration wins as it does in CSS.
fn set_physical_side(
    edges: &mut crate::layout_ir::Edges,
    side: &str,
    (px, pct): (f32, Option<f32>),
) {
    match side {
        "top" => {
            edges.top = px;
            edges.pct_top = pct;
            edges.block_start = None;
        }
        "right" => {
            edges.right = px;
            edges.pct_right = pct;
        }
        "bottom" => {
            edges.bottom = px;
            edges.pct_bottom = pct;
            edges.block_end = None;
        }
        "left" => {
            edges.left = px;
            edges.pct_left = pct;
        }
        _ => unreachable!("not a physical side: {side}"),
    }
}

/// `opacity`: a number, clamped to 0..=1 as CSS clamps it.
fn parse_opacity(ctx: &str, name: &str, value: &str) -> Result<f32, ParseError> {
    Ok(parse_f32(ctx, name, value)?.clamp(0.0, 1.0))
}

/// `value` with each `calc()` in it folded to the number or pixel length it
/// evaluates to, so the property parser that reads it next never sees one.
/// An expression that does not fold fails the declaration.
#[cfg(not(target_arch = "wasm32"))]
fn fold_calc<'v>(ctx: &str, name: &str, value: &'v str) -> Result<Cow<'v, str>, ParseError> {
    crate::calc::fold(value).map_err(|e| bad(ctx, name, value, e.to_string()))
}

/// A page's browser evaluates every `calc()` itself, from the stylesheet and
/// from the inline styles the runtime writes through, so the page runtime
/// does not carry the folder.
#[cfg(target_arch = "wasm32")]
fn fold_calc<'v>(_: &str, _: &str, value: &'v str) -> Result<Cow<'v, str>, ParseError> {
    Ok(Cow::Borrowed(value))
}

/// Returns `Ok(true)` when the property is known, `Ok(false)` when it
/// isn't (caller warns; declaration is ignored). A `calc()` in `value` is
/// folded first ([`crate::calc`]).
#[allow(clippy::collapsible_match, clippy::collapsible_if)]
fn apply_declaration(
    ctx: &str,
    name: &str,
    value: &str,
    attrs: &mut Attributes,
) -> Result<bool, ParseError> {
    let name = canonical_property_name(name);
    let value = &*fold_calc(ctx, name, value)?;
    if is_motion_property(name) {
        // A page's browser plays its motion from the stylesheet it was
        // given, and nothing in the runtime there reads these.
        #[cfg(not(target_arch = "wasm32"))]
        apply_motion_declaration(ctx, name, value, attrs)?;
        return Ok(true);
    }
    // No more `is_none()` guards - cascade ordering at the caller has
    // already arranged last-wins per CSS Cascade-5 section 6.4.4.
    match name {
        "width" => attrs.width = Some(parse_length(ctx, name, value)?),
        "height" => attrs.height = Some(parse_length(ctx, name, value)?),
        "bg" => attrs.bg = Some(parse_bg(ctx, name, value)?),
        "radius" => {
            // CSS `border-radius` shorthand: 1 value = uniform; 2-4
            // values map onto per-corner radii in the standard
            // [tl, tr, br, bl] rotation. The uniform slot always
            // carries the max corner for uniform-only consumers.
            let parts: Vec<&str> = value.split_whitespace().collect();
            match parts.as_slice() {
                [one] => {
                    attrs.radius = Some(parse_f32(ctx, name, one)?);
                    attrs.radius_corners = None;
                }
                _ => {
                    let corners = crate::values::parse_corner_radii(ctx, name, value)?;
                    attrs.radius = Some(corners.iter().copied().fold(0.0_f32, f32::max));
                    attrs.radius_corners = Some(corners);
                }
            }
        }
        "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-right-radius"
        | "border-bottom-left-radius" => {
            let v = parse_f32(ctx, name, value)?;
            let base = attrs.radius.unwrap_or(0.0);
            let corners = attrs.radius_corners.get_or_insert([base; 4]);
            match name {
                "border-top-left-radius" => corners[0] = v,
                "border-top-right-radius" => corners[1] = v,
                "border-bottom-right-radius" => corners[2] = v,
                "border-bottom-left-radius" => corners[3] = v,
                _ => unreachable!(),
            }
            attrs.radius = Some(corners.iter().copied().fold(0.0_f32, f32::max));
        }
        "padding" => attrs.padding = Some(parse_edges(ctx, name, value)?),
        "margin" => attrs.margin = Some(parse_edges(ctx, name, value)?),
        // The physical longhands change one side and keep the other three,
        // whatever an earlier `padding` / `margin` / `inset` set them to.
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => {
            let side = crate::values::parse_edge_side(ctx, name, value)?;
            let edges = attrs
                .padding
                .get_or_insert_with(crate::layout_ir::Edges::default);
            set_physical_side(edges, &name["padding-".len()..], side);
        }
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => {
            let side = crate::values::parse_edge_side(ctx, name, value)?;
            let edges = attrs
                .margin
                .get_or_insert_with(crate::layout_ir::Edges::default);
            set_physical_side(edges, &name["margin-".len()..], side);
        }
        "top" | "right" | "bottom" | "left" => {
            let side = crate::values::parse_inset_side(ctx, name, value)?;
            // The sides this longhand does not name stay as they were,
            // `auto` when nothing set them.
            let edges = attrs
                .inset
                .get_or_insert_with(crate::layout_ir::Edges::auto);
            set_physical_side(edges, name, side);
        }
        "text-color" => attrs.text_color = Some(parse_color(ctx, name, value)?),
        "selection-color" => attrs.selection_color = Some(parse_color(ctx, name, value)?),
        "caret-color" => attrs.caret_color = Some(parse_color(ctx, name, value)?),
        "selection-text-color" => attrs.selection_text_color = Some(parse_color(ctx, name, value)?),
        // Lumen-native caret geometry/timing - sibling of `caret-color`,
        // only meaningful on `<input>` / `<textarea>`.
        "caret-width" => attrs.caret_width = Some(parse_f32(ctx, name, value)?),
        "caret-blink" => attrs.caret_blink_ms = Some(parse_duration_ms(ctx, name, value.trim())?),
        // The glyph substituted for every character of a masked text
        // input. Exactly one Unicode scalar value; multi-char strings
        // (including multi-codepoint graphemes) are rejected rather than
        // silently truncated.
        "password-character" => {
            let mut chars = value.chars();
            let c = chars
                .next()
                .ok_or_else(|| bad(ctx, name, value, "expected a single character".into()))?;
            if chars.next().is_some() {
                return Err(bad(
                    ctx,
                    name,
                    value,
                    "expected exactly one character".into(),
                ));
            }
            attrs.password_character = Some(c);
        }
        "hover-bg" => attrs.hover_bg = Some(parse_color(ctx, name, value)?),
        "scroll" => {
            attrs.scroll = Some(match value {
                "y" => ScrollAxisSpec::Y,
                "x" => ScrollAxisSpec::X,
                "both" => ScrollAxisSpec::Both,
                other => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        format!("unknown scroll axis '{other}'"),
                    ));
                }
            });
        }
        "sensitivity" => attrs.sensitivity = Some(parse_f32(ctx, name, value)?),
        "inertia" => attrs.inertia = Some(parse_f32(ctx, name, value)?),
        "tab-index" => attrs.tab_index = Some(parse_i32(ctx, name, value)?),
        "draggable" => attrs.draggable = matches!(value, "true" | "yes"),
        "press-bg" => attrs.press_bg = Some(parse_color(ctx, name, value)?),
        "font-size" => attrs.font_size = Some(parse_f32(ctx, name, value)?),
        "font-family" => {
            attrs.font_family = Some(value.trim().to_string());
        }
        "font-weight" => {
            attrs.font_weight = Some(crate::values::parse_font_weight(ctx, name, value)?);
        }
        // CSS `line-height`: a bare number is a unitless multiplier of
        // the element's own font size (scales with it); a `px` value is
        // a fixed line box height (does not). Kept as two
        // `LineHeightSpec` variants rather than one number - see the
        // type's doc comment.
        "line-height" => {
            let v = value.trim();
            attrs.line_height = Some(if let Some(rest) = v.strip_suffix("px") {
                LineHeightSpec::Px(parse_f32(ctx, name, rest)?)
            } else {
                let n = parse_f32(ctx, name, v)?;
                if n < 0.0 {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        "line-height must be \u{2265} 0".into(),
                    ));
                }
                LineHeightSpec::Multiplier(n)
            });
        }
        "gap" => {
            // W5.9: `gap: <r> <c>` shorthand. One value -> both axes via
            // the legacy `attrs.gap` slot. Two values -> split into
            // `gap_row` + `gap_column` so the per-axis path wins over
            // the shorthand in `From<&Attributes> for Style`. Each term
            // may be a percent (`gap: 5%`) which resolves against the
            // container's content box per CSS.
            let one_term = |attr_px: &mut Option<f32>, attr_pct: &mut Option<f32>, s: &str| {
                if let Some(rest) = s.trim().strip_suffix('%') {
                    let p = parse_f32(ctx, name, rest)?;
                    *attr_pct = Some(p);
                } else {
                    *attr_px = Some(parse_f32(ctx, name, s)?);
                }
                Ok::<(), ParseError>(())
            };
            let parts: Vec<&str> = value.split_whitespace().collect();
            match parts.as_slice() {
                [one] => one_term(&mut attrs.gap, &mut attrs.gap_pct, one)?,
                [r, c] => {
                    one_term(&mut attrs.gap_row, &mut attrs.gap_row_pct, r)?;
                    one_term(&mut attrs.gap_column, &mut attrs.gap_column_pct, c)?;
                }
                _ => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        "expected '<row+col>' or '<row> <col>'".into(),
                    ));
                }
            }
        }
        "row-gap" => {
            if let Some(rest) = value.trim().strip_suffix('%') {
                attrs.gap_row_pct = Some(parse_f32(ctx, name, rest)?);
            } else {
                attrs.gap_row = Some(parse_f32(ctx, name, value)?);
            }
        }
        "column-gap" => {
            if let Some(rest) = value.trim().strip_suffix('%') {
                attrs.gap_column_pct = Some(parse_f32(ctx, name, rest)?);
            } else {
                attrs.gap_column = Some(parse_f32(ctx, name, value)?);
            }
        }
        "grow" => attrs.grow = Some(parse_f32(ctx, name, value)?),
        "flex-shrink" => attrs.shrink = Some(parse_f32(ctx, name, value)?),
        "flex-basis" => attrs.basis = Some(parse_length(ctx, name, value)?),
        "flex-wrap" => {
            attrs.flex_wrap = Some(match value.trim() {
                "nowrap" => crate::layout_ir::FlexWrapSpec::NoWrap,
                "wrap" => crate::layout_ir::FlexWrapSpec::Wrap,
                "wrap-reverse" => crate::layout_ir::FlexWrapSpec::WrapReverse,
                other => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        format!("unknown flex-wrap '{other}'"),
                    ));
                }
            });
        }
        "align-content" => {
            use crate::layout_ir::AlignContentSpec as A;
            attrs.align_content = Some(match value.trim() {
                "start" | "flex-start" => A::Start,
                "end" | "flex-end" => A::End,
                "center" => A::Center,
                "stretch" | "normal" => A::Stretch,
                "space-between" => A::SpaceBetween,
                "space-around" => A::SpaceAround,
                "space-evenly" => A::SpaceEvenly,
                other => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        format!("unknown align-content '{other}'"),
                    ));
                }
            });
        }
        "flex-direction" => {
            attrs.flex = Some(match value.trim() {
                "row" => crate::layout_ir::FlexAxis::Row,
                "column" => crate::layout_ir::FlexAxis::Column,
                "row-reverse" => crate::layout_ir::FlexAxis::RowReverse,
                "column-reverse" => crate::layout_ir::FlexAxis::ColumnReverse,
                other => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        format!("unknown flex-direction '{other}'"),
                    ));
                }
            });
        }
        "flex" => {
            // CSS `flex: <grow> [<shrink>] [<basis>]` plus the keyword
            // forms. Per spec, a unitless single value sets grow with
            // shrink=1 and basis=0%.
            let v = value.trim();
            match v {
                "none" => {
                    attrs.grow = Some(0.0);
                    attrs.shrink = Some(0.0);
                    attrs.basis = Some(crate::layout_ir::LengthSpec::Auto);
                }
                "auto" => {
                    attrs.grow = Some(1.0);
                    attrs.shrink = Some(1.0);
                    attrs.basis = Some(crate::layout_ir::LengthSpec::Auto);
                }
                "initial" => {
                    attrs.grow = Some(0.0);
                    attrs.shrink = Some(1.0);
                    attrs.basis = Some(crate::layout_ir::LengthSpec::Auto);
                }
                _ => {
                    let parts: Vec<&str> = v.split_whitespace().collect();
                    match parts.as_slice() {
                        [g] => {
                            attrs.grow = Some(parse_f32(ctx, name, g)?);
                            attrs.shrink = Some(1.0);
                            attrs.basis = Some(crate::layout_ir::LengthSpec::Percent(0.0));
                        }
                        [g, s] => {
                            attrs.grow = Some(parse_f32(ctx, name, g)?);
                            // Second term is either <shrink> (number) or
                            // <basis> (length with unit / auto).
                            if let Ok(shrink) = s.parse::<f32>() {
                                attrs.shrink = Some(shrink);
                                attrs.basis = Some(crate::layout_ir::LengthSpec::Percent(0.0));
                            } else {
                                attrs.shrink = Some(1.0);
                                attrs.basis = Some(parse_length(ctx, name, s)?);
                            }
                        }
                        [g, s, b] => {
                            attrs.grow = Some(parse_f32(ctx, name, g)?);
                            attrs.shrink = Some(parse_f32(ctx, name, s)?);
                            attrs.basis = Some(parse_length(ctx, name, b)?);
                        }
                        _ => {
                            return Err(bad(
                                ctx,
                                name,
                                value,
                                "expected 'flex: <grow> [<shrink>] [<basis>]'".into(),
                            ));
                        }
                    }
                }
            }
        }
        "z-index" => {
            attrs.z_index = Some(if value.trim() == "auto" {
                0
            } else {
                parse_i32(ctx, name, value)?
            });
        }
        "border" => {
            let sh = crate::values::parse_border_shorthand(ctx, name, value)?;
            // CSS shorthand semantics: reset all three longhands, then
            // apply the authored terms (omitted width -> medium, omitted
            // color -> currentColor, resolved at spawn).
            attrs.border_style = sh.style;
            attrs.border_width = sh.width.map(crate::layout_ir::Edges::all);
            attrs.border_color = sh.color;
        }
        "border-width" => {
            attrs.border_width = Some(crate::values::parse_border_width_edges(ctx, name, value)?);
        }
        "border-color" => attrs.border_color = Some(parse_color(ctx, name, value)?),
        "border-top-color" => attrs.border_color_top = Some(parse_color(ctx, name, value)?),
        "border-right-color" => attrs.border_color_right = Some(parse_color(ctx, name, value)?),
        "border-bottom-color" => attrs.border_color_bottom = Some(parse_color(ctx, name, value)?),
        "border-left-color" => attrs.border_color_left = Some(parse_color(ctx, name, value)?),
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            // Per-side border shorthand: sets that side's width + color
            // (and the shared solid style). Approximation of CSS's
            // per-side border-style: Lumen has one style slot, so
            // `border-bottom: 1px solid X` on an otherwise borderless
            // element yields widths {bottom: 1, rest: 0}.
            let sh = crate::values::parse_border_shorthand(ctx, name, value)?;
            let is_none = matches!(sh.style, Some(crate::layout_ir::BorderStyleSpec::None));
            let w = if is_none {
                0.0
            } else {
                sh.width.unwrap_or(3.0)
            };
            let edges = attrs
                .border_width
                .get_or_insert_with(crate::layout_ir::Edges::default);
            let side_color = if is_none { None } else { sh.color };
            match name {
                "border-top" => {
                    edges.top = w;
                    if let Some(c) = side_color {
                        attrs.border_color_top = Some(c);
                    }
                }
                "border-right" => {
                    edges.right = w;
                    if let Some(c) = side_color {
                        attrs.border_color_right = Some(c);
                    }
                }
                "border-bottom" => {
                    edges.bottom = w;
                    if let Some(c) = side_color {
                        attrs.border_color_bottom = Some(c);
                    }
                }
                "border-left" => {
                    edges.left = w;
                    if let Some(c) = side_color {
                        attrs.border_color_left = Some(c);
                    }
                }
                _ => unreachable!(),
            }
            if !is_none {
                attrs.border_style = Some(crate::layout_ir::BorderStyleSpec::Solid);
            }
        }
        "border-style" => {
            attrs.border_style = Some(crate::values::parse_border_style(ctx, name, value)?);
        }
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            let px = crate::values::parse_border_width_term(ctx, name, value, value)?;
            let edges = attrs
                .border_width
                .get_or_insert_with(crate::layout_ir::Edges::default);
            match name {
                "border-top-width" => edges.top = px,
                "border-right-width" => edges.right = px,
                "border-bottom-width" => edges.bottom = px,
                "border-left-width" => edges.left = px,
                _ => unreachable!(),
            }
        }
        "box-sizing" => {
            attrs.box_sizing = Some(match value.trim() {
                "border-box" => crate::layout_ir::BoxSizingSpec::BorderBox,
                "content-box" => crate::layout_ir::BoxSizingSpec::ContentBox,
                other => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        format!("unknown box-sizing '{other}'"),
                    ));
                }
            });
        }
        // Lumen-native state-border / focus-ring properties (match the
        // markup attr spellings; also reachable via `:hover`/`:focus`
        // pseudo rules).
        "hover-border" => {
            let sh = crate::values::parse_border_shorthand(ctx, name, value)?;
            attrs.hover_border = border_shorthand_to_paint(&sh);
        }
        "focus-border" => {
            let sh = crate::values::parse_border_shorthand(ctx, name, value)?;
            attrs.focus_border = border_shorthand_to_paint(&sh);
        }
        "focus-outline" => {
            let parts: Vec<&str> = value.split_whitespace().collect();
            if parts.len() != 2 {
                return Err(crate::values::bad(
                    ctx,
                    name,
                    value,
                    "expected '<width-px> <#color>'".into(),
                ));
            }
            attrs.focus_outline = Some(crate::layout_ir::OutlineSpec {
                width: parse_f32(ctx, name, parts[0])?,
                color: parse_color(ctx, name, parts[1])?,
                offset: attrs.outline_offset.unwrap_or(0.0),
            });
        }
        "outline-offset" => {
            let off = parse_f32(ctx, name, value)?;
            attrs.outline_offset = Some(off);
            if let Some(o) = attrs.focus_outline.as_mut() {
                o.offset = off;
            }
            if let Some(o) = attrs.focus_visible_outline.as_mut() {
                o.offset = off;
            }
        }
        "knob-color" => {
            attrs.knob_color = Some(parse_color(ctx, name, value)?);
        }
        // Lumen-native widget geometry - like `knob-color`, no real CSS
        // pseudo-element target exists for these parts.
        "knob-inset" => attrs.knob_inset = Some(parse_f32(ctx, name, value)?),
        "thumb-size" => attrs.thumb_size = Some(parse_f32(ctx, name, value)?),
        "popup-gap" => attrs.popup_gap = Some(parse_f32(ctx, name, value)?),
        // A page's browser places its popovers from the declaration it
        // was written with, so a page runtime only lets these through.
        #[cfg(not(target_arch = "wasm32"))]
        "position-area" => {
            attrs.position_area = Some(crate::values::parse_position_area(ctx, name, value)?);
        }
        #[cfg(not(target_arch = "wasm32"))]
        "position-try-fallbacks" => {
            attrs.position_try = Some(crate::values::parse_position_try(ctx, name, value)?);
        }
        #[cfg(target_arch = "wasm32")]
        "position-area" | "position-try-fallbacks" => {}
        "display" => {
            attrs.display = Some(match value.trim() {
                "flex" => DisplaySpec::Flex,
                "grid" => DisplaySpec::Grid,
                "none" => DisplaySpec::None,
                other => {
                    return Err(bad(ctx, name, value, format!("unknown display '{other}'")));
                }
            });
        }
        "grid-template-rows" => {
            let rows = parse_track_list(ctx, name, value)?;
            let mut gt = attrs.grid_template.clone().unwrap_or_default();
            gt.rows = rows;
            attrs.grid_template = Some(gt);
        }
        "grid-template-columns" => {
            let cols = parse_track_list(ctx, name, value)?;
            let mut gt = attrs.grid_template.clone().unwrap_or_default();
            gt.columns = cols;
            attrs.grid_template = Some(gt);
        }
        "grid-row" => attrs.grid_row = Some(parse_grid_line_pair(ctx, name, value)?),
        "grid-column" => attrs.grid_column = Some(parse_grid_line_pair(ctx, name, value)?),
        "align" | "align-items" => {
            attrs.align = Some(parse_flex_align(ctx, name, value)?);
        }
        "align-self" => {
            attrs.align_self = Some(parse_flex_align(ctx, name, value)?);
        }
        "justify-items" => {
            attrs.justify_items = Some(parse_flex_align(ctx, name, value)?);
        }
        "justify-self" => {
            attrs.justify_self = Some(parse_flex_align(ctx, name, value)?);
        }
        "justify" => {
            attrs.justify = Some(match value {
                "start" => FlexJustify::Start,
                "end" => FlexJustify::End,
                "center" => FlexJustify::Center,
                "between" | "space-between" => FlexJustify::SpaceBetween,
                "around" | "space-around" => FlexJustify::SpaceAround,
                "evenly" | "space-evenly" => FlexJustify::SpaceEvenly,
                other => {
                    return Err(bad(ctx, name, value, format!("unknown justify '{other}'")));
                }
            });
        }
        "text-align" => {
            attrs.text_align = Some(match value {
                "start" | "left" => TextAlignSpec::Start,
                "center" => TextAlignSpec::Center,
                "end" | "right" => TextAlignSpec::End,
                other => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        format!("unknown text-align '{other}'"),
                    ));
                }
            });
        }
        "wrap" => {
            attrs.text_wrap = Some(match value {
                "none" | "nowrap" => TextWrapSpec::None,
                "word" | "normal" => TextWrapSpec::Word,
                "glyph" | "char" => TextWrapSpec::Glyph,
                other => return Err(bad(ctx, name, value, format!("unknown wrap '{other}'"))),
            });
        }
        "max-lines" => {
            let n: i64 = value
                .trim()
                .parse()
                .map_err(|e: std::num::ParseIntError| bad(ctx, name, value, e.to_string()))?;
            if n < 0 {
                return Err(bad(
                    ctx,
                    name,
                    value,
                    "max-lines must be \u{2265} 0".to_string(),
                ));
            }
            attrs.max_lines = Some(n as u32);
        }
        // Lumen-native analog property (like `knob-color`): the
        // indeterminate `<progress>` sweep period in ms. Skins route it
        // through `--lumen-progress-period`.
        "progress-duration" => {
            let n: i64 = value
                .trim()
                .parse()
                .map_err(|e: std::num::ParseIntError| bad(ctx, name, value, e.to_string()))?;
            if n <= 0 {
                return Err(bad(
                    ctx,
                    name,
                    value,
                    "progress-duration must be > 0 (ms)".to_string(),
                ));
            }
            attrs.progress_duration = Some(n as u32);
        }
        // Lumen-native: fraction of the track width covered by the
        // moving chunk of an indeterminate `<progress>` sweep.
        "progress-chunk" => {
            let v = parse_f32(ctx, name, value)?;
            if !(0.0..=1.0).contains(&v) {
                return Err(bad(
                    ctx,
                    name,
                    value,
                    "progress-chunk must be between 0.0 and 1.0".to_string(),
                ));
            }
            attrs.progress_chunk = Some(v);
        }
        "text-overflow" => {
            attrs.text_overflow = Some(match value.trim() {
                "clip" => crate::layout_ir::TextOverflowSpec::Clip,
                "ellipsis" => crate::layout_ir::TextOverflowSpec::Ellipsis,
                other => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        format!("unknown text-overflow '{other}' (supported: clip, ellipsis)"),
                    ));
                }
            });
        }
        "position" => {
            attrs.position = Some(match value {
                "relative" => PositionSpec::Relative,
                "absolute" => PositionSpec::Absolute,
                other => {
                    return Err(bad(ctx, name, value, format!("unknown position '{other}'")));
                }
            });
        }
        "inset" => attrs.inset = Some(parse_inset_edges(ctx, name, value)?),
        "min-width" => attrs.min_width = Some(parse_length(ctx, name, value)?),
        "min-height" => attrs.min_height = Some(parse_length(ctx, name, value)?),
        "max-width" => attrs.max_width = Some(parse_length(ctx, name, value)?),
        "max-height" => attrs.max_height = Some(parse_length(ctx, name, value)?),
        "aspect-ratio" => attrs.aspect_ratio = Some(parse_f32(ctx, name, value)?),
        "opacity" => attrs.opacity = Some(parse_opacity(ctx, name, value)?),
        "zoom" => attrs.zoom = Some(crate::values::parse_zoom(ctx, name, value)?),
        // CSS-authored replacement for the runtime's generic
        // `:disabled` dimming fallback - the amount used when the
        // author set neither `disabled-bg` nor an explicit
        // `:disabled { opacity }`. Not routed through
        // `apply_decl_for_pseudo`: it is a plain, always-applicable
        // property, not a state-pseudo swap.
        "disabled-opacity" => {
            let v = parse_f32(ctx, name, value)?;
            attrs.disabled_opacity_default = Some(v.clamp(0.0, 1.0));
        }
        "shadow" | "box-shadow" => {
            attrs.shadows = parse_box_shadow(ctx, name, value)?;
        }
        "fit" => attrs.image_fit = Some(crate::values::parse_image_fit(ctx, name, value)?),
        "bg-fit" => attrs.bg_fit = Some(crate::values::parse_image_fit(ctx, name, value)?),
        "image-rendering" => {
            attrs.image_rendering = Some(crate::values::parse_image_rendering(ctx, name, value)?)
        }
        "cursor" => attrs.cursor = Some(crate::values::parse_cursor(ctx, name, value)?),
        "pointer-events" => {
            attrs.pointer_events = Some(crate::values::parse_pointer_events(ctx, name, value)?)
        }
        "mask-image" => attrs.mask_image = Some(crate::values::parse_mask_image(ctx, name, value)?),
        "mask-size" => attrs.mask_size = Some(crate::values::parse_mask_size(ctx, name, value)?),
        "mask-repeat" => {
            attrs.mask_repeat = Some(crate::values::parse_mask_repeat(ctx, name, value)?)
        }
        "mask-position" => {
            attrs.mask_position = Some(crate::values::parse_mask_position(ctx, name, value)?)
        }
        // CSS Scrollbars Styling Level 1 - overlay-bar styling for
        // `<scroll>` containers. `scrollbar-color: auto` clears back to
        // the runtime default.
        "scrollbar-color" => {
            let v = value.trim();
            if v == "auto" {
                attrs.scrollbar_color = None;
            } else {
                let parts: Vec<&str> = v.split_whitespace().collect();
                if parts.is_empty() || parts.len() > 2 {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        "expected 'auto' or '<thumb-color> [<track-color>]'".into(),
                    ));
                }
                let thumb = parse_color(ctx, name, parts[0])?;
                let track = match parts.get(1) {
                    Some(t) => Some(parse_color(ctx, name, t)?),
                    None => None,
                };
                attrs.scrollbar_color = Some((thumb, track));
            }
        }
        "scrollbar-width" => {
            attrs.scrollbar_width = Some(match value.trim() {
                "auto" => ScrollbarWidthSpec::Auto,
                "thin" => ScrollbarWidthSpec::Thin,
                "none" => ScrollbarWidthSpec::None,
                other => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        format!("unknown scrollbar-width '{other}' (supported: auto, thin, none)"),
                    ));
                }
            });
        }
        // Lumen-native overlay-scrollbar geometry/timing, alongside the
        // standard `scrollbar-color` / `scrollbar-width` above. Not a
        // real CSS property family; there is no standard equivalent.
        "scrollbar-thickness" => attrs.scrollbar_thickness = Some(parse_f32(ctx, name, value)?),
        "scrollbar-thickness-thin" => {
            attrs.scrollbar_thickness_thin = Some(parse_f32(ctx, name, value)?);
        }
        "scrollbar-margin" => attrs.scrollbar_margin = Some(parse_f32(ctx, name, value)?),
        "scrollbar-min-thumb" => attrs.scrollbar_min_thumb = Some(parse_f32(ctx, name, value)?),
        // Named like `hover-bg`: a distinct property, not a
        // `:hover { ... }` pseudo rule, since the hover target is the
        // scrollbar part rather than the whole element.
        "scrollbar-track-hover" => {
            attrs.scrollbar_track_hover = Some(parse_color(ctx, name, value)?);
        }
        "scrollbar-hover-boost" => {
            attrs.scrollbar_hover_boost = Some(parse_f32(ctx, name, value)?);
        }
        "scrollbar-fade-delay" => {
            attrs.scrollbar_fade_delay_ms = Some(parse_duration_ms(ctx, name, value.trim())?);
        }
        "scrollbar-fade-duration" => {
            attrs.scrollbar_fade_duration_ms = Some(parse_duration_ms(ctx, name, value.trim())?);
        }
        // W5.5: CSS Logical Properties Level 1 subset. Each value
        // parses as an f32 in px (so typos surface immediately) and
        // is written into the matching logical-edge field of the
        // owning `Edges` (padding / margin / inset) IR slot. The
        // lumen-core `Edges::resolved` then maps these onto the
        // physical sides per the entity's `ResolvedDirection` at
        // layout time.
        "padding-inline-start"
        | "padding-inline-end"
        | "padding-block-start"
        | "padding-block-end" => {
            let px = parse_f32(ctx, name, value)?;
            let edges = attrs
                .padding
                .get_or_insert_with(crate::layout_ir::Edges::default);
            match name {
                "padding-inline-start" => edges.inline_start = Some(px),
                "padding-inline-end" => edges.inline_end = Some(px),
                "padding-block-start" => edges.block_start = Some(px),
                "padding-block-end" => edges.block_end = Some(px),
                _ => unreachable!(),
            }
        }
        "margin-inline-start" | "margin-inline-end" | "margin-block-start" | "margin-block-end" => {
            let px = parse_f32(ctx, name, value)?;
            let edges = attrs
                .margin
                .get_or_insert_with(crate::layout_ir::Edges::default);
            match name {
                "margin-inline-start" => edges.inline_start = Some(px),
                "margin-inline-end" => edges.inline_end = Some(px),
                "margin-block-start" => edges.block_start = Some(px),
                "margin-block-end" => edges.block_end = Some(px),
                _ => unreachable!(),
            }
        }
        "inset-inline-start" | "inset-inline-end" | "inset-block-start" | "inset-block-end" => {
            let px = parse_inset_term(ctx, name, value)?;
            // The sides this longhand does not name stay `auto`.
            let edges = attrs
                .inset
                .get_or_insert_with(crate::layout_ir::Edges::auto);
            match name {
                "inset-inline-start" => edges.inline_start = Some(px),
                "inset-inline-end" => edges.inline_end = Some(px),
                "inset-block-start" => edges.block_start = Some(px),
                "inset-block-end" => edges.block_end = Some(px),
                _ => unreachable!(),
            }
        }
        "border-inline-start-width"
        | "border-inline-end-width"
        | "border-block-start-width"
        | "border-block-end-width" => {
            let px = crate::values::parse_border_width_term(ctx, name, value, value)?;
            let edges = attrs
                .border_width
                .get_or_insert_with(crate::layout_ir::Edges::default);
            match name {
                "border-inline-start-width" => edges.inline_start = Some(px),
                "border-inline-end-width" => edges.inline_end = Some(px),
                "border-block-start-width" => edges.block_start = Some(px),
                "border-block-end-width" => edges.block_end = Some(px),
                _ => unreachable!(),
            }
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            let o = match value.trim() {
                "visible" => OverflowSpec::Visible,
                "hidden" => OverflowSpec::Hidden,
                "scroll" => OverflowSpec::Scroll,
                other => {
                    return Err(bad(
                        ctx,
                        name,
                        value,
                        format!("unknown overflow '{other}' (supported: visible, hidden, scroll)"),
                    ));
                }
            };
            match name {
                "overflow" => attrs.overflow = Some(o),
                "overflow-x" => attrs.overflow_x = Some(o),
                "overflow-y" => attrs.overflow_y = Some(o),
                _ => unreachable!(),
            }
        }
        "layout-boundary" => attrs.layout_boundary = matches!(value.trim(), "true" | "yes"),
        _ => return Ok(false),
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// W5.9: grid / baseline parsers
// ---------------------------------------------------------------------------

/// Parse `align-items` / `align-self` / `justify-items` / `justify-self`
/// /  `align` values. CSS Grid + W5.9 adds `baseline` to the legacy
/// `start/end/center/stretch` set.
fn parse_flex_align(ctx: &str, name: &str, value: &str) -> Result<FlexAlign, ParseError> {
    Ok(match value.trim() {
        "start" | "flex-start" => FlexAlign::Start,
        "end" | "flex-end" => FlexAlign::End,
        "center" => FlexAlign::Center,
        "stretch" => FlexAlign::Stretch,
        "baseline" => FlexAlign::Baseline,
        other => return Err(bad(ctx, name, value, format!("unknown align '{other}'"))),
    })
}

/// Parse a single CSS Grid track size - `<N>px`, `<N>fr`, `auto`,
/// `min-content`, `max-content`, or `minmax(<min>, <max>)`. Returns
/// the IR-side [`TrackSizeSpec`].
fn parse_track_size(ctx: &str, name: &str, value: &str) -> Result<TrackSizeSpec, ParseError> {
    let v = value.trim();
    if let Some(inner) = v.strip_prefix("minmax(").and_then(|s| s.strip_suffix(')')) {
        // Split on first top-level comma. minmax() never nests deeper
        // than one level in CSS Grid L1, so a flat split suffices.
        let mut depth = 0_i32;
        let mut split: Option<usize> = None;
        for (i, c) in inner.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    split = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(comma) = split else {
            return Err(bad(
                ctx,
                name,
                value,
                "minmax() requires two arguments separated by ','".into(),
            ));
        };
        let lhs = parse_track_size(ctx, name, &inner[..comma])?;
        let rhs = parse_track_size(ctx, name, &inner[comma + 1..])?;
        return Ok(TrackSizeSpec::MinMax(Box::new(lhs), Box::new(rhs)));
    }
    if v == "auto" {
        return Ok(TrackSizeSpec::Auto);
    }
    if v == "min-content" {
        return Ok(TrackSizeSpec::MinContent);
    }
    if v == "max-content" {
        return Ok(TrackSizeSpec::MaxContent);
    }
    if let Some(num) = v.strip_suffix("fr") {
        let f = parse_f32(ctx, name, num.trim())?;
        return Ok(TrackSizeSpec::Fr(f));
    }
    if let Some(num) = v.strip_suffix("px") {
        let n = parse_f32(ctx, name, num.trim())?;
        return Ok(TrackSizeSpec::Fixed(n));
    }
    // Bare number -> pixels.
    if v.parse::<f32>().is_ok() {
        let n = parse_f32(ctx, name, v)?;
        return Ok(TrackSizeSpec::Fixed(n));
    }
    Err(bad(ctx, name, value, format!("unknown track size '{v}'")))
}

/// Parse a `grid-template-rows` / `grid-template-columns` value into
/// a vector of track-size terms. Whitespace-separated; the W5.9
/// minimal subset doesn't yet support named lines or `repeat()`.
fn parse_track_list(ctx: &str, name: &str, value: &str) -> Result<Vec<TrackSizeSpec>, ParseError> {
    // Tokenise on whitespace, but keep `minmax(a, b)` together so the
    // commas inside the function don't split the outer list. The
    // tokeniser walks chars and tracks paren depth.
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut depth = 0_i32;
    for ch in value.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth -= 1;
                cur.push(ch);
            }
            c if c.is_whitespace() && depth == 0 => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    let mut out = Vec::with_capacity(tokens.len());
    for t in tokens {
        out.push(parse_track_size(ctx, name, &t)?);
    }
    Ok(out)
}

/// Parse `grid-row` / `grid-column` `<start>[/<end>]` values. A
/// single integer = start only, end auto-placed. A pair separated
/// by `/` = explicit start + end line numbers. CSS `span <N>` and
/// named lines are out of scope for the W5.9 subset.
///
/// `pub` so `lumenc`'s grid tests (which drive the parser front-end and
/// therefore stay in `lumenc`) can exercise it via the `parse::css`
/// re-export.
pub fn parse_grid_line_pair(ctx: &str, name: &str, value: &str) -> Result<(i16, i16), ParseError> {
    let v = value.trim();
    if let Some(idx) = v.find('/') {
        let lhs = v[..idx].trim();
        let rhs = v[idx + 1..].trim();
        let s = grid_line_to_i16(ctx, name, parse_i32(ctx, name, lhs)?);
        let e = grid_line_to_i16(ctx, name, parse_i32(ctx, name, rhs)?);
        return Ok((s, e));
    }
    let s = grid_line_to_i16(ctx, name, parse_i32(ctx, name, v)?);
    Ok((s, 0))
}

/// Grid line numbers are stored as `i16`. A value outside that range is
/// clamped (with a warning) rather than silently wrapping via `as i16`
/// (e.g. `grid-row: 40000` would have wrapped to a negative line).
fn grid_line_to_i16(ctx: &str, name: &str, v: i32) -> i16 {
    if v < i16::MIN as i32 || v > i16::MAX as i32 {
        let clamped = v.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        tracing::warn!(
            target: "lumenc::css",
            "{ctx} {{ {name} }}: grid line {v} out of range [{}, {}] - clamped to {clamped}",
            i16::MIN,
            i16::MAX,
        );
        clamped
    } else {
        v as i16
    }
}

// ---------------------------------------------------------------------------
// transition / shadow helpers (unchanged semantics)
// ---------------------------------------------------------------------------

/// CSS `ease`, the initial `transition-timing-function` and
/// `animation-timing-function`, used when an entry names no curve.
pub const DEFAULT_EASING: EasingIr = EasingIr::CubicBezier(0.25, 0.1, 0.25, 1.0);

/// Expand one `transition` / `transition-property` term into the
/// properties it names. `all` covers the whole animatable set; an
/// unanimatable or unknown name yields an empty list and a warning,
/// per the CSS rule that such entries are ignored rather than fatal.
/// Geometry props (width / height / padding ...) are excluded on
/// purpose: animating them would re-run layout every frame.
#[cfg(not(target_arch = "wasm32"))]
fn transition_properties_for(term: &str) -> Vec<TransitionPropertyIr> {
    if term == "all" {
        return TransitionPropertyIr::ALL.to_vec();
    }
    match TransitionPropertyIr::from_css_name(term) {
        Some(p) => vec![p],
        None => {
            tracing::warn!(
                target: "lumenc::css",
                "transition: property '{term}' is not animatable (animatable: all, opacity, \
                 background-color, color, border-color, box-shadow, border-radius, \
                 outline-color, transform, translate, rotate, scale, zoom) - entry ignored"
            );
            Vec::new()
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_transition(ctx: &str, name: &str, value: &str) -> Result<Vec<TransitionIr>, ParseError> {
    let mut out = Vec::new();
    for entry in split_top_level_commas(value) {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let parts: Vec<&str> = split_top_level_whitespace(entry);
        if parts.len() < 2 {
            return Err(bad(
                ctx,
                name,
                value,
                format!("expected '<property> <duration> [<easing>]' in entry '{entry}'"),
            ));
        }
        let properties = transition_properties_for(parts[0]);
        if properties.is_empty() {
            continue;
        }
        // Terms after the property come in any order: the first time
        // value is the duration, a second one is the delay, and whatever
        // is left names the curve.
        let mut duration_ms: Option<u32> = None;
        let mut delay_term: Option<&str> = None;
        let mut easing_terms: Vec<&str> = Vec::new();
        for term in &parts[1..] {
            match parse_duration_ms(ctx, name, term) {
                Ok(ms) if duration_ms.is_none() => duration_ms = Some(ms),
                Ok(_) => delay_term = Some(term),
                Err(_) => easing_terms.push(term),
            }
        }
        let easing = if easing_terms.is_empty() {
            DEFAULT_EASING
        } else {
            parse_easing(ctx, name, &easing_terms.join(" "))?
        };
        // A spring with no duration runs for as long as it takes to settle.
        let Some(duration_ms) = duration_ms.or_else(|| easing.settle_ms()) else {
            return Err(bad(
                ctx,
                name,
                value,
                format!("expected a duration ('Nms' or 'Ns') in entry '{entry}'"),
            ));
        };
        if let Some(delay) = delay_term {
            tracing::warn!(
                target: "lumenc::css",
                "transition: delay '{delay}' ignored - transitions start immediately"
            );
        }
        for property in properties {
            out.push(TransitionIr {
                property,
                duration_ms,
                easing: easing.clone(),
            });
        }
    }
    Ok(out)
}

fn parse_box_shadow(ctx: &str, name: &str, value: &str) -> Result<Vec<ShadowSpec>, ParseError> {
    let mut out = Vec::new();
    for entry in split_top_level_commas(value) {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let mut toks: Vec<&str> = entry.split_whitespace().collect();
        let inner = if toks.first().is_some_and(|t| *t == "inset") {
            toks.remove(0);
            true
        } else {
            false
        };
        if toks.len() != 4 && toks.len() != 5 {
            return Err(bad(
                ctx,
                name,
                value,
                format!("expected '[inset] <x> <y> <blur> [<spread>] <#color>' in entry '{entry}'"),
            ));
        }
        let spread = if toks.len() == 5 {
            parse_f32(ctx, name, toks[3])?
        } else {
            0.0
        };
        out.push(ShadowSpec {
            offset_x: parse_f32(ctx, name, toks[0])?,
            offset_y: parse_f32(ctx, name, toks[1])?,
            blur: parse_f32(ctx, name, toks[2])?,
            spread,
            color: parse_color(ctx, name, toks[if toks.len() == 5 { 4 } else { 3 }])?,
            inner,
        });
    }
    Ok(out)
}

/// Parse a CSS duration (`Nms` or `Ns`) into whole milliseconds. Shared
/// by every duration-valued property in the cascade (`transition-duration`,
/// `caret-blink`, `scrollbar-fade-delay`, `scrollbar-fade-duration`, ...);
/// `pub` so the markup parser (`lumenc::parse::html`, a separate crate)
/// reuses the same parser instead of duplicating the unit handling for
/// its mirrored inline-attribute table.
pub fn parse_duration_ms(ctx: &str, name: &str, raw: &str) -> Result<u32, ParseError> {
    if let Some(stripped) = raw.strip_suffix("ms") {
        let v: f32 = stripped
            .parse()
            .map_err(|e: std::num::ParseFloatError| bad(ctx, name, raw, e.to_string()))?;
        if v < 0.0 {
            return Err(bad(ctx, name, raw, "duration must be \u{2265} 0".into()));
        }
        return Ok(v.round() as u32);
    }
    if let Some(stripped) = raw.strip_suffix('s') {
        let v: f32 = stripped
            .parse()
            .map_err(|e: std::num::ParseFloatError| bad(ctx, name, raw, e.to_string()))?;
        if v < 0.0 {
            return Err(bad(ctx, name, raw, "duration must be \u{2265} 0".into()));
        }
        return Ok((v * 1000.0).round() as u32);
    }
    Err(bad(
        ctx,
        name,
        raw,
        format!("expected 'Nms' or 'Ns'; got '{raw}'"),
    ))
}

/// Parse one CSS timing function: `linear`, `ease`, `ease-in`, `ease-out`,
/// `ease-in-out` (the cubic Beziers CSS defines), `cubic-bezier()`,
/// `steps()`, `step-start`, `step-end` or `linear(...)`.
pub fn parse_easing(ctx: &str, name: &str, raw: &str) -> Result<EasingIr, ParseError> {
    use crate::layout_ir::StepPositionIr;
    let raw = raw.trim();
    let call = |f: &str| -> Option<&str> {
        raw.strip_prefix(f)
            .and_then(|r| r.trim_start().strip_prefix('('))
            .and_then(|r| r.strip_suffix(')'))
    };
    let num = |s: &str| -> Result<f32, ParseError> {
        s.trim()
            .parse::<f32>()
            .map_err(|e| bad(ctx, name, raw, format!("bad number '{}': {e}", s.trim())))
    };
    match raw {
        "linear" => return Ok(EasingIr::Linear),
        "ease" => return Ok(DEFAULT_EASING),
        "ease-in" => return Ok(EasingIr::CubicBezier(0.42, 0.0, 1.0, 1.0)),
        "ease-out" => return Ok(EasingIr::CubicBezier(0.0, 0.0, 0.58, 1.0)),
        "ease-in-out" => return Ok(EasingIr::CubicBezier(0.42, 0.0, 0.58, 1.0)),
        "step-start" => return Ok(EasingIr::Steps(1, StepPositionIr::Start)),
        "step-end" => return Ok(EasingIr::Steps(1, StepPositionIr::End)),
        _ => {}
    }
    if let Some(inside) = call("cubic-bezier") {
        let nums: Vec<f32> = inside.split(',').map(num).collect::<Result<_, _>>()?;
        if nums.len() != 4 {
            return Err(bad(
                ctx,
                name,
                raw,
                "cubic-bezier expects 4 comma-separated numbers".into(),
            ));
        }
        if !(0.0..=1.0).contains(&nums[0]) || !(0.0..=1.0).contains(&nums[2]) {
            return Err(bad(
                ctx,
                name,
                raw,
                "cubic-bezier x values must be between 0 and 1".into(),
            ));
        }
        return Ok(EasingIr::CubicBezier(nums[0], nums[1], nums[2], nums[3]));
    }
    if let Some(inside) = call("steps") {
        let args: Vec<&str> = inside.split(',').map(str::trim).collect();
        let n: u32 = args[0]
            .parse()
            .map_err(|e| bad(ctx, name, raw, format!("bad step count: {e}")))?;
        let pos = match args.get(1).copied() {
            None | Some("end" | "jump-end") => StepPositionIr::End,
            Some("start" | "jump-start") => StepPositionIr::Start,
            Some("jump-none") => StepPositionIr::None,
            Some("jump-both") => StepPositionIr::Both,
            Some(other) => {
                return Err(bad(
                    ctx,
                    name,
                    raw,
                    format!("unknown step position '{other}'"),
                ));
            }
        };
        let least = if pos == StepPositionIr::None { 2 } else { 1 };
        if n < least || args.len() > 2 {
            return Err(bad(
                ctx,
                name,
                raw,
                format!("steps() takes a count of at least {least} and one position"),
            ));
        }
        return Ok(EasingIr::Steps(n, pos));
    }
    if let Some(inside) = call("spring") {
        let nums: Vec<f32> = inside
            .split([',', ' '])
            .filter(|t| !t.trim().is_empty())
            .map(num)
            .collect::<Result<_, _>>()?;
        if nums.len() > 4 {
            return Err(bad(
                ctx,
                name,
                raw,
                "spring() takes up to four numbers: mass, stiffness, damping, velocity".into(),
            ));
        }
        let at = |i: usize, default: f32| nums.get(i).copied().unwrap_or(default);
        let (mass, stiffness, damping, velocity) =
            (at(0, 1.0), at(1, 100.0), at(2, 10.0), at(3, 0.0));
        if mass <= 0.0 || stiffness <= 0.0 || damping < 0.0 {
            return Err(bad(
                ctx,
                name,
                raw,
                "a spring needs a positive mass and stiffness and a damping of zero or more".into(),
            ));
        }
        return Ok(EasingIr::Spring {
            mass,
            stiffness,
            damping,
            velocity,
        });
    }
    if let Some(inside) = call("linear") {
        let mut stops: Vec<(f32, Vec<f32>)> = Vec::new();
        for stop in split_top_level_commas(inside) {
            let terms: Vec<&str> = stop.split_whitespace().collect();
            let Some((output, inputs)) = terms.split_first() else {
                return Err(bad(ctx, name, raw, "an empty linear() stop".into()));
            };
            if inputs.len() > 2 {
                return Err(bad(
                    ctx,
                    name,
                    raw,
                    "a linear() stop takes at most two positions".into(),
                ));
            }
            let inputs = inputs
                .iter()
                .map(|p| {
                    p.strip_suffix('%')
                        .ok_or_else(|| bad(ctx, name, raw, format!("'{p}' is not a percentage")))
                        .and_then(|n| num(n).map(|v| v / 100.0))
                })
                .collect::<Result<Vec<f32>, _>>()?;
            stops.push((num(output)?, inputs));
        }
        let Some(lumen_core::motion::Easing::Points(points)) =
            lumen_core::motion::Easing::linear_points(&stops)
        else {
            return Err(bad(
                ctx,
                name,
                raw,
                "linear() needs at least two stops".into(),
            ));
        };
        return Ok(EasingIr::Points(
            points.iter().map(|p| (p.input, p.output)).collect(),
        ));
    }
    Err(bad(ctx, name, raw, format!("unknown easing '{raw}'")))
}

/// Split on whitespace outside parentheses, so a function written with
/// spaces in its arguments stays one term.
pub(crate) fn split_top_level_whitespace(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' => {
                depth += 1;
                start.get_or_insert(i);
            }
            ')' => depth -= 1,
            c if c.is_whitespace() && depth <= 0 => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
            }
            _ => {
                start.get_or_insert(i);
            }
        }
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

// ---------------------------------------------------------------------------
// Lint mode helper - `lumenc lint --css-cascade` reports rules whose
// resolved value flips between legacy first-wins and new last-wins.
// ---------------------------------------------------------------------------

/// One diff finding emitted by [`cascade_lint`].
#[derive(Debug, Clone, PartialEq)]
pub struct CascadeDivergence {
    /// Selector text whose result flips between the two orderings.
    pub selector: String,
    /// Property name whose resolved value flipped.
    pub property: String,
    /// Value picked under legacy first-wins.
    pub first_wins: String,
    /// Value picked under conformant last-wins.
    pub last_wins: String,
}

/// Scan a parsed stylesheet and emit one [`CascadeDivergence`] per
/// (selector x property) pair whose resolved value differs between
/// the old first-wins ordering and the new last-wins ordering.
///
/// This is the audit's "compat regression escape valve": authors who
/// relied on the broken first-wins behaviour can run
/// `lumenc lint --css-cascade <dir>` and patch flagged rules ahead of
/// the next compiler upgrade.
pub fn cascade_lint(css: &Stylesheet) -> Vec<CascadeDivergence> {
    use std::collections::BTreeMap;
    let mut buckets: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for rule in &css.rules {
        for (sel_idx, _) in rule.selectors.iter().enumerate() {
            let sel_text = describe_selector_for_error(&rule.selectors, sel_idx);
            let entry = buckets.entry(sel_text).or_default();
            for decl in &rule.declarations {
                if decl.name.starts_with("--") {
                    continue;
                }
                entry
                    .entry(decl.name.clone())
                    .or_default()
                    .push(decl.value.clone());
            }
        }
    }
    let mut out = Vec::new();
    for (selector, props) in buckets {
        for (property, values) in props {
            if values.len() < 2 {
                continue;
            }
            let first = values.first().unwrap();
            let last = values.last().unwrap();
            if first != last {
                out.push(CascadeDivergence {
                    selector: selector.clone(),
                    property,
                    first_wins: first.clone(),
                    last_wins: last.clone(),
                });
            }
        }
    }
    out
}

// Split `s` on top-level commas (commas not nested inside parentheses),
// returning trimmed-inclusive slices. Duplicated from `lumenc`'s parser
// front-end (`parse_selector_list` needs it there); the value-list helpers
// (`parse_transition` / `parse_box_shadow`) and `apply_declaration` need it
// here.
pub(crate) fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth: i32 = 0;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

#[cfg(test)]
mod transition_tests {
    use super::*;

    #[test]
    fn parses_single_opacity_transition() {
        let out = parse_transition("ctx", "transition", "opacity 200ms ease-out").unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].property, TransitionPropertyIr::Opacity);
        assert_eq!(out[0].duration_ms, 200);
        assert_eq!(out[0].easing, EasingIr::CubicBezier(0.0, 0.0, 0.58, 1.0));
    }

    #[test]
    fn parses_comma_separated_entries() {
        let out = parse_transition(
            "ctx",
            "transition",
            "opacity 100ms linear, opacity 300ms ease-in",
        )
        .unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].easing, EasingIr::CubicBezier(0.42, 0.0, 1.0, 1.0));
        assert_eq!(out[1].duration_ms, 300);
    }

    #[test]
    fn drops_unsupported_property() {
        // Layout props are deliberately not animatable in v1 - they
        // parse-drop with a warn, never error.
        let out = parse_transition(
            "ctx",
            "transition",
            "width 100ms ease-out, opacity 200ms ease-out",
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].property, TransitionPropertyIr::Opacity);
    }

    #[test]
    fn parses_color_properties() {
        let out = parse_transition(
            "ctx",
            "transition",
            "bg 130ms ease, color 100ms linear, border-color 100ms linear",
        )
        .unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].property, TransitionPropertyIr::BackgroundColor);
        assert_eq!(out[1].property, TransitionPropertyIr::TextColor);
        assert_eq!(out[2].property, TransitionPropertyIr::BorderColor);
        // `ease` maps to the CSS ease cubic-bezier.
        assert!(matches!(out[0].easing, EasingIr::CubicBezier(..)));
    }

    #[test]
    fn longhands_combine_with_cycled_durations() {
        use crate::layout_ir::Attributes;
        let mut attrs = Attributes::default();
        apply_declaration(
            "ctx",
            "transition-property",
            "opacity, bg, border-color",
            &mut attrs,
        )
        .unwrap();
        apply_declaration("ctx", "transition-duration", "100ms, 200ms", &mut attrs).unwrap();
        apply_declaration("ctx", "transition-timing-function", "linear", &mut attrs).unwrap();
        let eff = attrs.effective_transitions();
        assert_eq!(eff.len(), 3);
        // Durations cycle over the property list (CSS repeat rule).
        assert_eq!(eff[0].duration_ms, 100);
        assert_eq!(eff[1].duration_ms, 200);
        assert_eq!(eff[2].duration_ms, 100);
        assert!(eff.iter().all(|t| t.easing == EasingIr::Linear));
    }

    #[test]
    fn shorthand_wins_over_longhands() {
        use crate::layout_ir::Attributes;
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "transition-property", "bg", &mut attrs).unwrap();
        apply_declaration("ctx", "transition-duration", "999ms", &mut attrs).unwrap();
        apply_declaration("ctx", "transition", "opacity 150ms ease-out", &mut attrs).unwrap();
        let eff = attrs.effective_transitions();
        assert_eq!(eff.len(), 1);
        assert_eq!(eff[0].property, TransitionPropertyIr::Opacity);
        assert_eq!(eff[0].duration_ms, 150);
    }

    #[test]
    fn accepts_seconds_duration() {
        let out = parse_transition("ctx", "transition", "opacity 0.25s").unwrap();
        assert_eq!(out[0].duration_ms, 250);
    }

    #[test]
    fn defaults_easing_to_ease() {
        // CSS initial `transition-timing-function`.
        let out = parse_transition("ctx", "transition", "opacity 200ms").unwrap();
        assert_eq!(out[0].easing, DEFAULT_EASING);
        assert_eq!(out[0].easing, parse_easing("ctx", "t", "ease").unwrap());
    }

    #[test]
    fn parses_every_timing_function_form() {
        use crate::layout_ir::StepPositionIr;
        let e = |v: &str| parse_easing("ctx", "t", v).unwrap();
        assert_eq!(e("ease-out"), EasingIr::CubicBezier(0.0, 0.0, 0.58, 1.0));
        assert_eq!(e("steps(4)"), EasingIr::Steps(4, StepPositionIr::End));
        assert_eq!(
            e("steps(3, jump-start)"),
            EasingIr::Steps(3, StepPositionIr::Start)
        );
        assert_eq!(e("step-end"), EasingIr::Steps(1, StepPositionIr::End));
        assert_eq!(
            e("linear(0, 0.25 75%, 1)"),
            EasingIr::Points(vec![(0.0, 0.0), (0.75, 0.25), (1.0, 1.0)])
        );
        assert!(parse_easing("ctx", "t", "steps(1, jump-none)").is_err());
        assert!(parse_easing("ctx", "t", "cubic-bezier(2, 0, 1, 1)").is_err());
        assert!(parse_easing("ctx", "t", "bounce").is_err());
        // A function written with spaces inside stays one term.
        let out =
            parse_transition("ctx", "transition", "transform 1s linear(0, 0.5 50%, 1)").unwrap();
        assert_eq!(out[0].property, TransitionPropertyIr::Transform);
        assert!(matches!(out[0].easing, EasingIr::Points(_)));
    }

    #[test]
    fn a_spring_with_no_duration_runs_until_it_settles() {
        let out = parse_transition("ctx", "transition", "transform spring(1 100 10)").unwrap();
        let settle = EasingIr::Spring {
            mass: 1.0,
            stiffness: 100.0,
            damping: 10.0,
            velocity: 0.0,
        }
        .settle_ms()
        .unwrap();
        assert_eq!(out[0].duration_ms, settle);
        let out = parse_transition("ctx", "transition", "transform 300ms spring()").unwrap();
        assert_eq!(out[0].duration_ms, 300, "an authored duration wins");
        assert!(parse_easing("ctx", "t", "spring(0 100 10)").is_err());
        assert!(parse_easing("ctx", "t", "spring(1, 2, 3, 4, 5)").is_err());
    }

    #[test]
    fn all_expands_to_every_animatable_property() {
        let out = parse_transition("ctx", "transition", "all 200ms linear").unwrap();
        assert_eq!(out.len(), TransitionPropertyIr::ALL.len());
        let props: Vec<_> = out.iter().map(|t| t.property).collect();
        assert_eq!(props, TransitionPropertyIr::ALL.to_vec());
        assert!(out.iter().all(|t| t.duration_ms == 200));
        assert!(out.iter().all(|t| t.easing == EasingIr::Linear));
    }

    #[test]
    fn all_shorthand_overrides_longhands() {
        // An `all` shorthand used to parse to an empty list, which then
        // lost to whatever the longhands said.
        let mut attrs = Attributes {
            transition_property: Some(vec![TransitionPropertyIr::Opacity]),
            transition_duration: Some(vec![900]),
            ..Default::default()
        };
        apply_declaration("ctx", "transition", "all 120ms", &mut attrs).unwrap();
        let eff = attrs.effective_transitions();
        assert_eq!(eff.len(), TransitionPropertyIr::ALL.len());
        assert!(eff.iter().all(|t| t.duration_ms == 120));
    }

    #[test]
    fn longhand_property_accepts_all() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "transition-property", "all", &mut attrs).unwrap();
        assert_eq!(
            attrs.transition_property.as_deref(),
            Some(&TransitionPropertyIr::ALL[..])
        );
    }

    #[test]
    fn delay_term_is_ignored_not_fatal() {
        // `transition: opacity 200ms 50ms` used to fail the whole
        // declaration on the delay term.
        let out = parse_transition("ctx", "transition", "opacity 200ms 50ms").unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].duration_ms, 200);
        assert_eq!(out[0].easing, DEFAULT_EASING);

        let out = parse_transition("ctx", "transition", "opacity 200ms ease-in 50ms").unwrap();
        assert_eq!(out[0].duration_ms, 200);
        assert_eq!(out[0].easing, EasingIr::CubicBezier(0.42, 0.0, 1.0, 1.0));
    }

    #[test]
    fn delay_longhand_is_recognized_and_ignored() {
        let mut attrs = Attributes::default();
        assert!(apply_declaration("ctx", "transition-delay", "50ms", &mut attrs).unwrap());
        assert!(attrs.transitions.is_empty());
    }

    #[test]
    fn the_animation_family_lands_on_the_element() {
        let mut attrs = Attributes::default();
        assert!(
            apply_declaration("ctx", "animation", "spin 2s linear infinite", &mut attrs).unwrap()
        );
        assert!(apply_declaration("ctx", "animation-play-state", "paused", &mut attrs).unwrap());
        let list = attrs.animation.effective();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "spin");
        assert_eq!(
            list[0].play_state,
            crate::animation::AnimationPlayStateIr::Paused
        );
    }

    #[test]
    fn a_state_rule_routes_its_animation_to_the_state() {
        let mut attrs = Attributes::default();
        let pseudo = SubjectPseudo {
            hover: true,
            ..SubjectPseudo::default()
        };
        assert!(
            apply_decl_for_pseudo("ctx", "animation", "pulse 1s", &pseudo, &mut attrs).unwrap()
        );
        assert!(attrs.animation.is_empty());
        assert_eq!(attrs.state_animations.hover.effective()[0].name, "pulse");
    }

    #[test]
    fn an_important_declaration_is_recorded() {
        let css = Stylesheet {
            rules: vec![Rule {
                selectors: parse_selector_list("tile").unwrap(),
                declarations: vec![
                    Declaration {
                        name: "opacity".into(),
                        value: "0.5".into(),
                        important: true,
                    },
                    Declaration {
                        name: "background".into(),
                        value: "#fff".into(),
                        important: false,
                    },
                ],
                origin: Origin::Author,
                source_order: 0,
                media: None,
                selector: Default::default(),
            }],
            at_rules: Vec::new(),
        };
        let mut ir = LayoutIR {
            root: Element {
                tag: "tile".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        apply_css(&mut ir, &css).unwrap();
        assert_eq!(ir.root.attrs.important, vec!["opacity".to_string()]);
    }

    #[test]
    fn cubic_bezier_with_spaces_survives_the_term_scan() {
        let out = parse_transition(
            "ctx",
            "transition",
            "opacity 200ms cubic-bezier(0.4, 0, 0.2, 1)",
        )
        .unwrap();
        assert_eq!(out[0].easing, EasingIr::CubicBezier(0.4, 0.0, 0.2, 1.0));
    }

    #[test]
    fn rejects_missing_duration() {
        assert!(parse_transition("ctx", "transition", "opacity").is_err());
    }

    #[test]
    fn parses_cubic_bezier() {
        let out = parse_transition(
            "ctx",
            "transition",
            "opacity 200ms cubic-bezier(0.4, 0, 0.2, 1)",
        )
        .unwrap();
        assert_eq!(out[0].easing, EasingIr::CubicBezier(0.4, 0.0, 0.2, 1.0));
    }
}

#[cfg(test)]
mod cascade_origin_tests {
    use super::*;

    fn subject(compound: CompoundSelector) -> SelectorBuf {
        SelectorBuf {
            chain: vec![(Combinator::Subject, compound)],
        }
    }

    fn rule(selector: SelectorBuf, origin: Origin, source_order: usize) -> Rule {
        Rule {
            selectors: vec![selector],
            declarations: Vec::new(),
            origin,
            source_order,
            media: None,
            selector: LegacySelectorShim::default(),
        }
    }

    /// A user-agent (skin) `textarea:hover` rule has higher specificity
    /// (0,1,1) than an author `.editor` rule (0,1,0), yet author origin
    /// dominates the cascade: the author rule must sort last (win). This
    /// is the notes-app "dark blue unreadable hover" fix: author
    /// `.editor { bg: var(--surface) }` beats skin `textarea:hover`.
    #[test]
    fn author_class_beats_user_agent_pseudo_despite_specificity() {
        // Skin rule: `textarea:hover` at the user-agent origin.
        let ua = rule(
            subject(CompoundSelector {
                tag: Some("textarea".to_string()),
                id: None,
                classes: Vec::new(),
                pseudo_classes: vec![PseudoClass::Hover],
                pseudo_element: None,
            }),
            Origin::UserAgent,
            0,
        );
        // Author rule: `.editor` at the author origin.
        let author = rule(
            subject(CompoundSelector {
                tag: None,
                id: None,
                classes: vec!["editor".to_string()],
                pseudo_classes: Vec::new(),
                pseudo_element: None,
            }),
            Origin::Author,
            1,
        );

        // Sanity: the UA rule really is more specific, so without the
        // origin term it would (wrongly) win the sort.
        assert!(
            ua.selectors[0].specificity() > author.selectors[0].specificity(),
            "test premise: UA textarea:hover must out-specific author .editor"
        );

        let css = Stylesheet {
            rules: vec![ua, author],
            ..Default::default()
        };
        // A hovered <textarea class="editor"> element.
        let me = ElementRef {
            tag: "textarea".to_string(),
            classes: vec!["editor".to_string()],
            id: None,
            child_index: 1,
            sibling_count: 1,
            siblings: None,
            state: None,
        };
        let matched =
            collect_matching_rules(&css, &MediaContext::default(), &me, &[], false, None, false);

        // Both rules match the element.
        assert_eq!(matched.len(), 2, "both rules should match");
        // Cascade sort is ascending -> last wins. Author (rule_idx 1)
        // must sort LAST despite the UA rule's higher specificity.
        assert_eq!(
            matched.last().unwrap().rule_idx,
            1,
            "author .editor must win over UA textarea:hover"
        );
        assert_eq!(matched.last().unwrap().origin, Origin::Author);
    }

    /// Within a single origin the existing (specificity, source_order)
    /// tie-break still applies; origin only dominates across origins.
    #[test]
    fn specificity_still_wins_within_same_origin() {
        let low = rule(
            subject(CompoundSelector {
                tag: Some("textarea".to_string()),
                id: None,
                classes: Vec::new(),
                pseudo_classes: Vec::new(),
                pseudo_element: None,
            }),
            Origin::Author,
            0,
        );
        let high = rule(
            subject(CompoundSelector {
                tag: None,
                id: None,
                classes: vec!["editor".to_string()],
                pseudo_classes: Vec::new(),
                pseudo_element: None,
            }),
            Origin::Author,
            1,
        );
        let css = Stylesheet {
            rules: vec![low, high],
            ..Default::default()
        };
        let me = ElementRef {
            tag: "textarea".to_string(),
            classes: vec!["editor".to_string()],
            id: None,
            child_index: 1,
            sibling_count: 1,
            siblings: None,
            state: None,
        };
        let matched =
            collect_matching_rules(&css, &MediaContext::default(), &me, &[], false, None, false);
        assert_eq!(matched.len(), 2);
        // Higher specificity `.editor` (rule_idx 1) wins within origin.
        assert_eq!(matched.last().unwrap().rule_idx, 1);
    }
}

#[cfg(test)]
mod query_surface_tests {
    use super::*;

    fn anc(tag: &str, classes: &[&str], id: Option<&str>) -> AncestorInfo {
        AncestorInfo::new(
            tag,
            classes.iter().map(|s| s.to_string()).collect(),
            id.map(|s| s.to_string()),
        )
    }

    fn one(src: &str) -> SelectorBuf {
        let list = parse_selector_list(src).unwrap();
        assert_eq!(list.len(), 1, "expected single selector for '{src}'");
        list.into_iter().next().unwrap()
    }

    #[test]
    fn parse_round_trips_basic_shapes() {
        assert_eq!(parse_selector_list("#save").unwrap().len(), 1);
        assert_eq!(parse_selector_list(".row").unwrap().len(), 1);
        assert_eq!(parse_selector_list("button").unwrap().len(), 1);
        assert_eq!(parse_selector_list("button.primary").unwrap().len(), 1);
        // Descendant and child chains yield multi-compound chains.
        assert_eq!(one(".card .row").chain.len(), 2);
        assert_eq!(one(".card > .row").chain.len(), 2);
        // Selector list splits on top-level commas.
        assert_eq!(parse_selector_list("#a, .b, c").unwrap().len(), 3);
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse_selector_list("").is_err());
        assert!(parse_selector_list("   ").is_err());
        assert!(parse_selector_list("#a,").is_err());
    }

    #[test]
    fn matches_id_class_tag() {
        let subject = anc("button", &["primary", "big"], Some("save"));
        assert!(selector_matches(&one("#save"), &subject, &[]));
        assert!(selector_matches(&one(".primary"), &subject, &[]));
        assert!(selector_matches(&one("button"), &subject, &[]));
        assert!(selector_matches(&one("button.primary"), &subject, &[]));
        assert!(selector_matches(&one(".primary.big"), &subject, &[]));
        assert!(!selector_matches(&one("#other"), &subject, &[]));
        assert!(!selector_matches(&one(".missing"), &subject, &[]));
        assert!(!selector_matches(&one("label"), &subject, &[]));
    }

    #[test]
    fn descendant_and_child_combinators() {
        // Tree: root.app > .card > button#save  (ancestors root-first).
        let ancestors = [anc("root", &["app"], None), anc("div", &["card"], None)];
        let subject = anc("button", &[], Some("save"));
        assert!(selector_matches(&one(".card button"), &subject, &ancestors));
        assert!(selector_matches(
            &one(".app .card #save"),
            &subject,
            &ancestors
        ));
        assert!(selector_matches(
            &one(".card > #save"),
            &subject,
            &ancestors
        ));
        // Child combinator binds to the immediate parent only.
        assert!(!selector_matches(
            &one(".app > #save"),
            &subject,
            &ancestors
        ));
        // Descendant that names a non-ancestor fails.
        assert!(!selector_matches(
            &one(".sidebar #save"),
            &subject,
            &ancestors
        ));
    }

    #[test]
    fn selector_matches_agrees_with_cascade_match_selector() {
        // Cross-check the public wrapper against the private matcher on
        // the same hand-built chain.
        let ancestors = [anc("root", &["theme-dark"], None)];
        let subject = anc("div", &["card"], None);
        let sel = one(".theme-dark .card");
        let me = subject.to_ref();
        let parents: Vec<ElementRef> = ancestors.iter().map(AncestorInfo::to_ref).collect();
        let ctx = NodeCtx {
            el: &me,
            ancestors: &parents,
            siblings: None,
            sibling_index: 0,
            has_element_children: true,
            text_body: None,
            is_root: false,
        };
        let via_private = match_selector(&sel, &ctx).is_some();
        let via_public = selector_matches(&sel, &subject, &ancestors);
        assert_eq!(via_private, via_public);
        assert!(via_public);
    }

    #[test]
    fn sibling_combinators_conservatively_fail() {
        let subject = anc("button", &["b"], None);
        let ancestors = [anc("root", &[], None)];
        // An `AncestorInfo` chain carries no sibling identity, so a
        // sibling step fails here. The full-tree cascade matches them.
        assert!(!selector_matches(&one(".a + .b"), &subject, &ancestors));
        assert!(!selector_matches(&one(".a ~ .b"), &subject, &ancestors));
    }

    #[test]
    fn root_pseudo_matches_only_root() {
        let root = anc("root", &[], None);
        assert!(selector_matches(&one(":root"), &root, &[]));
        let child = anc("div", &[], None);
        assert!(!selector_matches(
            &one(":root"),
            &child,
            &[anc("root", &[], None)]
        ));
    }
}

#[cfg(test)]
mod inline_style_tests {
    use super::*;

    #[test]
    fn inline_declaration_overrides_a_cascaded_value() {
        // Simulate the stylesheet cascade having resolved a blue color.
        let mut attrs = Attributes::default();
        apply_declaration("rule", "color", "#0000ff", &mut attrs).unwrap();
        assert_eq!(
            computed_property(&attrs, "color").as_deref(),
            Some("#0000ff")
        );
        // The inline layer (highest tier) beats it.
        assert!(apply_inline_declaration("color", "#ff0000", &mut attrs).unwrap());
        assert_eq!(
            computed_property(&attrs, "color").as_deref(),
            Some("#ff0000")
        );
    }

    #[test]
    fn computed_property_renders_common_props() {
        let mut attrs = Attributes::default();
        apply_inline_declaration("width", "120px", &mut attrs).unwrap();
        apply_inline_declaration("opacity", "0.5", &mut attrs).unwrap();
        assert_eq!(computed_property(&attrs, "width").as_deref(), Some("120px"));
        assert_eq!(computed_property(&attrs, "opacity").as_deref(), Some("0.5"));
        // An unmodeled property returns None rather than panicking.
        assert_eq!(computed_property(&attrs, "z-index"), None);
    }
}

/// Stylesheet-declaration coverage for the skin-tokens property batch
/// (widget geometry, caret/text, scrollbar). Each property here also has
/// an inline-markup-attribute counterpart in
/// `public/lumenc/tests/parse_skin_tokens.rs`; a property landing in only one of
/// the two tables is the exact bug this batch is guarding against.
#[cfg(test)]
mod skin_token_property_tests {
    use super::*;

    #[test]
    fn knob_inset_parses_px() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "knob-inset", "2px", &mut attrs).unwrap();
        assert_eq!(attrs.knob_inset, Some(2.0));
    }

    #[test]
    fn thumb_size_parses_bare_number_as_px() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "thumb-size", "20", &mut attrs).unwrap();
        assert_eq!(attrs.thumb_size, Some(20.0));
    }

    #[test]
    fn popup_gap_parses_px() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "popup-gap", "4px", &mut attrs).unwrap();
        assert_eq!(attrs.popup_gap, Some(4.0));
    }

    #[test]
    fn length_px_rejects_non_numeric() {
        // Malformed case for the "length px" value shape shared by
        // knob-inset / thumb-size / popup-gap / caret-width /
        // scrollbar-thickness / scrollbar-margin / scrollbar-min-thumb.
        let mut attrs = Attributes::default();
        assert!(apply_declaration("ctx", "knob-inset", "wide", &mut attrs).is_err());
    }

    #[test]
    fn progress_chunk_parses_fraction() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "progress-chunk", "0.35", &mut attrs).unwrap();
        assert_eq!(attrs.progress_chunk, Some(0.35));
    }

    #[test]
    fn progress_chunk_rejects_out_of_range() {
        // Malformed case for the "fraction 0.0-1.0" shape: out of range
        // is a hard error here (Lumen-native, no CSS clamping precedent).
        let mut attrs = Attributes::default();
        assert!(apply_declaration("ctx", "progress-chunk", "1.5", &mut attrs).is_err());
    }

    #[test]
    fn progress_chunk_rejects_non_numeric() {
        let mut attrs = Attributes::default();
        assert!(apply_declaration("ctx", "progress-chunk", "lots", &mut attrs).is_err());
    }

    #[test]
    fn disabled_opacity_parses_and_clamps() {
        // Mirrors the existing `opacity` property: out-of-range values
        // clamp rather than error, since this is the CSS-authored
        // stand-in for a plain alpha multiplier.
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "disabled-opacity", "0.4", &mut attrs).unwrap();
        assert_eq!(attrs.disabled_opacity_default, Some(0.4));
        apply_declaration("ctx", "disabled-opacity", "2.0", &mut attrs).unwrap();
        assert_eq!(attrs.disabled_opacity_default, Some(1.0));
    }

    #[test]
    fn disabled_opacity_is_distinct_from_pseudo_disabled_opacity() {
        // `disabled-opacity` (the generic fallback) and `:disabled {
        // opacity }` (the explicit state override, already modeled as
        // `disabled_opacity`) must not collide on one field.
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "disabled-opacity", "0.3", &mut attrs).unwrap();
        assert_eq!(attrs.disabled_opacity_default, Some(0.3));
        assert_eq!(attrs.disabled_opacity, None);
    }

    #[test]
    fn caret_width_parses_px() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "caret-width", "2px", &mut attrs).unwrap();
        assert_eq!(attrs.caret_width, Some(2.0));
    }

    #[test]
    fn caret_blink_parses_ms() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "caret-blink", "530ms", &mut attrs).unwrap();
        assert_eq!(attrs.caret_blink_ms, Some(530));
    }

    #[test]
    fn caret_blink_parses_seconds() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "caret-blink", "0.5s", &mut attrs).unwrap();
        assert_eq!(attrs.caret_blink_ms, Some(500));
    }

    #[test]
    fn duration_rejects_missing_unit() {
        // Malformed case for the "duration" shape shared by caret-blink
        // and the scrollbar-fade-* properties: a bare number without
        // `ms`/`s` is rejected, matching `transition-duration`.
        let mut attrs = Attributes::default();
        assert!(apply_declaration("ctx", "caret-blink", "500", &mut attrs).is_err());
    }

    #[test]
    fn password_character_parses_single_char() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "password-character", "*", &mut attrs).unwrap();
        assert_eq!(attrs.password_character, Some('*'));
    }

    #[test]
    fn password_character_accepts_non_ascii_scalar() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "password-character", "\u{2022}", &mut attrs).unwrap();
        assert_eq!(attrs.password_character, Some('\u{2022}'));
    }

    #[test]
    fn password_character_rejects_multiple_characters() {
        // Malformed case for the "single character" shape.
        let mut attrs = Attributes::default();
        assert!(apply_declaration("ctx", "password-character", "**", &mut attrs).is_err());
    }

    #[test]
    fn password_character_rejects_empty() {
        let mut attrs = Attributes::default();
        assert!(apply_declaration("ctx", "password-character", "", &mut attrs).is_err());
    }

    #[test]
    fn line_height_parses_unitless_multiplier() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "line-height", "1.2", &mut attrs).unwrap();
        assert_eq!(attrs.line_height, Some(LineHeightSpec::Multiplier(1.2)));
    }

    #[test]
    fn line_height_parses_px() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "line-height", "19px", &mut attrs).unwrap();
        assert_eq!(attrs.line_height, Some(LineHeightSpec::Px(19.0)));
    }

    #[test]
    fn line_height_unitless_and_px_are_distinct_variants() {
        // The whole point of `LineHeightSpec`: "1.2" and "1.2px" carry
        // different meanings and must not collapse to the same value.
        let mut a = Attributes::default();
        let mut b = Attributes::default();
        apply_declaration("ctx", "line-height", "1.2", &mut a).unwrap();
        apply_declaration("ctx", "line-height", "1.2px", &mut b).unwrap();
        assert_ne!(a.line_height, b.line_height);
    }

    #[test]
    fn line_height_rejects_negative() {
        // Malformed case for the "unitless-vs-px" shape.
        let mut attrs = Attributes::default();
        assert!(apply_declaration("ctx", "line-height", "-1", &mut attrs).is_err());
    }

    #[test]
    fn line_height_inherits_to_children() {
        // `line-height` set on a container must cascade down to a
        // non-matching child, mirroring the existing `font-size` /
        // `text-color` inheritance behavior modeled by `Inherited`.
        let mut ir = LayoutIR {
            root: Element {
                tag: "column".to_string(),
                children: vec![Element {
                    tag: "label".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        let css = Stylesheet {
            rules: vec![Rule {
                selectors: vec![SelectorBuf {
                    chain: vec![(
                        Combinator::Subject,
                        CompoundSelector {
                            tag: Some("column".to_string()),
                            id: None,
                            classes: Vec::new(),
                            pseudo_classes: Vec::new(),
                            pseudo_element: None,
                        },
                    )],
                }],
                declarations: vec![Declaration {
                    name: "line-height".to_string(),
                    value: "1.5".to_string(),
                    important: false,
                }],
                origin: Origin::Author,
                source_order: 0,
                media: None,
                selector: LegacySelectorShim::default(),
            }],
            ..Default::default()
        };
        apply_css(&mut ir, &css).unwrap();
        assert_eq!(
            ir.root.children[0].attrs.line_height,
            Some(LineHeightSpec::Multiplier(1.5))
        );
    }

    #[test]
    fn scrollbar_thickness_parses_px() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "scrollbar-thickness", "10px", &mut attrs).unwrap();
        assert_eq!(attrs.scrollbar_thickness, Some(10.0));
    }

    #[test]
    fn scrollbar_thickness_thin_parses_px() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "scrollbar-thickness-thin", "6px", &mut attrs).unwrap();
        assert_eq!(attrs.scrollbar_thickness_thin, Some(6.0));
    }

    #[test]
    fn scrollbar_margin_parses_px() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "scrollbar-margin", "2px", &mut attrs).unwrap();
        assert_eq!(attrs.scrollbar_margin, Some(2.0));
    }

    #[test]
    fn scrollbar_min_thumb_parses_px() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "scrollbar-min-thumb", "24px", &mut attrs).unwrap();
        assert_eq!(attrs.scrollbar_min_thumb, Some(24.0));
    }

    #[test]
    fn scrollbar_track_hover_parses_color() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "scrollbar-track-hover", "#334455", &mut attrs).unwrap();
        let c = attrs.scrollbar_track_hover.unwrap();
        assert!((c.g - (0x44 as f32 / 255.0)).abs() < 1e-6);
    }

    #[test]
    fn color_rejects_non_hex() {
        // Malformed case for the "colour" shape.
        let mut attrs = Attributes::default();
        assert!(apply_declaration("ctx", "scrollbar-track-hover", "blue", &mut attrs).is_err());
    }

    #[test]
    fn scrollbar_hover_boost_parses_number() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "scrollbar-hover-boost", "1.4", &mut attrs).unwrap();
        assert_eq!(attrs.scrollbar_hover_boost, Some(1.4));
    }

    #[test]
    fn scrollbar_fade_delay_parses_ms() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "scrollbar-fade-delay", "800ms", &mut attrs).unwrap();
        assert_eq!(attrs.scrollbar_fade_delay_ms, Some(800));
    }

    #[test]
    fn scrollbar_fade_duration_parses_seconds() {
        let mut attrs = Attributes::default();
        apply_declaration("ctx", "scrollbar-fade-duration", "0.2s", &mut attrs).unwrap();
        assert_eq!(attrs.scrollbar_fade_duration_ms, Some(200));
    }

    #[test]
    fn none_of_the_batch_is_pseudo_routed() {
        // All seventeen properties in this batch are plain,
        // always-applicable declarations - none represent a per-state
        // color/text/opacity/shadow/border swap, so none get a match arm
        // in `apply_decl_for_pseudo`. Confirm the fallthrough (silently
        // consumed, matching every other non-routed property) rather than
        // an error, so a stray `:hover { knob-inset: 2px }` doesn't break
        // the whole rule.
        let mut attrs = Attributes::default();
        let pseudo = SubjectPseudo {
            hover: true,
            ..Default::default()
        };
        assert!(apply_decl_for_pseudo("ctx", "knob-inset", "2px", &pseudo, &mut attrs).unwrap());
        assert_eq!(attrs.knob_inset, None);
    }
}

#[cfg(test)]
mod root_vars_tests {
    use super::*;

    /// A `:root { --name: value; ... }` rule, source-ordered at `order`
    /// within `sheet`. This is the `:root` pseudo-class, which is what
    /// carries custom properties in every shipped skin. It is a different
    /// selector from the `root` element that styles the `<root>` tag, and
    /// building the latter here is what let a bug in `root_vars` go
    /// unnoticed: it matched the element rule, which never holds a `--`
    /// declaration.
    fn root_rule(decls: &[(&str, &str)], order: usize) -> Rule {
        Rule {
            selectors: vec![SelectorBuf {
                chain: vec![(
                    Combinator::Subject,
                    CompoundSelector {
                        tag: None,
                        id: None,
                        classes: Vec::new(),
                        pseudo_classes: vec![PseudoClass::Root],
                        pseudo_element: None,
                    },
                )],
            }],
            declarations: decls
                .iter()
                .map(|(name, value)| Declaration {
                    name: name.to_string(),
                    value: value.to_string(),
                    important: false,
                })
                .collect(),
            origin: Origin::UserAgent,
            source_order: order,
            media: None,
            selector: LegacySelectorShim {
                tag: Some("root".to_string()),
                classes: Vec::new(),
            },
        }
    }

    #[test]
    fn root_vars_collects_custom_properties() {
        let sheet = Stylesheet {
            rules: vec![root_rule(&[("--lumen-window-bg", "#101012")], 0)],
            ..Default::default()
        };
        let vars = sheet.root_vars();
        assert_eq!(
            vars.get("lumen-window-bg").map(String::as_str),
            Some("#101012")
        );
    }

    #[test]
    fn later_root_rule_wins_over_earlier_for_same_name() {
        // Mirrors UA -> skin -> author precedence: `combined_rules` appends
        // layers in that order, so a later rule for the same `:root`
        // custom property overrides an earlier one - last wins.
        let sheet = Stylesheet {
            rules: vec![
                root_rule(&[("--lumen-window-bg", "#111111")], 0), // UA / skin
                root_rule(&[("--lumen-window-bg", "#222222")], 1), // author override
            ],
            ..Default::default()
        };
        assert_eq!(
            sheet.resolve_root_var("lumen-window-bg").as_deref(),
            Some("#222222")
        );
    }

    #[test]
    fn resolve_root_var_follows_nested_var_chain() {
        let sheet = Stylesheet {
            rules: vec![root_rule(
                &[
                    ("--lumen-accent", "#33c7ce"),
                    ("--lumen-window-bg", "var(--lumen-accent)"),
                ],
                0,
            )],
            ..Default::default()
        };
        assert_eq!(
            sheet.resolve_root_var("lumen-window-bg").as_deref(),
            Some("#33c7ce")
        );
    }

    #[test]
    fn resolve_root_var_none_when_undefined() {
        let sheet = Stylesheet {
            rules: vec![root_rule(&[("--lumen-accent", "#33c7ce")], 0)],
            ..Default::default()
        };
        assert_eq!(sheet.resolve_root_var("lumen-window-bg"), None);
    }

    #[test]
    fn structural_root_variant_is_not_a_defining_rule() {
        // `:root.dark { --x }` is a class-scoped structural override, not
        // the plain unconditional `:root` this helper resolves against -
        // it stays confined to the real per-element cascade.
        let mut rule = root_rule(&[("--lumen-window-bg", "#000000")], 0);
        // Push the class onto the real selector chain, not the legacy
        // shim: `root_vars` reads the chain, so a shim-only mutation would
        // leave the rule looking like a plain `:root` and the test would
        // pass without exercising anything.
        rule.selectors[0].chain[0]
            .1
            .classes
            .push("dark".to_string());
        let sheet = Stylesheet {
            rules: vec![rule],
            ..Default::default()
        };
        assert_eq!(sheet.resolve_root_var("lumen-window-bg"), None);
    }

    #[test]
    fn media_guarded_root_rule_is_excluded_even_when_it_sorts_last() {
        // Skins write light-first with a `@media (prefers-color-scheme:
        // dark)` override declared AFTER the base `:root` block, so a
        // naive "fold every :root rule, last wins" would silently prefer
        // dark regardless of the real OS preference - there is no live
        // `MediaContext` at the point this is consulted (see the doc
        // comment). The light (unconditioned) rule must still resolve.
        let base = root_rule(&[("--lumen-window-bg", "#fafafb")], 0);
        let mut dark = root_rule(&[("--lumen-window-bg", "#222226")], 1);
        dark.media = Some(MediaQuery {
            features: vec![MediaFeature::PrefersColorScheme(
                ColorSchemePreference::Dark,
            )],
        });
        let sheet = Stylesheet {
            rules: vec![base, dark],
            ..Default::default()
        };
        assert_eq!(
            sheet.resolve_root_var("lumen-window-bg").as_deref(),
            Some("#fafafb"),
            "a @media-guarded :root rule must not win over the unconditioned one"
        );
    }
}

#[cfg(test)]
mod palette_root_css_tests {
    //! `lumen-ir` has no CSS parser of its own (it lives in `lumenc`), so
    //! these check `palette_root_css`'s generated text structurally rather
    //! than by parsing it; `public/lumenc/tests/palette_theme.rs` and
    //! `public/lumenc/tests/window_clear_color.rs` exercise it through the real
    //! parser + cascade.
    use super::*;

    #[test]
    fn contains_a_base_root_block_and_a_dark_media_override() {
        let css = palette_root_css();
        assert!(
            css.starts_with(":root {"),
            "expected the light theme as the base :root block: {css}"
        );
        assert!(
            css.contains("@media (prefers-color-scheme: dark)"),
            "expected a dark override block: {css}"
        );
    }

    #[test]
    fn every_palette_role_appears_as_a_hyphenated_custom_property() {
        let css = palette_root_css();
        assert!(css.contains("--accent-color:"), "{css}");
        assert!(css.contains("--window-bg-color:"), "{css}");
        assert!(
            !css.contains("accent_color"),
            "role names must be hyphenated, not underscored"
        );
    }

    #[test]
    fn is_deterministic_across_calls() {
        // Iteration order over `Palette::colors` (a `HashMap`) is not
        // stable; the generator must sort before formatting so two calls -
        // and therefore two `combined_rules` `source_order` sequences in
        // separate `load_ir` / `compile_dir` runs - never disagree.
        assert_eq!(palette_root_css(), palette_root_css());
    }

    #[test]
    fn light_and_dark_blocks_disagree_on_window_bg() {
        // Sanity that the two variants actually carry different values -
        // otherwise the dark block would be a no-op and the media-exclusion
        // behavior in `Stylesheet::root_vars` would be untestable from the
        // generated source.
        let css = palette_root_css();
        let (light_part, dark_part) = css.split_once("@media").expect("has a dark block");
        assert!(light_part.contains("--window-bg-color: #fafafbff"));
        assert!(dark_part.contains("--window-bg-color: #222226ff"));
    }
}

#[cfg(test)]
mod media_query_text_tests {
    use super::*;

    #[test]
    fn every_feature_serializes_to_the_spelling_the_parser_reads() {
        let mq = MediaQuery {
            features: vec![
                MediaFeature::PrefersColorScheme(ColorSchemePreference::Dark),
                MediaFeature::PrefersReducedMotion(MotionPreference::Reduce),
                MediaFeature::PrefersContrast(ContrastPreference::More),
                MediaFeature::MinWidth(600.0),
                MediaFeature::MaxWidth(1200.5),
                MediaFeature::Width(800.0),
            ],
        };
        assert_eq!(
            media_query_to_css(&mq),
            "(prefers-color-scheme: dark) and (prefers-reduced-motion: reduce) and \
             (prefers-contrast: more) and (min-width: 600px) and (max-width: 1200.5px) and \
             (width: 800px)"
        );
    }

    #[test]
    fn the_no_preference_values_keep_their_own_spelling() {
        let one = |f: MediaFeature| media_query_to_css(&MediaQuery { features: vec![f] });
        assert_eq!(
            one(MediaFeature::PrefersColorScheme(
                ColorSchemePreference::NoPreference
            )),
            "(prefers-color-scheme: no-preference)"
        );
        assert_eq!(
            one(MediaFeature::PrefersColorScheme(
                ColorSchemePreference::Light
            )),
            "(prefers-color-scheme: light)"
        );
        assert_eq!(
            one(MediaFeature::PrefersReducedMotion(
                MotionPreference::NoPreference
            )),
            "(prefers-reduced-motion: no-preference)"
        );
        assert_eq!(
            one(MediaFeature::PrefersContrast(ContrastPreference::Less)),
            "(prefers-contrast: less)"
        );
        assert_eq!(
            one(MediaFeature::PrefersContrast(ContrastPreference::Custom)),
            "(prefers-contrast: custom)"
        );
        assert_eq!(
            one(MediaFeature::PrefersContrast(
                ContrastPreference::NoPreference
            )),
            "(prefers-contrast: no-preference)"
        );
    }

    /// A featureless query matches everything, and `all` is how CSS says so.
    #[test]
    fn a_query_with_no_features_is_all() {
        let mq = MediaQuery { features: vec![] };
        assert!(mq.matches(&MediaContext::default()));
        assert_eq!(media_query_to_css(&mq), "all");
    }
}

#[cfg(test)]
mod style_property_tests {
    use super::*;

    /// The table answers for the cascade, so every name in it must reach a
    /// match arm. A rejected value is fine (the name was recognized); only
    /// `Ok(false)`, the unknown-property answer, means the two disagree.
    #[test]
    fn style_property_table_matches_the_cascade() {
        for &name in STYLE_PROPERTIES {
            let mut attrs = Attributes::default();
            let applied = apply_declaration("test", name, "1", &mut attrs);
            assert!(
                !matches!(applied, Ok(false)),
                "`{name}` is in STYLE_PROPERTIES but the cascade does not apply it"
            );
            assert!(
                is_style_property(name),
                "`{name}` is in STYLE_PROPERTIES but is_style_property says otherwise"
            );
        }
    }

    #[test]
    fn standard_css_spellings_answer_for_their_lumen_slot() {
        for name in [
            "color",
            "background",
            "background-color",
            "border-radius",
            "flex-grow",
            "justify-content",
            "object-fit",
            "shrink",
            "white-space",
        ] {
            assert!(is_style_property(name), "`{name}` is a style property");
        }
    }

    #[test]
    fn anything_the_cascade_ignores_is_not_a_style_property() {
        for name in ["--brand", "float", "content", "", "bg-color"] {
            assert!(
                !is_style_property(name),
                "`{name}` is not a property the cascade applies"
            );
        }
    }
}

#[cfg(test)]
mod selector_text_tests {
    use super::*;

    /// The names `lumen-html` hands in. They are spelled out again here so
    /// a change on either side shows up as a failing test on the other;
    /// the crate that owns them checks this copy against its constants.
    const WEB: WebNames<'static> = WebNames {
        tag_class_prefix: "lm-",
        selected: "data-lm-selected",
        checked: "data-lm-checked",
        disabled: "data-lm-disabled",
        drag_over: "data-lm-drag-over",
        checkbox_part: "checkbox-box",
        radio_part: "radio-dot",
    };

    fn one(src: &str) -> SelectorBuf {
        parse_selector_list(src)
            .unwrap_or_else(|e| panic!("`{src}` does not parse: {e}"))
            .remove(0)
    }

    fn web(src: &str) -> String {
        selector_to_web(&one(src), &WEB)
    }

    /// The universal selector has no authored form the parser accepts on
    /// its own, so it is built rather than parsed.
    fn universal() -> SelectorBuf {
        SelectorBuf {
            chain: vec![(Combinator::Subject, CompoundSelector::default())],
        }
    }

    #[test]
    fn the_universal_selector_is_a_star_in_both_spellings() {
        assert_eq!(selector_to_css(&universal()), "*");
        assert_eq!(selector_to_web(&universal(), &WEB), "*");
    }

    #[test]
    fn lumen_spelling_round_trips_what_was_authored() {
        for src in [
            "button",
            "button#save.primary:hover",
            ".outer .inner > .x",
            ".a + .b ~ .c",
            ".row:not(.list > .row)",
            ":is(button, a):focus-visible",
        ] {
            assert_eq!(selector_to_css(&one(src)), src);
        }
    }

    #[test]
    fn a_tag_becomes_its_class_at_no_specificity() {
        assert_eq!(web("button"), ":where(.lm-button)");
        assert_eq!(web("root"), ":where(.lm-root)");
        assert_eq!(web("row > label"), ":where(.lm-row) > :where(.lm-label)");
        // The wrapper is what keeps a tag rule under a class rule: the
        // tag counts as `c` here and would count as a class without it.
        assert_eq!(
            one("button").specificity(),
            Specificity { a: 0, b: 0, c: 1 }
        );
    }

    #[test]
    fn classes_ids_and_structural_pseudos_are_left_alone() {
        assert_eq!(web("#save"), "#save");
        assert_eq!(web(".card:first-child"), ".card:first-child");
        assert_eq!(
            web("tile.card#main:hover"),
            ":where(.lm-tile)#main.card:hover"
        );
        for src in [":focus", ":focus-visible", ":active", ":empty", ":root"] {
            assert_eq!(web(&format!(".x{src}")), format!(".x{src}"));
        }
    }

    #[test]
    fn the_states_the_browser_cannot_see_become_their_mirrors() {
        assert_eq!(web(".tab:selected"), ".tab[data-lm-selected]");
        assert_eq!(web(".drop:drag-over"), ".drop[data-lm-drag-over]");
        // A real checkbox is checked in the browser's own eyes; a
        // `<toggle>` is a button, and only the mirror says so.
        assert_eq!(web(".t:checked"), ".t:is(:checked, [data-lm-checked])");
        assert_eq!(web(".t:disabled"), ".t:is(:disabled, [data-lm-disabled])");
    }

    #[test]
    fn a_checkbox_state_follows_the_element_it_is_on() {
        // The fill is the indicator's on the desktop, so it is the
        // control's here; the row is what the browser focuses through.
        assert_eq!(
            web("checkbox:checked"),
            ":where(.lm-checkbox) > .checkbox-box:is(:checked, [data-lm-checked])"
        );
        assert_eq!(
            web("radio:selected"),
            ":where(.lm-radio) > .radio-dot[data-lm-selected]"
        );
        assert_eq!(web("checkbox:focus"), ":where(.lm-checkbox):focus-within");
        assert_eq!(
            web("radio:focus-visible"),
            ":where(.lm-radio):has(:focus-visible)"
        );
        // What is left describes the row, and everything a rule says about
        // the row stays on it.
        assert_eq!(web("checkbox:hover"), ":where(.lm-checkbox):hover");
        assert_eq!(
            web("checkbox:disabled"),
            ":where(.lm-checkbox):is(:disabled, [data-lm-disabled])"
        );
        assert_eq!(
            web("checkbox.dense:hover:checked"),
            ":where(.lm-checkbox).dense:hover > .checkbox-box:is(:checked, [data-lm-checked])"
        );
        // A state written without one of those tags is untouched.
        assert_eq!(web(".t:checked"), ".t:is(:checked, [data-lm-checked])");
    }

    #[test]
    fn a_redirected_state_keeps_the_rest_of_the_selector() {
        // The subject moves to the control, so what stands to the left of
        // it still has to reach the row.
        assert_eq!(
            web("column > checkbox:checked"),
            ":where(.lm-column) > :where(.lm-checkbox) > .checkbox-box:is(:checked, [data-lm-checked])"
        );
        assert_eq!(
            web(".panel radio:checked"),
            ".panel :where(.lm-radio) > .radio-dot:is(:checked, [data-lm-checked])"
        );
        // A row state written after the one that moves stays on the row,
        // whatever order the author wrote them in.
        assert_eq!(
            web("radio:selected:disabled"),
            ":where(.lm-radio):is(:disabled, [data-lm-disabled]) > .radio-dot[data-lm-selected]"
        );
        // Both states the indicator carries land on it together.
        assert_eq!(
            web("checkbox:checked:selected"),
            ":where(.lm-checkbox) > .checkbox-box:is(:checked, [data-lm-checked])[data-lm-selected]"
        );
    }

    #[test]
    fn selector_list_arguments_are_rewritten_too() {
        assert_eq!(
            web(":is(button, a)"),
            ":is(:where(.lm-button), :where(.lm-a))"
        );
        assert_eq!(
            web(".row:not(.list > row:selected)"),
            ".row:not(.list > :where(.lm-row)[data-lm-selected])"
        );
        assert_eq!(
            web(":where(:not(label))"),
            ":where(:not(:where(.lm-label)))"
        );
    }

    #[test]
    fn nth_child_is_written_the_way_css_reads_it() {
        assert_eq!(web(":nth-child(2n+1)"), ":nth-child(2n+1)");
        assert_eq!(web(":nth-child(odd)"), ":nth-child(2n+1)");
        assert_eq!(web(":nth-child(3)"), ":nth-child(3)");
        // `2n+-1` is not something a browser reads.
        assert_eq!(web(":nth-child(2n-1)"), ":nth-child(2n-1)");
        assert_eq!(
            selector_to_css(&one(":nth-child(2n-1)")),
            ":nth-child(2n-1)"
        );
    }
}

#[cfg(test)]
mod own_declaration_tests {
    use super::*;

    /// An element's own declarations that read a `var()` resolve against its
    /// scope, its own custom properties included; one that cannot resolve,
    /// or names no property, is skipped with a warning naming the element.
    #[test]
    fn own_declarations_resolve_against_the_element_scope() {
        let sheet = Stylesheet::default();
        let media = MediaContext::default();
        let node = AncestorInfo::new("tile", Vec::new(), None).with_declarations(vec![
            ("--accent".to_string(), "#ff0000".to_string()),
            ("bg".to_string(), "var(--accent)".to_string()),
            ("no-such-property".to_string(), "var(--accent)".to_string()),
            ("text-color".to_string(), "var(--missing)".to_string()),
        ]);
        let mut walk = RestyleWalk::new(&sheet, &media, &[]);
        let attrs = walk.resolve(&node);
        assert_eq!(computed_property(&attrs, "bg").as_deref(), Some("#ff0000"));
        let warnings = walk.take_warnings();
        let named: Vec<&str> = warnings.iter().map(|w| w.property.as_str()).collect();
        assert_eq!(named, ["no-such-property", "text-color"]);
        assert!(warnings.iter().all(|w| w.selector == "<tile>"));
    }
}

#[cfg(test)]
mod zoom_tests {
    use super::*;

    fn sheet(rules: &[(&str, &str)]) -> Stylesheet {
        Stylesheet {
            rules: rules
                .iter()
                .enumerate()
                .map(|(i, (selector, value))| Rule {
                    selectors: parse_selector_list(selector).unwrap(),
                    declarations: vec![Declaration {
                        name: "zoom".into(),
                        value: (*value).into(),
                        important: false,
                    }],
                    origin: Origin::Author,
                    source_order: i,
                    media: None,
                    selector: Default::default(),
                })
                .collect(),
            at_rules: Vec::new(),
        }
    }

    fn tree() -> LayoutIR {
        LayoutIR {
            root: Element {
                tag: "root".into(),
                children: vec![Element {
                    tag: "tile".into(),
                    attrs: Box::new(Attributes {
                        classes: vec!["card".into()],
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn zoom_takes_a_number_a_percentage_or_normal() {
        for (value, want) in [
            ("1.5", 1.5),
            ("150%", 1.5),
            ("normal", 1.0),
            ("0", 1.0),
            ("0%", 1.0),
            (" 2 ", 2.0),
        ] {
            let mut attrs = Attributes::default();
            apply_declaration("ctx", "zoom", value, &mut attrs).unwrap();
            assert_eq!(attrs.zoom, Some(want), "zoom: {value}");
        }
        for value in ["-1", "-50%", "big", "2px"] {
            let mut attrs = Attributes::default();
            assert!(
                apply_declaration("ctx", "zoom", value, &mut attrs).is_err(),
                "zoom: {value} is invalid"
            );
        }
        let mut attrs = Attributes::default();
        apply_inline_declaration("zoom", "125%", &mut attrs).unwrap();
        assert_eq!(computed_property(&attrs, "zoom").as_deref(), Some("1.25"));
    }

    #[test]
    fn zoom_on_the_root_applies_without_a_warning() {
        let mut ir = tree();
        let warnings = apply_css(&mut ir, &sheet(&[(":root", "1.25")])).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(ir.root.attrs.zoom, Some(1.25));
        assert_eq!(
            ir.root.children[0].attrs.zoom, None,
            "zoom is not inherited"
        );
    }

    #[test]
    fn zoom_off_the_root_warns() {
        let mut ir = tree();
        let warnings = apply_css(&mut ir, &sheet(&[(".card", "2")])).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].selector, ".card");
        assert_eq!(warnings[0].property, "zoom");
        assert!(warnings[0].message.contains(":root only"));

        // An element's own declaration warns too, naming the element.
        let mut ir = tree();
        ir.root.children[0].attrs.zoom = Some(2.0);
        let warnings = apply_css(&mut ir, &sheet(&[])).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].selector, "tile.card");
    }

    #[test]
    fn zoom_transitions() {
        assert_eq!(
            TransitionPropertyIr::from_css_name("zoom"),
            Some(TransitionPropertyIr::Zoom)
        );
        assert!(TransitionPropertyIr::ALL.contains(&TransitionPropertyIr::Zoom));
    }
}
