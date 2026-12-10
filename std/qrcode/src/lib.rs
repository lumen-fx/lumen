//! A `<qr-code>` element: the QR code of the text in its `value` attribute.
//!
//! ```html
//! <qr-code value="https://lumenfx.dev" error-correction="Q" />
//! ```
//!
//! | Attribute | Values | Default |
//! |-----------|--------|---------|
//! | `value` | the text to encode | empty, which draws no symbol |
//! | `error-correction` | `L`, `M`, `Q`, `H` | `M` |
//! | `quiet-zone` | the light margin around the symbol, in modules | `4` |
//!
//! CSS paints it: `color` is the dark modules, `background-color` the light
//! ones and the quiet zone. The symbol is the largest square of whole
//! modules that fits the element's content box, centred in it, and drawn as
//! vector shapes on every render backend, so it is sharp at any size and any
//! display scale. The module's user-agent stylesheet makes the element a
//! square, black on white; any stylesheet overrides it.
//!
//! The web half draws the same symbol as inline SVG. Both halves encode the
//! text the same way, so one value gives one symbol on every target.
//!
//! ```toml
//! [dependencies]
//! lumen-qrcode = { bundled = true }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod encode;
pub mod paint;

use std::collections::HashMap;
use std::sync::Arc;

pub use encode::{Level, Symbol, encode};

use lumen_module::lumen_core::app::{App, Plugin};
use lumen_module::lumen_core::components::{LumenAttributes, LumenTag};
use lumen_module::lumen_core::native::next_revision;
use lumen_module::lumen_core::prelude::*;
use lumen_module::lumen_core::render_world::FrameDirty;
use lumen_module::lumen_script::ScriptSet;

use crate::paint::{EXTENSION_ID, QrPainter, extract_qr_codes};

/// The markup tag this module answers for.
pub const TAG: &str = "qr-code";

/// The module's name, as an app declares it.
pub const NAME: &str = "lumen-qrcode";

/// The web half's descriptor.
pub const DESCRIPTOR: &str = include_str!("../web/lumen-addon.toml");

/// The quiet zone a `<qr-code>` that does not say gets, in modules: what the
/// QR specification asks for.
pub const DEFAULT_QUIET_ZONE: usize = 4;

/// The widest quiet zone an element may ask for, in modules.
pub const MAX_QUIET_ZONE: usize = 64;

/// The default look: a square, dark modules on a light ground, so any reader
/// scans it whatever the app's theme. Token-reachable, and every app
/// stylesheet overrides it.
pub const UA_CSS: &str = "qr-code {
    width: var(--lumen-qr-code-size, 160px);
    aspect-ratio: 1;
    color: var(--lumen-qr-code-color, #000000);
    background-color: var(--lumen-qr-code-background, #ffffff);
}
";

/// A `<qr-code>` this module has encoded.
#[derive(Component, Clone, Debug, Default)]
pub struct QrSymbol {
    /// The symbol, or `None` when the value is empty or does not fit.
    pub symbol: Option<Arc<Symbol>>,
    /// The quiet zone, in modules.
    pub quiet_zone: usize,
    /// A new value whenever the symbol or its quiet zone changes, never one
    /// another element has had.
    pub revision: u64,
}

/// What a `<qr-code>`'s attributes ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    value: String,
    level: Level,
    quiet_zone: usize,
}

impl Asked {
    fn read(attrs: Option<&LumenAttributes>) -> Self {
        let attr = |name: &str| attrs.and_then(|a| a.get(name)).unwrap_or_default();
        Self {
            value: attr("value").to_string(),
            level: Level::parse(attr("error-correction")),
            quiet_zone: quiet_zone(attr("quiet-zone")),
        }
    }
}

/// The quiet zone a `quiet-zone` attribute asks for: a whole number of
/// modules, capped at [`MAX_QUIET_ZONE`] however many digits it has, and the
/// default for anything else (`3px`, `2.5`, `-1`). The web half reads it the
/// same way, so one attribute draws one margin on every target.
fn quiet_zone(text: &str) -> usize {
    let text = text.trim();
    let digits = text.strip_prefix('+').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return DEFAULT_QUIET_ZONE;
    }
    digits
        .parse::<usize>()
        .map_or(MAX_QUIET_ZONE, |n| n.min(MAX_QUIET_ZONE))
}

/// QR codes for a Lumen app: install it and `<qr-code>` elements exist.
///
/// Ships as the bundled `lumen-qrcode` runtime module (an app declares
/// `lumen-qrcode = { bundled = true }` under `[dependencies]`), and works the
/// same added as an ordinary plugin in a static build.
#[derive(Debug, Clone, Copy, Default)]
pub struct QrCodePlugin;

