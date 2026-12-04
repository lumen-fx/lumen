//! `lumen-ir` - the runtime-shared intermediate representation for Lumen.
//!
//! This crate owns the data model that both the compiler (`lumenc`) and the
//! parser-free runtime consume:
//!
//! - [`layout_ir`] - [`LayoutIR`](layout_ir::LayoutIR), the tree of styled
//!   elements decoupled from ECS spawning, plus the `From` impls that convert
//!   each IR spec into its `lumen_core` / `lumen_primitives` runtime type.
//! - [`animation`] - CSS `animation-*` declarations and `@keyframes` bodies.
//! - [`css`] - the CSS AST ([`Stylesheet`](css::Stylesheet)) and the
//!   Cascade-5 application / re-application logic. The hand-rolled front-end
//!   that *parses* CSS text into a [`Stylesheet`](css::Stylesheet) still lives
//!   in `lumenc::parse::css`; this crate owns the data + the cascade.
//! - [`interpolate`] - the `{...}` placeholder resolver a `<for>` row and a
//!   fragment instance are built with, shared by the runtime and the web
//!   emitter so both write the same text.
//! - [`fragment`] - [`Fragment`](fragment::Fragment), the named reusable
//!   markup subtree, and the [`FragmentTable`](fragment::FragmentTable) an
//!   app declares.
//! - [`translate`] - the `translatable="key"` resolver, shared by the spawner
//!   and the web emitter so an app run in a locale and a page built for it
//!   show the same strings.
//! - [`menu`] - the element trees a `<menu>` popup and an in-window menu
//!   bar are built from, shared by the parser and the runtime.
//! - [`transform`] - CSS `transform` and its individual properties.
//! - [`values`] - shared attribute/property value parsers.
//! - [`css_vars`] - the `var(--name [, fallback])` resolver.
//! - [`artifact`] - the AOT compiled-app container (`lumenc build` output).
//! - [`format_marker`] - the artifact format a runtime reads, as its own
//!   files carry it.
//!
//! `lumenc` re-exports every module here so existing `lumenc::...` paths stay
//! valid.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod addon;
pub mod animation;
pub mod artifact;
pub mod calc;
pub mod css;
pub mod css_vars;
pub mod format_marker;
pub mod fragment;
pub mod interpolate;
pub mod layout_ir;
pub mod menu;
pub mod source_map;
pub mod transform;
pub mod translate;
pub mod values;

/// IR -> runtime-component `From` conversions (orphan-rule home for the
/// `Attributes`/value-spec -> `lumen_core`/`lumen_primitives` impls).
mod convert;
pub use convert::typography_role_to_px;
