//! CSS subset parser + cascade application.
//!
//! Grammar accepted (a documented subset of CSS Selectors-4 +
//! Cascade-5 + Media-Queries-5):
//!
//! ```text
//! stylesheet  := (at_rule | rule)*
//! at_rule     := "@media" media_query "{" (at_rule | rule)* "}"
//!              | "@starting-style" "{" (at_rule | rule)* "}"
//!              | "@keyframes" prelude "{" <verbatim> "}"
//!              | "@font-face" "{" <verbatim> "}"
//! rule        := selector_list "{" declaration* "}"
//! selector_list := compound (combinator compound)* ("," compound (combinator compound)*)*
//! combinator  := " " | ">" | "+" | "~"
//! compound    := tag? ("." class | "#" id | ":" pseudo_class)* ("::" "placeholder")?
//! pseudo_class:= "hover" | "focus" | "focus-visible" | "active"
//!              | "disabled" | "checked" | "selected"
//!              | "first-child" | "last-child"
//!              | "only-child" | "empty" | "root"
//!              | "nth-child(" an_plus_b ")"
//!              | "is(" selector_list ")"
//!              | "where(" selector_list ")"
//!              | "not(" selector_list ")"
//! declaration := ident ":" value ("!important")? ";"
//! ```
//!
//! Comments `/* ... */` are stripped. Tokenisation goes through a
//! hand-rolled scanner that mirrors the relevant subset of W3C
//! Syntax-3. The scanner is what the parser uses; the supported
//! selector and value coverage is narrow enough that a general CSS
//! tokeniser would cost more than it saves.
//!
//! ## Cascade ordering
//!
//! Per CSS Cascade-5 section 6.4: origin -> importance -> specificity -> source
//! order, and **later** rules win at equal weight (section 6.4.4). Within
//! `apply_css`, HTML inline attrs (origin: inline) beat CSS attrs
//! (origin: user/UA) - preserving the long-standing rule that
//! `<tile width="50px"/>` overrides `.t { width: 100px }`. Inline
//! `!important` is not authorable; user `!important` lifts a CSS
//! declaration above its origin's normal block.

// The CSS AST + Cascade-5 application moved to `lumen-ir`; re-export them so
// `lumenc::parse::css::{Stylesheet, apply_css, CssWarning, MediaContext, ...}`
// paths - and the tests below - keep resolving unchanged. `parse_css` (the
// hand-rolled front-end that PRODUCES a `Stylesheet`) stays here.
pub use lumen_ir::css::*;

use crate::layout_ir::ParseError;
// The cascade tests below (kept here because they drive the `parse_html` /
// `parse_css` front-end) reach these layout_ir types unqualified via
// `use super::*`.
#[cfg(test)]
use crate::layout_ir::{Attributes, DisplaySpec, Element, FlexAlign, LayoutIR, TrackSizeSpec};

// Top-level parser
// ---------------------------------------------------------------------------

/// Maximum nesting depth for `@media` blocks (selector lists have the same
/// cap, in `lumen_ir::css::parse_selector_list`). Past this, the parser returns
/// a `ParseError` rather than recursing further - the recursion is unbounded
/// on hostile input and a stack overflow is a SIGSEGV, not a catchable panic.
const MAX_NEST_DEPTH: u32 = 32;

/// Parse a CSS source string into a [`Stylesheet`].
///
/// An error names the byte of `src` it is at ([`ParseError::offset`]): the
/// start of the rule it is in, or of the declaration it is about.
pub fn parse_css(src: &str) -> Result<Stylesheet, ParseError> {
    let (cleaned, removed) = strip_comments(src);
    let mut input = cleaned.as_str();
    let mut rules = Vec::new();
    let mut at_rules: Vec<AtRule> = Vec::new();
    let mut next_order = 0usize;
    // The parser counts in the text with the comments taken out; an offset
    // it reports goes back into `src` by putting them back.
    let in_source = |offset: usize| {
        offset
            + removed
                .iter()
                .take_while(|(at, _)| *at <= offset)
                .map(|(_, len)| len)
                .sum::<usize>()
    };
    let parsed = parse_rule_list(
        &mut input,
        cleaned.as_str(),
        None,
        &mut rules,
        &mut at_rules,
        &mut next_order,
        0,
    )
    .map_err(|e| match e {
        ParseError::At { offset, error } => ParseError::At {
            offset: in_source(offset),
            error,
        },
        e => e,
    });
    parsed?;
    for rule in &mut at_rules {
        rule.at = in_source(rule.at);
    }
    Ok(Stylesheet { rules, at_rules })
}

/// Byte offset of `part`, a slice of `whole`, from the start of `whole`.
fn offset_in(whole: &str, part: &str) -> usize {
    (part.as_ptr() as usize).saturating_sub(whole.as_ptr() as usize)
}

fn parse_rule_list(
    input: &mut &str,
    base: &str,
    media: Option<&MediaQuery>,
    out: &mut Vec<Rule>,
    at_out: &mut Vec<AtRule>,
    next_order: &mut usize,
    depth: u32,
) -> Result<(), ParseError> {
    if depth > MAX_NEST_DEPTH {
        return Err(ParseError::Xml(format!(
            "css: @media nesting exceeded depth {MAX_NEST_DEPTH}"
        ))
        .at(offset_in(base, input)));
    }
    loop {
        *input = input.trim_start();
        if input.is_empty() {
            break;
        }
        let start = offset_in(base, input);
        if let Some(rest) = input.strip_prefix("@media") {
            let mut after = rest.trim_start();
            // Find the `{` that opens the @media body.
            let brace = after
                .find('{')
                .ok_or_else(|| ParseError::Xml("css: @media missing '{'".into()).at(start))?;
            let prelude = after[..brace].trim();
            after = &after[brace + 1..];
            let mq = parse_media_query(prelude).map_err(|e| ParseError::Xml(e).at(start))?;
            // Slice the brace-balanced body.
            let close = find_matching_brace(after)
                .ok_or_else(|| ParseError::Xml("css: @media missing '}'".into()).at(start))?;
            let body = &after[..close];
            *input = &after[close + 1..];
            let mut body_str = body;
            parse_rule_list(
                &mut body_str,
                base,
                Some(&mq),
                out,
                at_out,
                next_order,
                depth + 1,
            )?;
            continue;
        }
        if let Some(rest) = input.strip_prefix("@starting-style") {
            // The rules inside are an element's starting style: the values
            // it transitions from as it enters the tree. They carry a marker
            // in their media query that the ordinary cascade never matches.
            let after = rest.trim_start();
            let after = after.strip_prefix('{').ok_or_else(|| {
                ParseError::Xml("css: @starting-style missing '{'".into()).at(start)
            })?;
            let close = find_matching_brace(after).ok_or_else(|| {
                ParseError::Xml("css: @starting-style missing '}'".into()).at(start)
            })?;
            let mut body = &after[..close];
            *input = &after[close + 1..];
            let mut mq = media.cloned().unwrap_or(MediaQuery {
                features: Vec::new(),
            });
            mq.features.push(MediaFeature::StartingStyle);
            parse_rule_list(
                &mut body,
                base,
                Some(&mq),
                out,
                at_out,
                next_order,
                depth + 1,
            )?;
            continue;
        }
        if input.starts_with('@') {
            if let Some(mut at_rule) = take_at_rule(input).map_err(|e| e.at(start))? {
                at_rule.media = media.cloned();
                at_rule.at += start;
                at_out.push(at_rule);
            }
            continue;
        }
        let rule = parse_rule(input, base, media, *next_order).map_err(|e| e.at(start))?;
        *next_order += 1;
        out.push(rule);
    }
    Ok(())
}