impl Plugin for QrCodePlugin {
    fn build(self, app: &mut App) {
        lumen_module::lumen_widget::register_widget_tag_owned(TAG);
        app.add_ua_stylesheet(NAME, UA_CSS);
        app.add_extract_fn(extract_qr_codes);
        app.register_native_painter(EXTENSION_ID, QrPainter);
        // After every handler that could set an attribute this tick, so the
        // frame the tick draws shows the symbol it asked for.
        app.add_systems(
            TickStage::Systems,
            encode_qr_codes
                .after(ScriptSet::Dispatch)
                .after(ScriptSet::Ready)
                .after(ScriptSet::Frame)
                .after(ScriptSet::Timers),
        );
    }
}

/// Elements that appeared or whose attributes changed this tick.
type Touched<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static LumenTag,
        Option<&'static LumenAttributes>,
        Option<&'static QrSymbol>,
    ),
    Or<(Added<LumenTag>, Changed<LumenAttributes>)>,
>;

/// Encode every `<qr-code>` that appeared or whose attributes changed.
fn encode_qr_codes(
    mut commands: Commands,
    touched: Touched,
    mut gone: RemovedComponents<QrSymbol>,
    mut asked_for: Local<HashMap<Entity, Asked>>,
    mut frame_dirty: Option<ResMut<FrameDirty>>,
) {
    for entity in gone.read() {
        asked_for.remove(&entity);
    }
    let mut changed = false;
    for (entity, tag, attrs, current) in &touched {
        if &*tag.0 != TAG {
            continue;
        }
        let asked = Asked::read(attrs);
        // An attribute other than these three changed: the symbol stands.
        if current.is_some() && asked_for.get(&entity) == Some(&asked) {
            continue;
        }
        let symbol = if asked.value.is_empty() {
            None
        } else {
            match encode(&asked.value, asked.level) {
                Ok(symbol) => Some(Arc::new(symbol)),
                Err(reason) => {
                    lumen_module::lumen_core::warn_line!("lumen-qrcode: {reason}");
                    None
                }
            }
        };
        commands.entity(entity).insert(QrSymbol {
            symbol,
            quiet_zone: asked.quiet_zone,
            // Unique across elements, not just rising per element: the
            // frame diff takes a leaf with the same revision at the same
            // place for the same pixels, so a code that replaces another
            // where it stood must not count from the same start.
            revision: next_revision(),
        });
        asked_for.insert(entity, asked);
        changed = true;
    }
    if changed && let Some(frame_dirty) = frame_dirty.as_deref_mut() {
        frame_dirty.dirty = true;
    }
}

lumen_module::lumen_module!("lumen-qrcode", |_config: lumen_module::ModuleConfig| {
    QrCodePlugin
});

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs(pairs: &[(&str, &str)]) -> LumenAttributes {
        let mut attrs = LumenAttributes::default();
        for (k, v) in pairs {
            attrs.set(k, *v);
        }
        attrs
    }

    #[test]
    fn missing_attributes_take_their_defaults() {
        let asked = Asked::read(None);
        assert_eq!(asked.value, "");
        assert_eq!(asked.level, Level::Medium);
        assert_eq!(asked.quiet_zone, DEFAULT_QUIET_ZONE);
    }

    #[test]
    fn the_attributes_are_read() {
        let asked = Asked::read(Some(&attrs(&[
            ("value", "hi"),
            ("error-correction", "H"),
            ("quiet-zone", "2"),
        ])));
        assert_eq!(
            asked,
            Asked {
                value: "hi".to_string(),
                level: Level::High,
                quiet_zone: 2,
            }
        );
    }

    #[test]
    fn a_quiet_zone_that_is_no_count_is_the_default_and_a_huge_one_is_capped() {
        let read = |q: &str| Asked::read(Some(&attrs(&[("quiet-zone", q)]))).quiet_zone;
        assert_eq!(read("-1"), DEFAULT_QUIET_ZONE);
        assert_eq!(read("wide"), DEFAULT_QUIET_ZONE);
        assert_eq!(read("0"), 0);
        assert_eq!(read("100000"), MAX_QUIET_ZONE);
    }

    #[test]
    fn a_quiet_zone_reads_whole_numbers_only_the_way_the_web_half_does() {
        let read = |q: &str| Asked::read(Some(&attrs(&[("quiet-zone", q)]))).quiet_zone;
        assert_eq!(read(" 2 "), 2);
        assert_eq!(read("+2"), 2);
        assert_eq!(read("3px"), DEFAULT_QUIET_ZONE);
        assert_eq!(read("2.5"), DEFAULT_QUIET_ZONE);
        assert_eq!(read("1e2"), DEFAULT_QUIET_ZONE);
        assert_eq!(read("-0"), DEFAULT_QUIET_ZONE);
        assert_eq!(read(""), DEFAULT_QUIET_ZONE);
        // More digits than a usize holds is still a huge count.
        assert_eq!(read("99999999999999999999999"), MAX_QUIET_ZONE);
    }

    #[test]
    fn the_web_half_declares_the_element_and_no_functions() {
        let addon =
            lumen_module::describe_web_half(NAME, DESCRIPTOR).expect("the descriptor reads");
        assert!(addon.functions.is_empty());
        assert_eq!(addon.elements.len(), 1);
        assert_eq!(addon.elements[0].tag, TAG);
    }
}