/// Consume one at-rule the cascade does not implement (`@keyframes`,
/// `@font-face`, `@supports`, ...).
///
/// A name in [`CARRIED_AT_RULES`] comes back as an [`AtRule`] holding its
/// prelude and its brace-balanced body verbatim, for a consumer that does
/// implement it - today the web emitter, which writes the block back out,
/// and copies the files a `@font-face` names into the site beside it.
/// Anything else is dropped with a warning: a block at-rule loses its whole
/// body, a statement at-rule ends at its `;`. Either way the stylesheet
/// keeps parsing, because one unsupported rule must not take down the rest
/// of it.
fn take_at_rule(input: &mut &str) -> Result<Option<AtRule>, ParseError> {
    let name = input[1..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    let brace = input.find('{');
    let semi = input.find(';');
    let mut carried = None;
    match (brace, semi) {
        (Some(b), s) if s.is_none_or(|s| b < s) => {
            let prelude = input[1 + name.len()..b].trim().to_string();
            let after = &input[b + 1..];
            let close = find_matching_brace(after)
                .ok_or_else(|| ParseError::Xml(format!("css: @{name} missing '}}'")))?;
            if CARRIED_AT_RULES.contains(&name.as_str()) {
                carried = Some(AtRule {
                    name: name.clone(),
                    prelude,
                    body: after[..close].to_string(),
                    media: None,
                    at: b + 1,
                });
            }
            *input = &after[close + 1..];
        }
        (_, Some(s)) => *input = &input[s + 1..],
        // No terminator left in the file: the at-rule runs to the end.
        _ => *input = "",
    }
    if carried.is_none() {
        tracing::warn!(
            target: "lumenc::css",
            "@{name} is not supported - block skipped"
        );
    }
    Ok(carried)
}

fn find_matching_brace(s: &str) -> Option<usize> {
    // Returns the byte index of the `}` that closes an already-opened
    // `{`. Tracks nested braces, brackets, parens, and string literals.
    let bytes = s.as_bytes();
    let mut depth: i32 = 1;
    let mut i = 0usize;
    let mut in_string: Option<u8> = None;
    while i < bytes.len() {
        let c = bytes[i];
        match in_string {
            Some(q) => {
                if c == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if c == q {
                    in_string = None;
                }
            }
            None => match c {
                b'"' | b'\'' => in_string = Some(c),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    None
}

fn parse_rule(
    input: &mut &str,
    base: &str,
    media: Option<&MediaQuery>,
    source_order: usize,
) -> Result<Rule, ParseError> {
    let brace = input
        .find('{')
        .ok_or_else(|| ParseError::Xml("css: rule missing '{'".into()))?;
    let selector_src = input[..brace].trim();
    let selectors = parse_selector_list(selector_src).map_err(ParseError::Xml)?;
    let after = &input[brace + 1..];
    let close = find_matching_brace(after)
        .ok_or_else(|| ParseError::Xml("css: rule missing '}'".into()))?;
    let body = &after[..close];
    *input = &after[close + 1..];

    let mut declarations = Vec::new();
    for chunk in split_top_level_semicolons(body) {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            continue;
        }
        let colon = chunk.find(':').ok_or_else(|| {
            ParseError::Xml(format!("css: declaration without ':' in '{chunk}'"))
                .at(offset_in(base, chunk))
        })?;
        let name = chunk[..colon].trim().to_string();
        let mut value = chunk[colon + 1..].trim().to_string();
        let important = if let Some(stripped) = strip_trailing_important(&value) {
            value = stripped;
            true
        } else {
            false
        };
        declarations.push(Declaration {
            name,
            value,
            important,
        });
    }
    let shim = legacy_shim_from_selectors(&selectors);
    Ok(Rule {
        selectors,
        declarations,
        // Parser is origin-agnostic: every parsed rule defaults to the
        // author origin. The runtime re-tags the built-in skin sheet as
        // `Origin::UserAgent` before the combined cascade pass.
        origin: Origin::default(),
        source_order,
        media: media.cloned(),
        selector: shim,
    })
}

/// One entry of an inline declaration list, as [`parse_declaration_list`]
/// reads it.
#[cfg(feature = "runtime-parse")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InlineDeclaration {
    /// `property: value`, the property lowercased (a custom property's
    /// name kept as written), both trimmed and the
    /// value without its `!important`.
    Pair(String, String),
    /// A non-empty entry with no `:` in it, as written.
    Malformed(String),
}

/// Read a `style` attribute's value: declarations separated by `;`, as in a
/// rule body, with comments allowed. A `;` inside quotes or brackets does
/// not end a declaration. An entry with no `:` is handed back as
/// [`InlineDeclaration::Malformed`] for the caller to report; a browser
/// drops it and keeps the rest, and so does Lumen.
#[cfg(feature = "runtime-parse")]
pub(crate) fn parse_declaration_list(src: &str) -> Vec<InlineDeclaration> {
    let (body, _) = strip_comments(src);
    let mut out = Vec::new();
    for chunk in split_top_level_semicolons(&body) {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            continue;
        }
        let Some(colon) = chunk.find(':') else {
            out.push(InlineDeclaration::Malformed(chunk.to_string()));
            continue;
        };
        // Property names are ASCII case-insensitive; a custom property's
        // is not.
        let name = chunk[..colon].trim();
        let name = if name.starts_with("--") {
            name.to_string()
        } else {
            name.to_ascii_lowercase()
        };
        let value = chunk[colon + 1..].trim();
        let value = strip_trailing_important(value).unwrap_or_else(|| value.to_string());
        if name.is_empty() {
            out.push(InlineDeclaration::Malformed(chunk.to_string()));
            continue;
        }
        out.push(InlineDeclaration::Pair(name, value));
    }
    out
}

fn strip_trailing_important(value: &str) -> Option<String> {
    // Match `!<ws>important` at the tail, case-insensitive on the keyword.
    let trimmed = value.trim_end();
    let bang = trimmed.rfind('!')?;
    let tail = trimmed[bang + 1..].trim();
    if tail.eq_ignore_ascii_case("important") {
        Some(trimmed[..bang].trim_end().to_string())
    } else {
        None
    }
}

/// `src` without its `/* ... */` comments, and where each one was taken
/// out: `(offset in the result, bytes removed)`, ascending.
fn strip_comments(src: &str) -> (String, Vec<(usize, usize)>) {
    let mut out = String::with_capacity(src.len());
    let mut removed = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let from = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            // Step past the closing `*/`. The legacy `min`-clamped
            // expression is replaced with a saturating bump.
            i = (i + 2).min(bytes.len());
            removed.push((out.len(), i - from));
            continue;
        }
        // `i` sits on a UTF-8 char boundary here (comment markers `/`, `*`
        // are ASCII and can never appear as a continuation byte), so copy
        // the whole scalar. The old `bytes[i] as char` Latin-1 cast shredded
        // every multibyte code point (e.g. `content: "caf\u{e9}"`).
        let ch = src[i..]
            .chars()
            .next()
            .expect("i is at a UTF-8 char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, removed)
}

fn split_top_level_semicolons(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth: i32 = 0;
    let mut in_string: Option<u8> = None;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        match in_string {
            Some(q) => {
                // Forward-skip escapes (matches `find_matching_brace`): the
                // backward `bytes[i-1] != '\\'` test mis-handled an escaped
                // backslash (`"\\"`), treating the closing quote as escaped.
                if c == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if c == q {
                    in_string = None;
                }
            }
            None => match c {
                b'"' | b'\'' => in_string = Some(c),
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b';' if depth == 0 => {
                    out.push(&s[start..i]);
                    start = i + 1;
                }
                _ => {}
            },
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

// ---------------------------------------------------------------------------
// Media-query parser
// ---------------------------------------------------------------------------

fn parse_media_query(src: &str) -> Result<MediaQuery, String> {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return Ok(MediaQuery { features: vec![] });
    }
    let mut features = Vec::new();
    // Split on the `and` keyword surrounded by whitespace to avoid
    // matching it inside identifiers.
    for piece in split_on_and(trimmed) {
        let p = piece.trim();
        if p.is_empty() {
            continue;
        }
        let body = p
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| format!("css: media feature must be '(...)' - got '{p}'"))?
            .trim();
        let (key, val) = match body.split_once(':') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => (body, ""),
        };
        let feat = match key {
            "prefers-color-scheme" => MediaFeature::PrefersColorScheme(match val {
                "dark" => ColorSchemePreference::Dark,
                "light" => ColorSchemePreference::Light,
                "no-preference" => ColorSchemePreference::NoPreference,
                other => {
                    return Err(format!(
                        "css: prefers-color-scheme expects dark|light|no-preference, got '{other}'"
                    ));
                }
            }),
            "prefers-reduced-motion" => MediaFeature::PrefersReducedMotion(match val {
                "reduce" => MotionPreference::Reduce,
                "no-preference" | "" => MotionPreference::NoPreference,
                other => {
                    return Err(format!(
                        "css: prefers-reduced-motion expects reduce|no-preference, got '{other}'"
                    ));
                }
            }),
            "prefers-contrast" => MediaFeature::PrefersContrast(match val {
                "more" => ContrastPreference::More,
                "less" => ContrastPreference::Less,
                "custom" => ContrastPreference::Custom,
                "no-preference" | "" => ContrastPreference::NoPreference,
                other => {
                    return Err(format!(
                        "css: prefers-contrast expects more|less|custom|no-preference, got '{other}'"
                    ));
                }
            }),
            "min-width" => MediaFeature::MinWidth(parse_px(val)?),
            "max-width" => MediaFeature::MaxWidth(parse_px(val)?),
            "width" => MediaFeature::Width(parse_px(val)?),
            other => {
                return Err(format!(
                    "css: unsupported @media feature '{other}' (supported: prefers-color-scheme, prefers-reduced-motion, prefers-contrast, min-width, max-width, width)"
                ));
            }
        };
        features.push(feat);
    }
    Ok(MediaQuery { features })
}

fn split_on_and(s: &str) -> Vec<&str> {
    // We only honour the `and` keyword at top level - `or` and the
    // newer ` , ` list form aren't parsed yet.
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut depth: i32 = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth == 0 && i + 4 < bytes.len() {
            let c_before = if i == 0 {
                b' '
            } else {
                bytes[i.saturating_sub(1)]
            };
            // "and" preceded and followed by whitespace.
            if c_before.is_ascii_whitespace()
                && bytes[i] == b'a'
                && bytes[i + 1] == b'n'
                && bytes[i + 2] == b'd'
                && bytes[i + 3].is_ascii_whitespace()
            {
                out.push(&s[start..i]);
                start = i + 3;
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

fn parse_px(v: &str) -> Result<f32, String> {
    let s = v.trim().strip_suffix("px").unwrap_or(v.trim());
    s.trim()
        .parse::<f32>()
        .map_err(|e| format!("css: bad pixel value '{v}': {e}"))
}

// ---------------------------------------------------------------------------
// Back-compat shim
// ---------------------------------------------------------------------------

/// Build the back-compat [`LegacySelectorShim`] for a rule's selector list.
///
/// Surfaces the SUBJECT compound (rightmost) of the first selector - the
/// entity the rule targets - which the class-invalidation set + legacy
/// `extract_root_vars` callers read via `rule.selector.{tag,classes}`.
/// (Formerly `LegacySelectorShim::from_selectors`; moved here as a free fn
/// because the shim type now lives in `lumen-ir`.)
fn legacy_shim_from_selectors(sels: &[SelectorBuf]) -> LegacySelectorShim {
    let subject = sels.first().and_then(|s| s.chain.last()).map(|(_, c)| c);
    match subject {
        Some(c) => LegacySelectorShim {
            tag: c.tag.clone(),
            classes: c.classes.clone(),
        },
        None => LegacySelectorShim::default(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod cascade_tests {
    use super::*;
    use crate::parse_html;

    fn tile_with_class(cls: &str) -> LayoutIR {
        parse_html(&format!(r#"<root><tile class="{cls}" /></root>"#)).expect("html")
    }

    fn solid(bg: &crate::layout_ir::BgSpec) -> crate::layout_ir::Rgba {
        match bg {
            crate::layout_ir::BgSpec::Solid(c) => *c,
            _ => panic!("expected solid"),
        }
    }

    #[test]
    fn last_wins_for_repeated_property() {
        let mut ir = tile_with_class("t");
        let css = parse_css(".t { bg: #ff0000; } .t { bg: #00ff00; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(c.g > 0.99 && c.r < 0.01, "second .t rule wins");
    }

    #[test]
    fn higher_specificity_wins() {
        let mut ir = tile_with_class("btn primary");
        let css = parse_css(".btn { bg: #444444; } .btn.primary { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(c.r > 0.99, ".btn.primary (b=2) beats .btn (b=1)");
    }

    #[test]
    fn lower_specificity_loses_even_when_later() {
        let mut ir = tile_with_class("btn primary");
        let css = parse_css(".btn.primary { bg: #ff0000; } .btn { bg: #00ff00; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(
            c.r > 0.99,
            ".btn.primary (b=2) beats .btn (b=1) regardless of order"
        );
    }

    #[test]
    fn important_beats_normal_at_higher_specificity() {
        let mut ir = tile_with_class("t high");
        let css =
            parse_css(".t.high { bg: #ff0000; } .t { bg: #00ff00 !important; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(c.g > 0.99, "!important .t beats normal .t.high");
    }

    #[test]
    fn important_decl_beats_later_normal_decl() {
        // The important bg must win over a later normal bg rule.
        let mut ir = tile_with_class("a");
        let css = parse_css(".a { bg: #ff0000 !important; } .a { bg: #00ff00; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(c.r > 0.99, "!important bg beats a later normal bg");
    }

    #[test]
    fn normal_sibling_of_important_decl_does_not_beat_later_normal() {
        // `.a { bg: red !important; color: blue }` - the important `bg`
        // must not drag the normal sibling `color: blue` above a later
        // normal `color` rule. Per-declaration importance means the
        // later `.b` color wins.
        let mut ir = tile_with_class("a b");
        let css = parse_css(
            ".a { bg: #ff0000 !important; text-color: #0000ff; } \
             .b { text-color: #00ff00; }",
        )
        .expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let bg = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(bg.r > 0.99, "!important bg still wins");
        let col = ir.root.children[0].attrs.text_color.expect("text_color");
        assert!(
            col.g > 0.99 && col.b < 0.01,
            "later normal .b text-color beats the normal sibling of an important decl"
        );
    }

    #[test]
    fn text_color_inherits_two_levels() {
        let mut ir = parse_html(
            r#"<root><column class="outer"><column class="mid"><tile class="leaf" /></column></column></root>"#,
        )
        .expect("html");
        let css = parse_css(".outer { text-color: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let leaf = &ir.root.children[0].children[0].children[0];
        let c = leaf.attrs.text_color.expect("inherited text_color");
        assert!(
            c.r > 0.99 && c.g < 0.01,
            "text-color inherits down two levels to the leaf"
        );
    }

    #[test]
    fn child_rule_overrides_inherited_text_color() {
        let mut ir =
            parse_html(r#"<root><column class="outer"><tile class="leaf" /></column></root>"#)
                .expect("html");
        let css = parse_css(".outer { text-color: #ff0000; } .leaf { text-color: #00ff00; }")
            .expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let leaf = &ir.root.children[0].children[0];
        let c = leaf.attrs.text_color.expect("text_color");
        assert!(
            c.g > 0.99 && c.r < 0.01,
            "a matching child rule overrides the inherited value"
        );
    }

    #[test]
    fn inline_text_color_overrides_inherited() {
        let mut ir = parse_html(
            r##"<root><column class="outer"><tile text-color="#00ff00" /></column></root>"##,
        )
        .expect("html");
        let css = parse_css(".outer { text-color: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let leaf = &ir.root.children[0].children[0];
        let c = leaf.attrs.text_color.expect("text_color");
        assert!(
            c.g > 0.99 && c.r < 0.01,
            "inline text-color beats the inherited value"
        );
    }

    #[test]
    fn descendant_combinator_matches() {
        let mut ir =
            parse_html(r#"<root><column class="outer"><tile class="inner" /></column></root>"#)
                .expect("html");
        let css = parse_css(".outer .inner { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let inner = &ir.root.children[0].children[0];
        let c = solid(inner.attrs.bg.as_ref().expect("bg"));
        assert!(c.r > 0.99);
    }

    #[test]
    fn child_combinator_matches_direct_child_only() {
        let mut ir = parse_html(
            r#"<root><column class="o"><column><tile class="i" /></column></column></root>"#,
        )
        .expect("html");
        let css = parse_css(".o > .i { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let grandchild = &ir.root.children[0].children[0].children[0];
        assert!(
            grandchild.attrs.bg.is_none(),
            "child combinator must not cross generations"
        );
    }

    #[test]
    fn child_combinator_matches_one_level() {
        let mut ir = parse_html(r#"<root><column class="o"><tile class="i" /></column></root>"#)
            .expect("html");
        let css = parse_css(".o > .i { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let inner = &ir.root.children[0].children[0];
        let c = solid(inner.attrs.bg.as_ref().expect("bg"));
        assert!(c.r > 0.99);
    }

    #[test]
    fn nth_child_matches_odd() {
        let mut ir = parse_html(
            r#"<root>
                <tile class="x" />
                <tile class="x" />
                <tile class="x" />
            </root>"#,
        )
        .expect("html");
        let css = parse_css(".x:nth-child(odd) { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert!(ir.root.children[0].attrs.bg.is_some(), "1st matches");
        assert!(
            ir.root.children[1].attrs.bg.is_none(),
            "2nd must not match :nth-child(odd)"
        );
        assert!(ir.root.children[2].attrs.bg.is_some(), "3rd matches");
    }

    #[test]
    fn adjacent_sibling_matches_only_the_next_element() {
        let mut ir = parse_html(
            r#"<root>
                <tile class="a" />
                <tile class="b" />
                <tile class="b" />
            </root>"#,
        )
        .expect("html");
        let css = parse_css(".a + .b { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert!(
            ir.root.children[1].attrs.bg.is_some(),
            ".b right after .a matches"
        );
        assert!(
            ir.root.children[2].attrs.bg.is_none(),
            "the second .b is not adjacent to .a"
        );
    }

    #[test]
    fn general_sibling_matches_every_later_element() {
        let mut ir = parse_html(
            r#"<root>
                <tile class="b" />
                <tile class="a" />
                <tile class="b" />
                <tile class="b" />
            </root>"#,
        )
        .expect("html");
        let css = parse_css(".a ~ .b { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert!(
            ir.root.children[0].attrs.bg.is_none(),
            "a .b before .a must not match"
        );
        assert!(ir.root.children[2].attrs.bg.is_some());
        assert!(ir.root.children[3].attrs.bg.is_some());
    }

    #[test]
    fn sibling_step_chains_with_a_child_step() {
        let mut ir = parse_html(
            r#"<root>
                <column class="wrap">
                    <tile class="a" />
                    <tile class="b" />
                </column>
                <column>
                    <tile class="a" />
                    <tile class="b" />
                </column>
            </root>"#,
        )
        .expect("html");
        let css = parse_css(".wrap > .a + .b { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert!(ir.root.children[0].children[1].attrs.bg.is_some());
        assert!(
            ir.root.children[1].children[1].attrs.bg.is_none(),
            "the second column is not .wrap"
        );
    }

    #[test]
    fn not_argument_with_a_combinator_filters() {
        // An argument carrying a combinator used to never match, which
        // inverted to `:not()` matching everything.
        let mut ir = parse_html(
            r#"<root>
                <column class="list"><tile class="row" /></column>
                <column><tile class="row" /></column>
            </root>"#,
        )
        .expect("html");
        let css = parse_css(".row:not(.list > .row) { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert!(
            ir.root.children[0].children[0].attrs.bg.is_none(),
            "a .row inside .list is excluded"
        );
        assert!(
            ir.root.children[1].children[0].attrs.bg.is_some(),
            "a .row elsewhere still matches"
        );
    }

    #[test]
    fn is_argument_with_a_combinator_matches() {
        let mut ir = parse_html(
            r#"<root>
                <column class="list"><tile class="row" /></column>
                <column><tile class="row" /></column>
            </root>"#,
        )
        .expect("html");
        let css = parse_css(":is(.list > .row) { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert!(ir.root.children[0].children[0].attrs.bg.is_some());
        assert!(ir.root.children[1].children[0].attrs.bg.is_none());
    }

    #[test]
    fn markup_attribute_beats_css_for_overflow() {
        // `overflow` was one of the properties the inline-origin restore
        // missed, so CSS silently won over the attribute.
        let mut ir =
            parse_html(r#"<root><scroll class="s" overflow="hidden" /></root>"#).expect("html");
        let css = parse_css(".s { overflow: scroll; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert_eq!(
            ir.root.children[0].attrs.overflow,
            Some(crate::layout_ir::OverflowSpec::Hidden)
        );
    }

    #[test]
    fn markup_attribute_beats_css_for_caret_width() {
        let mut ir =
            parse_html(r#"<root><input class="f" caret-width="6" /></root>"#).expect("html");
        let css = parse_css(".f { caret-width: 2; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert_eq!(ir.root.children[0].attrs.caret_width, Some(6.0));
    }

    #[test]
    fn standard_property_spellings_are_accepted() {
        let mut ir = parse_html(r#"<root><image class="x" /></root>"#).expect("html");
        let css = parse_css(
            ".x { justify-content: center; object-fit: cover; flex-shrink: 0; shrink: 0; }",
        )
        .expect("css");
        let warnings = apply_css(&mut ir, &css).expect("apply");
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        let attrs = &ir.root.children[0].attrs;
        assert_eq!(attrs.justify, Some(crate::layout_ir::FlexJustify::Center));
        assert_eq!(attrs.image_fit, Some(crate::layout_ir::ImageFitSpec::Cover));
        assert_eq!(attrs.shrink, Some(0.0));
    }

    #[test]
    fn calc_folds_after_var_substitution() {
        let mut ir = tile_with_class("card");
        let css = parse_css(
            ":root { --gap: 8px; --ui: 1.25; } \
             .card { padding: calc(var(--gap) * var(--ui)) calc(var(--gap) / 2); \
                     font-size: calc(13px * var(--ui)); \
                     gap: calc((var(--gap) + 2px) * 2); \
                     opacity: calc(1 / 4); }",
        )
        .expect("css");
        let warnings = apply_css(&mut ir, &css).expect("apply");
        assert!(warnings.is_empty(), "{warnings:?}");
        let attrs = &ir.root.children[0].attrs;
        let padding = attrs.padding.as_ref().expect("padding");
        assert_eq!((padding.top, padding.left), (10.0, 4.0));
        assert_eq!(attrs.font_size, Some(16.25));
        assert_eq!(attrs.gap, Some(20.0));
        assert_eq!(attrs.opacity, Some(0.25));
    }

    #[test]
    fn a_calc_that_does_not_fold_drops_its_declaration_with_a_warning() {
        let mut ir = tile_with_class("card");
        let css = parse_css(
            ".card { width: 40px; width: calc(100% - 8px); \
                     height: 30px; height: calc(4px * 4px); \
                     font-size: 12px; font-size: calc(12px / 0); }",
        )
        .expect("css");
        let warnings = apply_css(&mut ir, &css).expect("apply");
        let reason = |property: &str| {
            warnings
                .iter()
                .find(|w| w.property == property)
                .map(|w| w.message.clone())
                .unwrap_or_else(|| panic!("no warning for {property}: {warnings:?}"))
        };
        assert!(reason("width").contains("`%` inside calc() is not supported on the desktop yet"));
        assert!(reason("height").contains("neither a number nor a length"));
        assert!(reason("font-size").contains("division by zero"));
        // The declaration before each bad one still applies.
        let attrs = &ir.root.children[0].attrs;
        assert_eq!(attrs.width, Some(crate::layout_ir::LengthSpec::Px(40.0)));
        assert_eq!(attrs.height, Some(crate::layout_ir::LengthSpec::Px(30.0)));
        assert_eq!(attrs.font_size, Some(12.0));
    }

    #[test]
    fn calc_folds_in_a_style_attribute() {
        let mut ir = parse_html(
            r#"<root><tile style="--w: 10px; width: calc(var(--w) * 3); height: calc(2px + 3px)" /></root>"#,
        )
        .expect("html");
        let warnings = apply_css(&mut ir, &parse_css("").expect("css")).expect("apply");
        assert!(warnings.is_empty(), "{warnings:?}");
        let attrs = &ir.root.children[0].attrs;
        assert_eq!(attrs.width, Some(crate::layout_ir::LengthSpec::Px(30.0)));
        assert_eq!(attrs.height, Some(crate::layout_ir::LengthSpec::Px(5.0)));
    }

    #[test]
    fn not_pseudo_excludes() {
        let mut ir = parse_html(r#"<root><tile class="x" /><tile class="x special" /></root>"#)
            .expect("html");
        let css = parse_css(".x:not(.special) { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert!(
            ir.root.children[0].attrs.bg.is_some(),
            ".x without .special"
        );
        assert!(
            ir.root.children[1].attrs.bg.is_none(),
            ".special excluded by :not(.special)"
        );
    }

    #[test]
    fn is_pseudo_unions() {
        let mut ir =
            parse_html(r#"<root><tile class="a" /><tile class="b" /><tile class="c" /></root>"#)
                .expect("html");
        let css = parse_css(":is(.a, .b) { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert!(ir.root.children[0].attrs.bg.is_some());
        assert!(ir.root.children[1].attrs.bg.is_some());
        assert!(ir.root.children[2].attrs.bg.is_none());
    }

    #[test]
    fn reapply_detached_selects_dark_rule() {
        // The runtime theme-flip re-resolver rebuilds a `tag.class`
        // target and cascades it against the live MediaContext. Under a
        // dark context, the `@media (prefers-color-scheme: dark)` bg
        // must win over the base rule.
        let css = parse_css(
            r#"
            .card { bg: #ffffff; }
            @media (prefers-color-scheme: dark) {
                .card { bg: #000000; }
            }
        "#,
        )
        .expect("css");
        let mut el = Element {
            tag: "tile".into(),
            attrs: Box::new(Attributes {
                classes: vec!["card".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        let dark = MediaContext {
            color_scheme: Some(ColorSchemePreference::Dark),
            ..Default::default()
        };
        reapply_detached(&mut el, &css, &dark);
        let c = solid(el.attrs.bg.as_ref().expect("bg"));
        assert!(c.r < 0.01, "dark @media rule selected under dark context");

        // Same stylesheet, light context -> base rule keeps winning.
        let mut el2 = Element {
            tag: "tile".into(),
            attrs: Box::new(Attributes {
                classes: vec!["card".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        let light = MediaContext {
            color_scheme: Some(ColorSchemePreference::Light),
            ..Default::default()
        };
        reapply_detached(&mut el2, &css, &light);
        let c2 = solid(el2.attrs.bg.as_ref().expect("bg"));
        assert!(c2.r > 0.99, "base rule kept under light context");
    }

    #[test]
    fn reapply_detached_copies_back_paint_and_box_props() {
        // Regression: pre-W4.7 the single-element re-apply only restored a text/box
        // subset, so a theme flip couldn't restyle bg / radius / width /
        // margin / opacity / shadow / hover-bg / press-bg. All must now
        // round-trip through the cascade.
        let css = parse_css(
            r#"
            .themed {
                bg: #112233;
                radius: 9px;
                width: 120px;
                margin: 7px;
                opacity: 0.4;
                shadow: 1px 2px 3px #000000;
                hover-bg: #445566;
                press-bg: #778899;
            }
        "#,
        )
        .expect("css");
        let mut el = Element {
            tag: "tile".into(),
            attrs: Box::new(Attributes {
                classes: vec!["themed".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        reapply_detached(&mut el, &css, &MediaContext::default());
        let a = &el.attrs;
        assert!(a.bg.is_some(), "bg copied back");
        assert_eq!(a.radius, Some(9.0), "radius copied back");
        assert_eq!(
            a.width,
            Some(crate::layout_ir::LengthSpec::Px(120.0)),
            "width copied back"
        );
        assert!(a.margin.is_some(), "margin copied back");
        assert_eq!(a.opacity, Some(0.4), "opacity copied back");
        assert_eq!(a.shadows.len(), 1, "shadow copied back");
        assert!(a.hover_bg.is_some(), "hover-bg copied back");
        assert!(a.press_bg.is_some(), "press-bg copied back");
    }

    /// Re-running the cascade for one element (a `<for>` row whose class
    /// is interpolated, a class added from a script, a `@media` flip)
    /// brings back every property the first resolution of the same rule
    /// gives. Alignment, positioning, overflow and the grid properties
    /// were once dropped on this path.
    #[test]
    fn reapply_detached_matches_the_first_resolution() {
        let css = parse_css(
            r#"
            .every {
                display: grid; width: 120; height: 40; flex-direction: column;
                padding: 3; margin: 4; gap: 5; row-gap: 6; grow: 1; flex-shrink: 0;
                flex-basis: 10; flex-wrap: wrap; align-content: center;
                align: center; justify: end; align-self: end; justify-items: center;
                justify-self: start; grid-template-columns: 100px 100px 100px;
                grid-template-rows: 30px; grid-row: 1 / 2; grid-column: 1 / 4;
                position: absolute; inset: 1 2 3 4; min-width: 10; min-height: 11;
                max-width: 500; max-height: 600; aspect-ratio: 2; overflow: hidden;
                overflow-y: scroll; border: 2 solid #ff0000; box-sizing: content-box;
                z-index: 3; bg: #112233; radius: 4; opacity: 0.5; text-color: #445566;
                font-size: 18; text-align: center; max-lines: 2; line-height: 20px;
                transition: opacity 100ms linear; hover-bg: #778899;
                scrollbar-width: thin; layout-boundary: true;
            }
        "#,
        )
        .expect("css");
        let mut ir = parse_html(r#"<root><tile class="every" /></root>"#).expect("html");
        let warnings = apply_css(&mut ir, &css).expect("apply");
        assert!(
            warnings.is_empty(),
            "every declaration parses: {warnings:?}"
        );
        let first = &ir.root.children[0].attrs;

        let mut el = Element {
            tag: "tile".into(),
            attrs: Box::new(Attributes {
                classes: vec!["every".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        reapply_detached(&mut el, &css, &MediaContext::default());
        assert_eq!(format!("{:?}", el.attrs), format!("{first:?}"));
    }

    /// `inset` takes `auto` per side, and a longhand leaves the sides it
    /// does not name `auto` rather than `0`.
    #[test]
    fn inset_accepts_auto_and_longhands_leave_other_sides_auto() {
        let css =
            parse_css(".a { inset: 4 8 auto auto; } .b { inset-block-start: 4; }").expect("css");
        let mut ir =
            parse_html(r#"<root><tile class="a" /><tile class="b" /></root>"#).expect("html");
        let warnings = apply_css(&mut ir, &css).expect("apply");
        assert!(warnings.is_empty(), "{warnings:?}");
        let a = ir.root.children[0].attrs.inset.expect("inset");
        assert_eq!((a.top, a.right), (4.0, 8.0));
        assert!(a.bottom.is_nan() && a.left.is_nan(), "auto sides: {a:?}");
        let b = ir.root.children[1].attrs.inset.expect("inset");
        assert_eq!(b.block_start, Some(4.0));
        assert!(
            b.top.is_nan() && b.right.is_nan() && b.bottom.is_nan() && b.left.is_nan(),
            "unnamed sides stay auto: {b:?}"
        );
    }

    /// Resolve `el` from scratch under `ancestors`, the way a restyle does.
    fn resolve(
        el: &Element,
        css: &Stylesheet,
        media: &MediaContext,
        ancestors: &[AncestorInfo],
        position: SiblingPosition,
    ) -> Attributes {
        let node = AncestorInfo::new(
            el.tag.clone(),
            el.attrs.classes.clone(),
            el.attrs.id.clone(),
        )
        .with_position(position)
        .with_content(false, None);
        resolve_element(&node, css, media, ancestors)
    }

    fn card_el() -> Element {
        Element {
            tag: "tile".into(),
            attrs: Box::new(Attributes {
                classes: vec!["card".into()],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn reapply_ancestors_resolves_descendant_theme_rule() {
        // `.theme-dark .card { bg }` must re-resolve on a nested card only
        // when a `.theme-dark` ancestor is actually present in the chain.
        let css = parse_css(
            r#"
            .card { bg: #ffffff; }
            .theme-dark .card { bg: #000000; }
        "#,
        )
        .expect("css");
        let media = MediaContext::default();

        // Root flipped to theme-dark -> descendant rule wins.
        let root = AncestorInfo::new("root", vec!["theme-dark".into()], None);
        let mut el = card_el();
        *el.attrs = resolve(&el, &css, &media, &[root], SiblingPosition::default());
        let c = solid(el.attrs.bg.as_ref().expect("bg"));
        assert!(c.r < 0.01, "descendant .theme-dark .card selected");

        // Root not theme-dark -> base rule keeps winning.
        let root_light = AncestorInfo::new("root", vec!["theme-light".into()], None);
        let mut el2 = card_el();
        *el2.attrs = resolve(
            &el2,
            &css,
            &media,
            &[root_light],
            SiblingPosition::default(),
        );
        let c2 = solid(el2.attrs.bg.as_ref().expect("bg"));
        assert!(c2.r > 0.99, "base .card kept without .theme-dark ancestor");
    }

    #[test]
    fn reapply_ancestors_resolves_per_theme_var_scope() {
        // `:root.theme-dark { --bg }` is a var scope gated on a root
        // class; `.card { bg: var(--bg) }` on a descendant must pick up
        // the dark value after the flip.
        let css = parse_css(
            r#"
            :root { --bg: #ffffff; }
            :root.theme-dark { --bg: #000000; }
            .card { bg: var(--bg); }
        "#,
        )
        .expect("css");
        let media = MediaContext::default();

        let dark_root = AncestorInfo::new("root", vec!["theme-dark".into()], None);
        let mut el = card_el();
        *el.attrs = resolve(&el, &css, &media, &[dark_root], SiblingPosition::default());
        let c = solid(el.attrs.bg.as_ref().expect("bg"));
        assert!(c.r < 0.01, "descendant var(--bg) resolved to dark scope");

        let plain_root = AncestorInfo::new("root", vec![], None);
        let mut el2 = card_el();
        *el2.attrs = resolve(
            &el2,
            &css,
            &media,
            &[plain_root],
            SiblingPosition::default(),
        );
        let c2 = solid(el2.attrs.bg.as_ref().expect("bg"));
        assert!(c2.r > 0.99, "var(--bg) resolved to :root default");
    }

    #[test]
    fn reapply_ancestors_respects_child_combinator() {
        // `parent > child` must bind to the IMMEDIATE parent only. With a
        // `parent` immediate ancestor it matches; when `parent` is a
        // grandparent (an intervening ancestor sits between), it must not.
        let css = parse_css(r#"tile.parent > tile.card { bg: #000000; }"#).expect("css");
        let media = MediaContext::default();

        // Immediate parent is `.parent` -> matches.
        let parent = AncestorInfo::new("tile", vec!["parent".into()], None);
        let mut el = card_el();
        *el.attrs = resolve(&el, &css, &media, &[parent], SiblingPosition::default());
        assert!(
            el.attrs.bg.is_some(),
            "direct child of .parent matches parent > child"
        );

        // `.parent` is a grandparent, an anonymous container in between ->
        // child combinator must fail.
        let grandparent = AncestorInfo::new("tile", vec!["parent".into()], None);
        let middle = AncestorInfo::new("tile", vec!["mid".into()], None);
        let mut el2 = card_el();
        *el2.attrs = resolve(
            &el2,
            &css,
            &media,
            &[grandparent, middle],
            SiblingPosition::default(),
        );
        assert!(
            el2.attrs.bg.is_none(),
            "grandchild of .parent does not match parent > child"
        );
    }

    #[test]
    fn reapply_ancestors_honours_the_sibling_position() {
        // A single-element re-apply decides `:first-child` / `:last-child`
        // / `:nth-child()` from the position it is handed. Passing the
        // real position is what stops one rule painting every sibling.
        let css = parse_css(
            r#"
            .card { bg: #ffffff; }
            .card:last-child { bg: #ff0000; }
        "#,
        )
        .expect("css");
        let media = MediaContext::default();
        let row = AncestorInfo::new("row", vec![], None);

        let mut middle = card_el();
        *middle.attrs = resolve(
            &middle,
            &css,
            &media,
            std::slice::from_ref(&row),
            SiblingPosition::new(2, 3),
        );
        assert!(
            solid(middle.attrs.bg.as_ref().expect("bg")).g > 0.99,
            "the second of three siblings is not the last child"
        );

        let mut last = card_el();
        *last.attrs = resolve(&last, &css, &media, &[row], SiblingPosition::new(3, 3));
        assert!(
            solid(last.attrs.bg.as_ref().expect("bg")).g < 0.01,
            "the third of three siblings is the last child"
        );
    }

    #[test]
    fn where_pseudo_has_zero_specificity() {
        let mut ir = parse_html(r#"<root><tile class="a" /></root>"#).expect("html");
        // :where(.a) -> (0,0,0); .a -> (0,1,0). .a should win even
        // though :where comes later.
        let css = parse_css(":where(.a) { bg: #ff0000; } .a { bg: #00ff00; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(c.g > 0.99, ".a beats :where(.a) by specificity");
    }

    #[test]
    fn media_prefers_color_scheme_dark() {
        let mut ir = parse_html(r#"<root><tile class="t" /></root>"#).expect("html");
        let css = parse_css(
            r#"
            .t { bg: #ffffff; }
            @media (prefers-color-scheme: dark) {
                .t { bg: #000000; }
            }
        "#,
        )
        .expect("css");
        let ctx = MediaContext {
            color_scheme: Some(ColorSchemePreference::Dark),
            ..Default::default()
        };
        apply_css_with_media(&mut ir, &css, &ctx).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(c.r < 0.01, "dark rule wins under prefers-color-scheme:dark");
    }

    #[test]
    fn media_prefers_color_scheme_dark_ignored_when_light() {
        let mut ir = parse_html(r#"<root><tile class="t" /></root>"#).expect("html");
        let css = parse_css(
            r#"
            .t { bg: #ffffff; }
            @media (prefers-color-scheme: dark) {
                .t { bg: #000000; }
            }
        "#,
        )
        .expect("css");
        let ctx = MediaContext {
            color_scheme: Some(ColorSchemePreference::Light),
            ..Default::default()
        };
        apply_css_with_media(&mut ir, &css, &ctx).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(c.r > 0.99, "light mode keeps the base .t rule");
    }

    #[test]
    fn media_max_width_matches() {
        let mut ir = parse_html(r#"<root><tile class="t" /></root>"#).expect("html");
        let css = parse_css(
            r#"
            .t { bg: #ffffff; }
            @media (max-width: 600px) {
                .t { bg: #ff0000; }
            }
        "#,
        )
        .expect("css");
        let ctx = MediaContext {
            viewport_width: Some(500.0),
            ..Default::default()
        };
        apply_css_with_media(&mut ir, &css, &ctx).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(c.r > 0.99);
    }

    #[test]
    fn inline_attr_still_beats_css() {
        // Regression for `css_does_not_override_html_inline` in
        // tests/parse.rs.
        let mut ir = parse_html(r#"<root><tile class="t" width="50px"/></root>"#).expect("html");
        let css = parse_css(".t { width: 100px; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let tile = &ir.root.children[0];
        assert_eq!(
            tile.attrs.width,
            Some(crate::layout_ir::LengthSpec::Px(50.0))
        );
    }

    #[test]
    fn cascade_lint_flags_repeated_property() {
        let css = parse_css(".a { bg: #ff0000; } .a { bg: #00ff00; }").expect("css");
        let div = cascade_lint(&css);
        assert_eq!(div.len(), 1);
        assert_eq!(div[0].property, "bg");
        assert_eq!(div[0].first_wins, "#ff0000");
        assert_eq!(div[0].last_wins, "#00ff00");
    }

    #[test]
    fn pseudo_elements_rejected() {
        let r = parse_css(".x::before { bg: #fff; }");
        assert!(r.is_err(), "::pseudo-element must be a hard parse error");
    }

    /// A `::placeholder` rule styles the hint an empty field shows and
    /// leaves the field's own text alone.
    #[test]
    fn a_placeholder_rule_styles_the_hint_not_the_field() {
        let mut ir =
            parse_html(r#"<root><input class="name" placeholder="Name" /></root>"#).expect("html");
        let css = parse_css(
            ".name { color: #ffffff; } \
             .name::placeholder { color: #808080; opacity: 0.5; font-size: 12; \
             font-weight: bold; font-family: serif; }",
        )
        .expect("css");
        let warnings = apply_css(&mut ir, &css).expect("apply");
        assert!(warnings.is_empty(), "{warnings:?}");
        let attrs = &ir.root.children[0].attrs;
        let field = attrs.text_color.expect("the field keeps its color");
        assert!(field.r > 0.99, "the field's text stays white");
        let hint = attrs
            .placeholder_style
            .as_deref()
            .expect("the hint is styled");
        let color = hint.text_color.expect("color");
        assert!((color.r - 0.5).abs() < 0.01, "{color:?}");
        assert_eq!(hint.opacity, Some(0.5));
        assert_eq!(hint.font_size, Some(12.0));
        assert_eq!(hint.font_weight, Some(700));
        assert_eq!(hint.font_family.as_deref(), Some("serif"));
    }

    /// A pseudo-element counts like a tag, so `input::placeholder` outranks
    /// `::placeholder` whatever their order.
    #[test]
    fn a_placeholder_rule_weighs_like_a_tag() {
        let mut ir = parse_html(r#"<root><input placeholder="Name" /></root>"#).expect("html");
        let css =
            parse_css("input::placeholder { color: #ff0000; } ::placeholder { color: #0000ff; }")
                .expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let hint = ir.root.children[0]
            .attrs
            .placeholder_style
            .as_deref()
            .expect("styled");
        assert!(hint.text_color.expect("color").r > 0.99);
        assert_eq!(
            selector_to_css(&css.rules[0].selectors[0]),
            "input::placeholder"
        );
    }

    /// The pseudo-element takes the text properties a browser applies to it
    /// and Lumen draws; anything else is reported and dropped.
    #[test]
    fn a_placeholder_rule_reports_a_property_it_cannot_take() {
        let mut ir = parse_html(r#"<root><input placeholder="Name" /></root>"#).expect("html");
        let css = parse_css("input::placeholder { padding: 4; color: #ff0000; }").expect("css");
        let warnings = apply_css(&mut ir, &css).expect("apply");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].property, "padding");
        assert!(ir.root.children[0].attrs.padding.is_none());
    }

    /// A state with the pseudo-element has no slot on the desktop; the
    /// stylesheet says so once and the hint keeps its resting style.
    #[test]
    fn a_state_placeholder_rule_is_reported_and_left_out() {
        let mut ir = parse_html(r#"<root><input placeholder="Name" /></root>"#).expect("html");
        let css = parse_css("input:focus::placeholder { color: #ff0000; }").expect("css");
        let warnings = apply_css(&mut ir, &css).expect("apply");
        assert!(
            warnings.iter().any(|w| w.message.contains("::placeholder")),
            "{warnings:?}"
        );
        assert!(ir.root.children[0].attrs.placeholder_style.is_none());
    }

    #[test]
    fn a_misplaced_pseudo_element_is_a_parse_error() {
        for src in [
            "input::placeholder.x { color: #fff; }",
            "input::placeholder:hover { color: #fff; }",
            "input::placeholder .x { color: #fff; }",
            ":is(input::placeholder) { color: #fff; }",
            "input::placeholder::placeholder { color: #fff; }",
        ] {
            assert!(parse_css(src).is_err(), "{src} must not parse");
        }
    }

    #[test]
    fn structural_root_matches_root_var() {
        let mut ir = parse_html(r#"<root><tile class="x" /></root>"#).expect("html");
        let css = parse_css(":root { --bg: #ff0000; } .x { bg: var(--bg); }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let c = solid(ir.root.children[0].attrs.bg.as_ref().expect("bg"));
        assert!(c.r > 0.99);
    }

    #[test]
    fn nth_child_an_plus_b_form() {
        // 3n+1 -> 1, 4, 7, ...
        let mut ir = parse_html(
            r#"<root>
                <tile class="x" /><tile class="x" /><tile class="x" />
                <tile class="x" /><tile class="x" /><tile class="x" />
                <tile class="x" />
            </root>"#,
        )
        .expect("html");
        let css = parse_css(".x:nth-child(3n+1) { bg: #ff0000; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        for (i, child) in ir.root.children.iter().enumerate() {
            let pos = i as i32 + 1;
            let want_match = pos == 1 || pos == 4 || pos == 7;
            assert_eq!(
                child.attrs.bg.is_some(),
                want_match,
                "child #{pos}: nth-child(3n+1)"
            );
        }
    }
}

#[cfg(test)]
mod grid_tests {
    use super::*;
    use crate::parse_html;

    fn tile_with_class(cls: &str) -> LayoutIR {
        parse_html(&format!(r#"<root><tile class="{cls}" /></root>"#)).expect("html")
    }

    #[test]
    fn display_grid_parses() {
        let mut ir = tile_with_class("box");
        let css = parse_css(".box { display: grid; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert_eq!(ir.root.children[0].attrs.display, Some(DisplaySpec::Grid));
    }

    #[test]
    fn display_flex_parses() {
        let mut ir = tile_with_class("box");
        let css = parse_css(".box { display: flex; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert_eq!(ir.root.children[0].attrs.display, Some(DisplaySpec::Flex));
    }

    #[test]
    fn grid_template_columns_parses_fr() {
        let mut ir = tile_with_class("g");
        let css = parse_css(".g { grid-template-columns: 1fr 2fr; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let gt = ir.root.children[0]
            .attrs
            .grid_template
            .as_ref()
            .expect("grid template");
        assert_eq!(gt.columns.len(), 2);
        assert_eq!(gt.columns[0], TrackSizeSpec::Fr(1.0));
        assert_eq!(gt.columns[1], TrackSizeSpec::Fr(2.0));
    }

    #[test]
    fn grid_template_rows_parses_mixed_tracks() {
        let mut ir = tile_with_class("g");
        let css = parse_css(".g { grid-template-rows: 100px auto min-content max-content; }")
            .expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let gt = ir.root.children[0]
            .attrs
            .grid_template
            .as_ref()
            .expect("grid template");
        assert_eq!(gt.rows.len(), 4);
        assert_eq!(gt.rows[0], TrackSizeSpec::Fixed(100.0));
        assert_eq!(gt.rows[1], TrackSizeSpec::Auto);
        assert_eq!(gt.rows[2], TrackSizeSpec::MinContent);
        assert_eq!(gt.rows[3], TrackSizeSpec::MaxContent);
    }

    #[test]
    fn grid_template_columns_parses_minmax() {
        let mut ir = tile_with_class("g");
        let css = parse_css(".g { grid-template-columns: minmax(100px, 1fr); }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let gt = ir.root.children[0]
            .attrs
            .grid_template
            .as_ref()
            .expect("grid template");
        assert_eq!(gt.columns.len(), 1);
        match &gt.columns[0] {
            TrackSizeSpec::MinMax(a, b) => {
                assert!(matches!(**a, TrackSizeSpec::Fixed(_)));
                assert!(matches!(**b, TrackSizeSpec::Fr(_)));
            }
            other => panic!("expected MinMax, got {:?}", other),
        }
    }

    #[test]
    fn gap_per_axis_splits_into_row_column() {
        let mut ir = tile_with_class("g");
        let css = parse_css(".g { gap: 8 16; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let attrs = &ir.root.children[0].attrs;
        assert_eq!(attrs.gap_row, Some(8.0));
        assert_eq!(attrs.gap_column, Some(16.0));
    }

    #[test]
    fn gap_shorthand_sets_legacy_field() {
        let mut ir = tile_with_class("g");
        let css = parse_css(".g { gap: 12; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let attrs = &ir.root.children[0].attrs;
        assert_eq!(attrs.gap, Some(12.0));
    }

    #[test]
    fn row_gap_and_column_gap_parse_independently() {
        let mut ir = tile_with_class("g");
        let css = parse_css(".g { row-gap: 8; column-gap: 16; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let attrs = &ir.root.children[0].attrs;
        assert_eq!(attrs.gap_row, Some(8.0));
        assert_eq!(attrs.gap_column, Some(16.0));
    }

    #[test]
    fn align_items_baseline_parses() {
        let mut ir = tile_with_class("g");
        let css = parse_css(".g { align-items: baseline; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        assert_eq!(ir.root.children[0].attrs.align, Some(FlexAlign::Baseline));
    }

    #[test]
    fn align_self_and_justify_items_parse() {
        let mut ir = tile_with_class("g");
        let css =
            parse_css(".g { align-self: baseline; justify-items: center; justify-self: end; }")
                .expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let attrs = &ir.root.children[0].attrs;
        assert_eq!(attrs.align_self, Some(FlexAlign::Baseline));
        assert_eq!(attrs.justify_items, Some(FlexAlign::Center));
        assert_eq!(attrs.justify_self, Some(FlexAlign::End));
    }

    #[test]
    fn grid_row_and_grid_column_parse_line_numbers() {
        let mut ir = tile_with_class("c");
        let css = parse_css(".c { grid-row: 1 / 3; grid-column: 2; }").expect("css");
        apply_css(&mut ir, &css).expect("apply");
        let attrs = &ir.root.children[0].attrs;
        assert_eq!(attrs.grid_row, Some((1, 3)));
        assert_eq!(attrs.grid_column, Some((2, 0)));
    }
}

#[cfg(test)]
mod invalidation_tests {
    use super::*;

    #[test]
    fn class_invalidation_set_collects_all_class_names() {
        let src = r#"
            .card { bg: #ffffff; }
            .btn.primary { bg: #0000ff; }
            .theme-dark .card { bg: #000011; }
            tag-only { padding: 4; }
        "#;
        let sheet = parse_css(src).expect("parse");
        let set = sheet.class_invalidation_set();
        assert!(set.contains("card"));
        assert!(set.contains("btn"));
        assert!(set.contains("primary"));
        assert!(set.contains("theme-dark"));
        assert!(!set.contains("tag-only"));
    }
}

#[cfg(test)]
mod bughunt_tests {
    use super::*;

    /// A parse error names the byte of the source it is at, counted with the
    /// comments the parser took out: a declaration with no `:` at its own
    /// start, a rule with no `}` at the rule.
    #[test]
    fn a_css_error_names_its_place_in_the_source() {
        let src = "/* a\n   comment */\n.a { gap: 1; }\n.b {\n  gap 2;\n}\n";
        let err = parse_css(src).unwrap_err();
        assert_eq!(err.offset(), Some(src.find("gap 2").unwrap()), "{err}");
        let src = ".a { gap: 1; }\n/* x */ .b { gap: 2;\n";
        let err = parse_css(src).unwrap_err();
        assert_eq!(err.offset(), Some(src.find(".b").unwrap()), "{err}");
        assert!(err.to_string().contains("missing '}'"), "{err}");
    }

    #[test]
    fn strip_comments_preserves_non_ascii() {
        // The old `bytes[i] as char` Latin-1 cast shredded every multibyte
        // scalar; walking chars keeps `caf\u{e9}` / `->` / emoji intact.
        let src = ".x { content: \"caf\u{e9} -> \u{4e16}\u{754c} \u{1f680}\"; }";
        let (out, _) = strip_comments(src);
        assert_eq!(
            out, src,
            "no comments to strip, non-ASCII must survive verbatim"
        );
    }

    #[test]
    fn strip_comments_non_ascii_around_comment() {
        let (out, _) = strip_comments("caf\u{e9}/* x */\u{4e16}\u{754c}");
        assert_eq!(out, "caf\u{e9}\u{4e16}\u{754c}");
    }

    #[test]
    fn non_ascii_css_round_trips_through_parse() {
        let sheet = parse_css(".x { content: \"caf\u{e9}\"; }").expect("parse");
        let decl = &sheet.rules[0].declarations[0];
        assert_eq!(decl.name, "content");
        assert_eq!(decl.value, "\"caf\u{e9}\"");
    }

    #[test]
    fn an_at_rule_is_carried_or_skipped_and_never_fatal() {
        let css = parse_css(
            r#"
            .a { color: #ffffff; }
            @keyframes spin {
                from { transform: rotate(0deg); }
                to { transform: rotate(360deg); }
            }
            @font-face { font-family: "X"; src: url("x.woff2"); }
            @supports (display: grid) { .c { color: #123456; } }
            @charset "utf-8";
            .b { color: #000000; }
            "#,
        )
        .expect("an at-rule the cascade does not implement must not fail the stylesheet");
        let selectors: Vec<String> = css
            .rules
            .iter()
            .map(|r| format!("{:?}", r.selectors))
            .collect();
        assert_eq!(css.rules.len(), 2, "got rules: {selectors:?}");
        // `@keyframes` and `@font-face` are carried whole; `@supports` and
        // the statement at-rule are not carried at all, and a rule written
        // inside the skipped block goes with it.
        let names: Vec<&str> = css.at_rules.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["keyframes", "font-face"]);
        let spin = &css.at_rules[0];
        assert_eq!(spin.prelude, "spin");
        assert!(spin.body.contains("rotate(360deg)"), "body: {}", spin.body);
        assert!(spin.media.is_none());
        let face = &css.at_rules[1];
        assert_eq!(face.prelude, "");
        assert!(
            face.body.contains(r#"src: url("x.woff2")"#),
            "body: {}",
            face.body
        );
    }

    #[test]
    fn a_starting_style_block_marks_its_rules_and_the_cascade_skips_them() {
        let css = parse_css(
            r#"
            .a { opacity: 1; }
            @starting-style { .a { opacity: 0; } }
            @media (max-width: 500px) { @starting-style { .a { opacity: 0.5; } } }
            "#,
        )
        .expect("parse");
        assert_eq!(css.rules.len(), 3);
        assert!(css.has_starting_style());
        assert!(
            css.rules[1]
                .media
                .as_ref()
                .is_some_and(|m| m.features == [MediaFeature::StartingStyle])
        );
        assert_eq!(
            css.rules[2].media.as_ref().map(|m| m.features.len()),
            Some(2),
            "nested in @media, it keeps the query"
        );
        let mut ir = crate::layout_ir::LayoutIR {
            root: Element {
                tag: "tile".into(),
                attrs: Box::new(Attributes {
                    classes: vec!["a".into()],
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        apply_css(&mut ir, &css).unwrap();
        assert_eq!(
            ir.root.attrs.opacity,
            Some(1.0),
            "starting rules take no part"
        );
    }

    #[test]
    fn a_carried_at_rule_records_the_media_block_it_sits_in() {
        let css = parse_css(
            r#"
            @media (prefers-reduced-motion: no-preference) {
                @keyframes pulse { 50% { opacity: 0.3; } }
                .a { color: #ffffff; }
            }
            "#,
        )
        .expect("parse");
        assert_eq!(css.rules.len(), 1);
        assert_eq!(css.at_rules.len(), 1);
        let pulse = &css.at_rules[0];
        assert_eq!(pulse.name, "keyframes");
        assert_eq!(pulse.prelude, "pulse");
        let media = pulse
            .media
            .as_ref()
            .expect("the @media wrapper is recorded");
        assert_eq!(
            media_query_to_css(media),
            "(prefers-reduced-motion: no-preference)"
        );
    }

    #[test]
    fn deeply_nested_not_returns_error_not_crash() {
        // 200 levels of `:not(...)` nesting: unbounded recursion used to
        // SIGSEGV here. It must now surface a bounded ParseError.
        let mut sel = String::from("a");
        for _ in 0..200 {
            sel = format!(":not({sel})");
        }
        let css = format!("{sel} {{ color: #fff; }}");
        let err = parse_css(&css).expect_err("must reject, not overflow the stack");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("depth"),
            "expected a depth-cap error, got: {msg}"
        );
    }

    #[test]
    fn deeply_nested_media_returns_error_not_crash() {
        let mut css = String::new();
        for _ in 0..200 {
            css.push_str("@media (min-width: 1px) {");
        }
        css.push_str(".x { color: #fff; }");
        for _ in 0..200 {
            css.push('}');
        }
        let err = parse_css(&css).expect_err("must reject, not overflow the stack");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("depth"),
            "expected a depth-cap error, got: {msg}"
        );
    }

    #[test]
    fn shallow_not_and_media_still_parse() {
        parse_css(":not(.a) { color: #fff; }").expect("single :not is fine");
        parse_css("@media (min-width: 1px) { @media (max-width: 9px) { .x { color: #fff; } } }")
            .expect("two levels of @media are fine");
    }

    #[test]
    fn anb_matches_handles_i32_min_offset() {
        // `index - i32::MIN` overflowed; widening to i64 must not panic.
        let anb = AnB { a: 2, b: i32::MIN };
        assert!(!anb.matches(1));
        assert!(!anb.matches(i32::MAX));
    }

    #[test]
    fn grid_line_out_of_i16_range_clamps() {
        // `40000 as i16` silently wrapped negative; now it clamps.
        let (s, _e) = parse_grid_line_pair(".x", "grid-row", "40000").expect("parse");
        assert_eq!(s, i16::MAX);
    }

    #[test]
    fn split_top_level_semicolons_escaped_backslash() {
        // `"\\"` ends the string; the `;` after it is top-level.
        let parts = split_top_level_semicolons(r#"content: "\\"; color: red"#);
        assert_eq!(parts.len(), 2, "escaped backslash must not swallow the ';'");
    }
}
