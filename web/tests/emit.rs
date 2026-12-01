//! Emitting a site from hand-built IR.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use lumen_html::PixelSize;
use lumen_html::contract::{
    DEFAULT_CSS_FILE, DEFAULT_MANIFEST_FILE, ForeignElement, LM_CONTRACT_VERSION, Manifest, Seed,
    SeedValue,
};
use lumen_ir::layout_ir::{
    Attributes, BindKind, BindSpec, Element, FragmentUse, IfModeSpec, InterpolationSlot, LayoutIR,
    PopoverActionSpec, PopoverModeSpec, PopoverSpec, PopoverTargetSpec, WidgetPart,
};
use lumen_web::{
    AssetRef, CheckedFile, EmitError, HostRewrite, LocaleSpec, MarkupSheet, NodeState, PageSpec,
    SignalEnv, Site, SiteSpec, WebAddon, WebSpec, emit,
};

fn element(tag: &str, attrs: Attributes, children: Vec<Element>) -> Element {
    Element {
        tag: tag.to_string(),
        attrs: Box::new(attrs),
        children,
        ..Element::default()
    }
}

fn labelled(text: &str) -> Attributes {
    Attributes {
        text: Some(text.to_string()),
        ..Attributes::default()
    }
}

fn ir(root: Element) -> LayoutIR {
    LayoutIR {
        root,
        ..LayoutIR::default()
    }
}

/// A page whose root holds a heading and a link.
fn simple_page() -> PageSpec {
    PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![
                element("label", labelled("Hello"), Vec::new()),
                element(
                    "a",
                    Attributes {
                        href: Some("settings".into()),
                        text: Some("Settings".into()),
                        ..Attributes::default()
                    },
                    Vec::new(),
                ),
            ],
        )),
    )
}

fn site(pages: Vec<PageSpec>) -> SiteSpec {
    SiteSpec {
        pages,
        web: WebSpec {
            title: "Demo".into(),
            ..WebSpec::default()
        },
        locale: LocaleSpec::new("en-US"),
        assets: Vec::new(),
        markup: MarkupSheet::default(),
    }
}

fn emitted(spec: &SiteSpec) -> Site {
    emit(spec).expect("emits")
}

fn sitemap(spec: &SiteSpec) -> String {
    emitted(spec)
        .file("sitemap.xml")
        .expect("a sitemap")
        .contents
        .clone()
}

fn page_html(spec: &SiteSpec, name: &str) -> String {
    emitted(spec)
        .file(name)
        .unwrap_or_else(|| panic!("no `{name}` in the site"))
        .contents
        .clone()
}

/// Every `data-lm` value in a document, in document order.
fn node_paths(html: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find("data-lm=\"") {
        rest = &rest[at + "data-lm=\"".len()..];
        let end = rest.find('"').expect("unterminated attribute");
        paths.push(rest[..end].to_string());
        rest = &rest[end..];
    }
    paths
}

/// Fail unless every element in the document is closed, in order.
fn assert_well_formed(html: &str) {
    let mut stack: Vec<String> = Vec::new();
    let mut i = 0;
    while let Some(at) = html[i..].find('<') {
        let start = i + at;
        if html[start..].starts_with("<!") {
            i = start + html[start..].find('>').expect("unterminated declaration") + 1;
            continue;
        }
        let end = start + html[start..].find('>').expect("unterminated tag");
        let inner = &html[start + 1..end];
        i = end + 1;
        if let Some(name) = inner.strip_prefix('/') {
            assert_eq!(
                stack.pop().as_deref(),
                Some(name.trim()),
                "`</{name}>` closes nothing"
            );
            continue;
        }
        let name = inner
            .split(|c: char| c.is_whitespace())
            .next()
            .expect("tag name")
            .to_string();
        assert!(!name.is_empty(), "empty tag name");
        if lumen_html::is_void(&name) {
            continue;
        }
        // `script` holds text, not markup: skip to its end tag.
        if name == "script" || name == "style" {
            let close = format!("</{name}>");
            i = i + html[i..].find(&close).expect("unterminated script") + close.len();
            continue;
        }
        stack.push(name);
    }
    assert!(stack.is_empty(), "unclosed elements: {stack:?}");
}

#[test]
fn a_site_is_a_document_per_page_plus_the_stylesheet_and_the_manifest() {
    let site = emitted(&site(vec![
        simple_page(),
        PageSpec::new(
            "settings",
            ir(element("root", Attributes::default(), vec![])),
        ),
    ]));
    let paths: Vec<&str> = site.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "index.html",
            "settings.html",
            "404.html",
            DEFAULT_CSS_FILE,
            DEFAULT_MANIFEST_FILE
        ]
    );

    let manifest: Manifest =
        serde_json::from_str(&site.file(DEFAULT_MANIFEST_FILE).expect("manifest").contents)
            .expect("manifest parses");
    assert_eq!(manifest.contract_version, LM_CONTRACT_VERSION);
    assert_eq!(manifest.pages.len(), 2);
    assert_eq!(manifest.entry, "index");
}

#[test]
fn every_element_carries_its_path_from_the_page_root() {
    let html = page_html(&site(vec![simple_page()]), "index.html");
    assert_eq!(node_paths(&html), vec!["0", "0.0", "0.1"]);
    assert!(html.contains(r#"<div class="lm-root" data-lm="0">"#));
    assert!(html.contains(r#"<span class="lm-label" data-lm="0.0">Hello</span>"#));
}

#[test]
fn nested_children_number_down_the_tree() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![element(
                "column",
                Attributes::default(),
                vec![
                    element("label", labelled("one"), Vec::new()),
                    element(
                        "row",
                        Attributes::default(),
                        vec![element("label", labelled("two"), Vec::new())],
                    ),
                ],
            )],
        )),
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert_eq!(
        node_paths(&html),
        vec!["0", "0.0", "0.0.0", "0.0.1", "0.0.1.0"]
    );
}

#[test]
fn no_two_nodes_of_a_page_share_a_path() {
    let mut children = Vec::new();
    for i in 0..8 {
        children.push(element(
            "column",
            Attributes::default(),
            vec![element("label", labelled(&format!("row {i}")), Vec::new())],
        ));
    }
    let page = PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), children)),
    );
    let html = page_html(&site(vec![page]), "index.html");
    let paths = node_paths(&html);
    let mut unique = paths.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        paths.len(),
        unique.len(),
        "duplicate node path in {paths:?}"
    );
}

#[test]
fn emitting_twice_gives_the_same_bytes() {
    let spec = site(vec![
        simple_page(),
        PageSpec::new("about", ir(element("root", Attributes::default(), vec![]))),
    ]);
    assert_eq!(emit(&spec).expect("emits"), emit(&spec).expect("emits"));
}

#[test]
fn text_and_attribute_values_are_escaped() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![element(
                "label",
                Attributes {
                    text: Some("2 < 3 & \"quoted\"".into()),
                    id: Some(r#"a" onload="x"#.into()),
                    ..Attributes::default()
                },
                Vec::new(),
            )],
        )),
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains("2 &lt; 3 &amp; \"quoted\""));
    assert!(html.contains(r#"id="a&quot; onload=&quot;x""#));
    assert!(!html.contains("onload=\"x\""));
    assert_well_formed(&html);
}

#[test]
fn a_text_bearing_element_holds_exactly_its_text() {
    let html = page_html(&site(vec![simple_page()]), "index.html");
    let tree = html
        .split("<body>\n")
        .nth(1)
        .expect("body")
        .split("\n<script")
        .next()
        .expect("tree");
    assert!(!tree.contains('\n'), "the tree was pretty-printed: {tree}");
    assert!(tree.contains(">Hello<"));
}

#[test]
fn documents_are_well_formed() {
    let spec = site(vec![simple_page()]);
    assert_well_formed(&page_html(&spec, "index.html"));
}

#[test]
fn a_void_element_has_no_end_tag() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![
                element(
                    "image",
                    Attributes {
                        src: Some("logo.png".into()),
                        text: Some("Lumen".into()),
                        ..Attributes::default()
                    },
                    Vec::new(),
                ),
                element("checkbox", Attributes::default(), Vec::new()),
            ],
        )),
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains(
        r#"<img class="lm-image" src="/logo.png" alt="Lumen" decoding="async" data-lm="0.0">"#
    ));
    assert!(!html.contains("</img>"));
    assert!(!html.contains("</input>"));
    assert_well_formed(&html);
}

/// An image the build copied is emitted with the size of the file it copied,
/// so the page holds its place before the bytes arrive. One the build never
/// opened has no size to state.
#[test]
fn an_image_the_build_read_reserves_its_own_box() {
    let known = element(
        "image",
        Attributes {
            src: Some("assets/logo.aa11.png".into()),
            ..Attributes::default()
        },
        Vec::new(),
    );
    let external = element(
        "image",
        Attributes {
            src: Some("https://example.com/hero.png".into()),
            ..Attributes::default()
        },
        Vec::new(),
    );
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![known, external],
        )),
    );
    let mut spec = site(vec![page]);
    spec.assets = vec![
        AssetRef::new("logo.png", "assets/logo.aa11.png").with_size(PixelSize {
            width: 64,
            height: 48,
        }),
    ];

    let html = page_html(&spec, "index.html");
    assert!(html.contains(r#"src="/assets/logo.aa11.png" width="64" height="48""#));
    let external = html
        .split("<img")
        .find(|part| part.contains("example.com"))
        .expect("the external image is in the document");
    assert!(!external.contains("width="));
    assert!(!external.contains("height="));
}

/// The browser fetches the first image on the page with the document and
/// waits for the reader to scroll near every other one.
#[test]
fn only_the_first_image_is_fetched_up_front() {
    let image = |name: &str| {
        element(
            "image",
            Attributes {
                src: Some(name.into()),
                ..Attributes::default()
            },
            Vec::new(),
        )
    };
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![image("one.png"), image("two.png"), image("three.png")],
        )),
    );

    let html = page_html(&site(vec![page]), "index.html");
    let images: Vec<&str> = html.split("<img").skip(1).collect();
    assert_eq!(images.len(), 3);
    assert!(!images[0].contains("loading="));
    assert!(images[1].contains(r#"loading="lazy""#));
    assert!(images[2].contains(r#"loading="lazy""#));
}

/// An image inside a branch the reader cannot see is not the image to fetch
/// first, so it leaves that to the one that is showing.
#[test]
fn a_hidden_image_does_not_take_the_eager_slot() {
    let image = |name: &str| {
        element(
            "image",
            Attributes {
                src: Some(name.into()),
                ..Attributes::default()
            },
            Vec::new(),
        )
    };
    let branch = element(
        "if",
        Attributes {
            if_signal: Some("ready".into()),
            if_mode: IfModeSpec::Hide,
            ..Attributes::default()
        },
        vec![image("hidden.png")],
    );
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![branch, image("shown.png")],
        )),
    );

    let html = page_html(&site(vec![page]), "index.html");
    let images: Vec<&str> = html.split("<img").skip(1).collect();
    assert!(images[0].contains("hidden.png"));
    assert!(images[0].contains(r#"loading="lazy""#));
    assert!(images[1].contains("shown.png"));
    assert!(!images[1].contains("loading="));
}

/// The tree the parser's `<checkbox>` / `<radio>` desugar produces: the tag
/// keeps the widget's own attributes and gains an indicator child and a
/// caption child.
fn widget_with_caption(tag: &str, part: WidgetPart, attrs: Attributes, caption: &str) -> Element {
    let indicator = Element {
        tag: "tile".to_string(),
        attrs: Box::new(Attributes {
            part: Some(part),
            classes: vec![part.class().to_string()],
            ..Attributes::default()
        }),
        ..Element::default()
    };
    let label = Element {
        tag: "label".to_string(),
        attrs: Box::new(Attributes {
            text: Some(caption.to_string()),
            classes: vec![format!("{tag}-label")],
            ..Attributes::default()
        }),
        ..Element::default()
    };
    element(tag, attrs, vec![indicator, label])
}

#[test]
fn a_checkbox_is_a_row_around_the_browsers_control() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![widget_with_caption(
                "checkbox",
                WidgetPart::CheckboxBox,
                Attributes {
                    checked: Some(true),
                    ..Attributes::default()
                },
                "Enable telemetry",
            )],
        )),
    );
    let html = page_html(&site(vec![page]), "index.html");
    // The row carries the path and the class; the control carries the part
    // and the state, and comes before the caption.
    assert!(html.contains(concat!(
        r#"<label class="lm-checkbox" data-lm="0.0">"#,
        r#"<input type="checkbox" class="checkbox-box" data-lm-part="" checked="" "#,
        r#"data-lm-checked="">"#,
    )));
    // The caption is an element of its own, at the index the indicator did
    // not take.
    assert!(html.contains(
        r#"<span class="lm-label checkbox-label" data-lm="0.0.1">Enable telemetry</span>"#
    ));
    // The indicator is the control and nothing else.
    assert!(!html.contains("lm-tile checkbox-box"));
    assert_eq!(html.matches(r#"class="checkbox-box""#).count(), 1);
    assert_well_formed(&html);
}

#[test]
fn a_radio_puts_its_group_and_value_on_the_control() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![widget_with_caption(
                "radio",
                WidgetPart::RadioDot,
                Attributes {
                    radio_group: Some("ship".into()),
                    radio_value: Some("falcon".into()),
                    tab_index: Some(-1),
                    disabled: true,
                    ..Attributes::default()
                },
                "Falcon",
            )],
        )),
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains(concat!(
        r#"<input type="radio" class="radio-dot" data-lm-part="" disabled="" "#,
        r#"name="ship" value="falcon">"#,
    )));
    // A disabled widget dims the whole row, which is what the mark on the
    // element is for; the control is what the browser disables.
    assert!(html.contains(r#"<label class="lm-radio" data-lm-disabled="" data-lm="0.0">"#));
    assert!(html.contains(r#"data-lm="0.0.1">Falcon</span>"#));
    assert_well_formed(&html);
}

#[test]
fn a_style_written_in_markup_outranks_the_stylesheet() {
    let mut tree = element(
        "root",
        Attributes::default(),
        vec![element(
            "tile",
            Attributes {
                markup_styles: vec![("bg".into(), "#101014".into()), ("gap".into(), "8".into())],
                ..Attributes::default()
            },
            Vec::new(),
        )],
    );
    let markup = lumen_web::lift_markup_styles(&mut tree);
    let class = tree.children[0].attrs.classes[0].clone();

    let mut spec = site(vec![PageSpec::new("index", ir(tree))]);
    spec.markup = markup;
    let emitted = emitted(&spec);

    let html = emitted
        .file("index.html")
        .expect("the page is emitted")
        .contents
        .clone();
    assert!(
        html.contains(&format!(r#"class="lm-tile {class}""#)),
        "{html}"
    );
    assert!(
        !html.contains("!important"),
        "an important declaration cannot be animated or overridden by a state:\n{html}"
    );
    assert_well_formed(&html);

    let css = emitted
        .file(&spec.web.css)
        .expect("styles.css is emitted")
        .contents
        .clone();
    let rule = css.find(&format!(".{class} {{")).expect("the lifted rule");
    let sheet = css.find("@layer lumen.sheet").unwrap_or(0);
    assert!(
        rule > sheet,
        "the rule is written after the layers, so it sits in none of them:\n{css}"
    );
    assert!(css[rule..].contains("background: #101014;"), "{css}");
    assert!(css[rule..].contains("gap: 8px;"), "{css}");
}

#[test]
fn a_state_written_in_markup_reaches_the_stylesheet() {
    let mut tree = element(
        "root",
        Attributes {
            markup_styles: vec![("hover-bg".into(), "#222".into())],
            ..Attributes::default()
        },
        Vec::new(),
    );
    let markup = lumen_web::lift_markup_styles(&mut tree);
    let class = tree.attrs.classes[0].clone();

    let mut spec = site(vec![PageSpec::new("index", ir(tree))]);
    spec.markup = markup;
    let css = emitted(&spec)
        .file(&spec.web.css)
        .expect("styles.css is emitted")
        .contents
        .clone();
    assert!(css.contains(&format!(".{class}:hover {{")), "{css}");
}

#[test]
fn an_image_carries_the_alt_its_author_wrote() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![element(
                "image",
                Attributes {
                    src: Some("logo.png".into()),
                    alt: Some("The Lumen logo".into()),
                    ..Attributes::default()
                },
                Vec::new(),
            )],
        )),
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains(r#"alt="The Lumen logo""#), "{html}");
    assert_well_formed(&html);
}

#[test]
fn a_hidden_branch_stays_in_the_document() {
    let branch = element(
        "if",
        Attributes {
            if_signal: Some("ready".into()),
            if_mode: IfModeSpec::Hide,
            ..Attributes::default()
        },
        vec![element("label", labelled("done"), Vec::new())],
    );
    let page = PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![branch])),
    );
    let mut spec = site(vec![page]);

    let html = page_html(&spec, "index.html");
    assert!(html.contains(r#"class="lm-if" data-lm="0.0" data-lm-hidden="""#));
    assert!(html.contains(">done<"));

    spec.pages[0].signals = SignalEnv::new().with_global("ready", "true");
    let shown = page_html(&spec, "index.html");
    assert!(!shown.contains("data-lm-hidden"));
    assert!(shown.contains(">done<"));
}

#[test]
fn a_popover_is_the_browsers_own_and_names_what_it_is_placed_against() {
    let popover = |id: &str, anchor: Option<&str>, mode| {
        element(
            "column",
            Attributes {
                id: Some(id.into()),
                if_signal: Some(format!("__popover_open:{id}")),
                if_mode: IfModeSpec::Mounted,
                popover: Some(PopoverSpec {
                    open_signal: format!("__popover_open:{id}"),
                    mode,
                    anchor: anchor.map(Into::into),
                    match_anchor_width: false,
                }),
                ..Attributes::default()
            },
            Vec::new(),
        )
    };
    let opener = element(
        "button",
        Attributes {
            popover_target: Some(PopoverTargetSpec {
                target: "picker".into(),
                action: PopoverActionSpec::Toggle,
            }),
            ..labelled("Add")
        },
        Vec::new(),
    );
    let closer = element(
        "button",
        Attributes {
            popover_target: Some(PopoverTargetSpec {
                target: "picker".into(),
                action: PopoverActionSpec::Hide,
            }),
            ..labelled("Done")
        },
        Vec::new(),
    );
    let target = element(
        "label",
        Attributes {
            id: Some("here".into()),
            ..labelled("Here")
        },
        Vec::new(),
    );
    let spec = site(vec![PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![
                opener,
                closer,
                target,
                popover("picker", None, PopoverModeSpec::Auto),
                popover("tip", Some("here"), PopoverModeSpec::Manual),
            ],
        )),
    )]);
    let html = page_html(&spec, "index.html");
    assert!(
        html.contains(r#"popovertarget="picker""#)
            && html.contains(r#"popovertargetaction="hide""#),
        "{html}"
    );
    assert!(html.contains(r#"popover="auto""#), "{html}");
    assert!(html.contains(r#"popover="manual""#), "{html}");
    // The button that opens the picker is its anchor; the label `here` is
    // the tip's.
    assert!(html.contains("anchor-name:--lm-popover-picker"), "{html}");
    assert!(
        html.contains("position-anchor:--lm-popover-picker"),
        "{html}"
    );
    assert!(html.contains("anchor-name:--lm-popover-tip"), "{html}");
    assert!(html.contains("position-anchor:--lm-popover-tip"), "{html}");
}

#[test]
fn a_dialog_is_open_when_the_signal_it_names_is_true() {
    let dialog = element(
        "dialog",
        Attributes {
            if_signal: Some("dialog_open".into()),
            if_mode: IfModeSpec::Hide,
            ..Attributes::default()
        },
        vec![element("label", labelled("Confirm?"), Vec::new())],
    );
    let page = PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![dialog])),
    );
    let mut spec = site(vec![page]);

    let closed = page_html(&spec, "index.html");
    assert!(
        closed.contains(r#"<dialog class="lm-dialog" data-lm="0.0">"#),
        "a dialog whose signal is false is not open: {closed}"
    );
    assert!(
        !closed.contains("data-lm-hidden"),
        "a closed dialog is hidden by the absence of `open`, not by a second \
         attribute saying the same thing: {closed}"
    );
    assert!(closed.contains(">Confirm?<"), "its body stays mounted");

    spec.pages[0].signals = SignalEnv::new().with_global("dialog_open", "true");
    let shown = page_html(&spec, "index.html");
    assert!(
        shown.contains(r#"<dialog class="lm-dialog" data-lm="0.0" open="">"#),
        "{shown}"
    );
    assert!(!shown.contains("data-lm-hidden"));
}

/// A `<tabs>` bound to `active`, with tabs `one` and `two`.
fn tab_set(bind: Option<&str>) -> Element {
    use lumen_ir::layout_ir::{TabSpec, tab_button, tab_strip};
    let specs = [TabSpec::new("one", None), TabSpec::new("two", None)];
    let mut strip = tab_strip();
    strip.children = specs.iter().map(|t| tab_button(t, false)).collect();
    let mut children = vec![strip];
    for spec in &specs {
        children.push(element(
            "tab",
            Attributes {
                tab: Some(spec.clone()),
                ..Attributes::default()
            },
            vec![element("label", labelled(&spec.name), Vec::new())],
        ));
    }
    element(
        "tabs",
        Attributes {
            active_signal: bind.map(str::to_string),
            ..Attributes::default()
        },
        children,
    )
}

#[test]
fn the_current_tab_is_marked_in_the_page() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![tab_set(Some("active"))],
        )),
    );
    let mut spec = site(vec![page]);
    spec.pages[0].signals = SignalEnv::new().with_global("active", "two");

    let html = page_html(&spec, "index.html");
    assert!(
        html.contains(r#"data-lm="0.0.0.1" data-lm-selected="""#),
        "the strip button the signal names carries the mark: {html}"
    );
    assert_eq!(
        html.matches("data-lm-selected").count(),
        1,
        "and no other button does: {html}"
    );
    assert!(
        html.contains(r#"role="tabpanel" data-lm="0.0.1" data-lm-hidden="""#),
        "the tab the signal does not name is in the page, hidden: {html}"
    );
    assert!(
        html.contains(r#"role="tabpanel" data-lm="0.0.2">"#),
        "the one it names shows: {html}"
    );
    assert!(html.contains(r#"role="tablist""#), "{html}");
}

/// A `<tabs>` with no signal, or one the state holds nothing for, opens on
/// its first tab, as the runtime does.
#[test]
fn a_tab_set_without_a_value_shows_its_first_tab() {
    for bind in [None, Some("active")] {
        let page = PageSpec::new(
            "index",
            ir(element("root", Attributes::default(), vec![tab_set(bind)])),
        );
        let html = page_html(&site(vec![page]), "index.html");
        assert!(
            html.contains(r#"data-lm="0.0.0.0" data-lm-selected="""#),
            "{html}"
        );
        assert!(
            html.contains(r#"data-lm="0.0.2" data-lm-hidden="""#),
            "{html}"
        );
    }
}

#[test]
fn a_dialog_with_no_signal_is_always_open() {
    let dialog = element(
        "dialog",
        Attributes::default(),
        vec![element("label", labelled("Always"), Vec::new())],
    );
    let page = PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![dialog])),
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains(r#"open="""#), "{html}");
    assert!(!html.contains("data-lm-hidden"));
}

#[test]
fn a_rendered_branch_is_there_only_when_its_signal_holds() {
    let branch = element(
        "if",
        Attributes {
            if_signal: Some("route".into()),
            if_eq: Some("home".into()),
            ..Attributes::default()
        },
        vec![element("label", labelled("home"), Vec::new())],
    );
    let page = PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![branch])),
    );
    let mut spec = site(vec![page]);

    let empty = page_html(&spec, "index.html");
    assert!(empty.contains(r#"<div class="lm-if" data-lm="0.0"></div>"#));

    spec.pages[0].signals = SignalEnv::new().with_global("route", "home");
    let taken = page_html(&spec, "index.html");
    assert!(taken.contains(">home<"));
    assert_eq!(node_paths(&taken), vec!["0", "0.0", "0.0.0"]);
}

/// An element bound to `signal`, showing `fallback` until the signal has a
/// value.
fn bound_label(signal: &str, fallback: &str) -> Element {
    element(
        "label",
        Attributes {
            bind: Some(BindSpec {
                kind: BindKind::Text,
                name: signal.to_string(),
            }),
            ..labelled(fallback)
        },
        Vec::new(),
    )
}

#[test]
fn a_bound_element_shows_what_the_page_is_rendered_with() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![bound_label("name", "(unknown)")],
        )),
    );
    let mut spec = site(vec![page]);

    let unset = page_html(&spec, "index.html");
    assert!(
        unset.contains(">(unknown)<"),
        "a signal the page has no value for leaves the fallback the author wrote: {unset}"
    );

    spec.pages[0].signals = SignalEnv::new().with_global("name", "Ada Lovelace");
    let bound = page_html(&spec, "index.html");
    assert!(
        bound.contains(">Ada Lovelace<"),
        "and a value it does have is what a visitor reads: {bound}"
    );
    assert!(!bound.contains("(unknown)"), "{bound}");
}

#[test]
fn a_bound_value_reaches_the_page_as_the_browser_reads_it() {
    let mut slider = element(
        "slider",
        Attributes {
            bind: Some(BindSpec {
                kind: BindKind::Value,
                name: "level".into(),
            }),
            min: Some(0.0),
            max: Some(100.0),
            value: Some(0.0),
            ..Attributes::default()
        },
        Vec::new(),
    );
    slider.attrs.id = Some("level".into());
    let toggle = element(
        "checkbox",
        Attributes {
            bind: Some(BindSpec {
                kind: BindKind::Checked,
                name: "agreed".into(),
            }),
            ..Attributes::default()
        },
        Vec::new(),
    );
    let button = element(
        "button",
        Attributes {
            bind_disabled: Some("busy".into()),
            ..labelled("Save")
        },
        Vec::new(),
    );
    let field = element(
        "input",
        Attributes {
            bind: Some(BindSpec {
                kind: BindKind::Text,
                name: "query".into(),
            }),
            ..Attributes::default()
        },
        Vec::new(),
    );
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![slider, toggle, button, field],
        )),
    );
    let mut spec = site(vec![page]);
    spec.pages[0].signals = SignalEnv::new()
        .with_global("level", "42")
        .with_global("agreed", "true")
        .with_global("busy", "true")
        .with_global("query", "lumen");

    let html = page_html(&spec, "index.html");
    assert!(html.contains(r#"value="42""#), "{html}");
    assert!(html.contains(r#"checked="""#), "{html}");
    assert!(html.contains(r#"disabled="""#), "{html}");
    assert!(
        html.contains(r#"value="lumen""#),
        "a text field's text is its value, which is the only place an `input` can hold it: {html}"
    );
}

#[test]
fn a_placeholder_outside_a_row_is_written_as_the_value_it_names() {
    let mut greeting = element("label", labelled("hello {name}"), Vec::new());
    greeting.interpolations = vec![InterpolationSlot::Global("name".to_string())];
    let mut badge = element("tile", labelled("tier"), Vec::new());
    badge.attrs.classes = vec!["tier-{plan}".to_string()];
    badge.interpolations = vec![InterpolationSlot::Global("plan".to_string())];
    // A name the page's state answers nothing for, which keeps its braces so
    // an authoring typo reads as one rather than as an empty string.
    let mut typo = element("label", labelled("nothing {missing} here"), Vec::new());
    typo.interpolations = vec![InterpolationSlot::Global("missing".to_string())];

    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![greeting, badge, typo],
        )),
    );
    let mut spec = site(vec![page]);
    spec.pages[0].signals = SignalEnv::new()
        .with_global("name", "Ada")
        .with_global("plan", "gold");

    let html = page_html(&spec, "index.html");
    assert!(html.contains(">hello Ada<"), "{html}");
    assert!(html.contains("tier-gold"), "{html}");
    assert!(html.contains(">nothing {missing} here<"), "{html}");
}

#[test]
fn a_page_with_no_state_keeps_every_placeholder_the_markup_wrote() {
    let mut greeting = element("label", labelled("hello {name}"), Vec::new());
    greeting.interpolations = vec![InterpolationSlot::Global("name".to_string())];
    let page = PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![greeting])),
    );

    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains(">hello {name}<"), "{html}");
}

#[test]
fn a_row_resolves_its_placeholders_once() {
    // A row whose record holds text that looks like a placeholder. The row
    // walk wrote it, and the walk around it must read it as the text it is
    // rather than as a name to look up.
    let mut label = element("label", labelled("{row.name}"), Vec::new());
    label.interpolations = vec![InterpolationSlot::Row("name".to_string())];
    let mut block = element("for", Attributes::default(), vec![label]);
    block.attrs.each = Some("items".into());
    let page = PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![block])),
    );
    let mut spec = site(vec![page]);
    spec.pages[0].signals = SignalEnv::new()
        .with_global("name", "Ada")
        .with_array("items", items(&["{name}"]));

    let html = page_html(&spec, "index.html");
    assert!(
        html.contains(">{name}<"),
        "the row's own text is text, not a second placeholder: {html}"
    );
}

#[test]
fn a_bound_row_reads_the_state_the_rest_of_the_page_does() {
    let mut label = bound_label("unit", "");
    label.attrs.classes = vec!["{row.name}".to_string()];
    label.interpolations = vec![InterpolationSlot::Row("name".to_string())];
    let mut block = element("for", Attributes::default(), vec![label]);
    block.attrs.each = Some("items".into());
    let page = PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![block])),
    );
    let mut spec = site(vec![page]);
    spec.pages[0].signals = SignalEnv::new()
        .with_global("unit", "kg")
        .with_array("items", items(&["mass", "weight"]));

    let html = page_html(&spec, "index.html");
    assert_eq!(
        html.matches(">kg<").count(),
        2,
        "every row resolved the binding, and the row walk left it to do so: {html}"
    );
    assert!(html.contains(r#"class="lm-label mass""#), "{html}");
}

/// A row template that reads the row's `name` and the iteration index.
fn row_label(text: &str) -> Element {
    let mut label = element("label", labelled(text), Vec::new());
    label.interpolations = vec![
        InterpolationSlot::Row("name".to_string()),
        InterpolationSlot::RowIndex,
    ];
    label
}

/// A page whose root holds a `<for>` over `items` with `body` as its row
/// template.
fn list_page(body: Vec<Element>) -> PageSpec {
    let block = element(
        "for",
        Attributes {
            each: Some("items".into()),
            key: Some("id".into()),
            ..Attributes::default()
        },
        body,
    );
    PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![block])),
    )
}

/// A page whose root holds a virtualized `<for>` over `items`, with one
/// label per row.
fn virtualized_page(row_height: Option<f32>) -> PageSpec {
    let block = element(
        "for",
        Attributes {
            each: Some("items".into()),
            key: Some("id".into()),
            virtualized: true,
            row_height,
            ..Attributes::default()
        },
        vec![row_label("{row.name}")],
    );
    PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![block])),
    )
}

/// The `items` rows, one `name` field each.
fn items(names: &[&str]) -> Vec<HashMap<String, String>> {
    names
        .iter()
        .map(|name| HashMap::from([("name".to_string(), (*name).to_string())]))
        .collect()
}

#[test]
fn a_for_block_with_nothing_to_show_emits_its_anchor_alone() {
    let spec = site(vec![list_page(vec![row_label("{row.name}")])]);
    let html = page_html(&spec, "index.html");
    assert!(html.contains(r#"<div class="lm-for" data-lm="0.0"></div>"#));
    assert!(!html.contains("row.name"));
}

#[test]
fn the_rows_a_page_is_rendered_with_are_in_the_document() {
    let mut spec = site(vec![list_page(vec![row_label("{row.name} #{$index}")])]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&["one", "two"]));

    let html = page_html(&spec, "index.html");

    assert!(
        html.contains(r#"<span class="lm-label" data-lm="0.0::0">one #0</span>"#),
        "the row's own value and its index are both written in: {html}"
    );
    assert!(html.contains(r#"<span class="lm-label" data-lm="0.0::1">two #1</span>"#));
    assert_eq!(node_paths(&html), vec!["0", "0.0", "0.0::0", "0.0::1"]);
    assert_well_formed(&html);
}

#[test]
fn a_row_element_is_numbered_by_its_flat_slot() {
    let body = vec![row_label("{row.name}"), row_label("#{$index}")];
    let mut spec = site(vec![list_page(body)]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&["one", "two"]));

    let html = page_html(&spec, "index.html");

    assert_eq!(
        node_paths(&html),
        vec!["0", "0.0", "0.0::0", "0.0::1", "0.0::2", "0.0::3"],
        "a row is as many slots as its template has elements, so row two starts at slot 2"
    );
    assert!(html.contains(r#"data-lm="0.0::2">two<"#));
    assert!(html.contains(r#"data-lm="0.0::3">#1<"#));
}

#[test]
fn a_row_value_is_escaped_like_any_other_text() {
    let mut spec = site(vec![list_page(vec![row_label("{row.name}")])]);
    spec.pages[0].signals =
        SignalEnv::new().with_array("items", items(&["<script>alert(\"x\")</script>"]));

    let html = page_html(&spec, "index.html");

    assert!(!html.contains("<script>alert"), "no row value is markup");
    assert!(html.contains("&lt;script&gt;alert(\"x\")&lt;/script&gt;"));
    assert_well_formed(&html);
}

#[test]
fn a_virtualized_block_emits_the_rows_a_first_screen_shows() {
    let names: Vec<String> = (0..40).map(|n| format!("row {n}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut spec = site(vec![virtualized_page(Some(56.0))]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&refs));

    let site = emitted(&spec);
    let html = site
        .file("index.html")
        .expect("the page emits")
        .contents
        .clone();

    // ceil(1080 / 56) rows, one slot each: the top of the list, whole.
    let mut want = vec!["0".to_string(), "0.0".to_string()];
    want.extend((0..20).map(|slot| format!("0.0::{slot}")));
    assert_eq!(
        node_paths(&html),
        want,
        "the document carries a first screen and the runtime builds the rest"
    );
    assert!(
        site.warnings.is_empty(),
        "a list the runtime completes on load is not a hole in the page: {:?}",
        site.warnings
    );
}

/// A virtualized grid over `items`: 84 by 92 pixel cells.
fn grid_page(virtualized: bool) -> PageSpec {
    let block = element(
        "for",
        Attributes {
            each: Some("items".into()),
            key: Some("id".into()),
            virtualized,
            row_height: Some(92.0),
            cell_width: Some(84.0),
            ..Attributes::default()
        },
        vec![row_label("{row.name}")],
    );
    PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![block])),
    )
}

#[test]
fn a_virtualized_grid_is_a_css_grid_carrying_a_first_screen_of_cells() {
    let names: Vec<String> = (0..400).map(|n| format!("cell {n}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut spec = site(vec![grid_page(true)]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&refs));

    let html = page_html(&spec, "index.html");

    assert!(
        html.contains(
            r#"<div class="lm-for" data-lm="0.0" style="display:grid;grid-template-columns:repeat(auto-fill,84px);grid-auto-rows:92px">"#
        ),
        "the browser wraps the cells itself: {html}"
    );
    // ceil(1080 / 92) grid rows of floor(1920 / 84) cells.
    assert_eq!(node_paths(&html).len(), 2 + 12 * 22);
    assert_well_formed(&html);
}

#[test]
fn a_cell_width_on_a_list_that_is_not_virtualized_lays_nothing_out() {
    let mut spec = site(vec![grid_page(false)]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&["one", "two"]));

    let html = page_html(&spec, "index.html");

    assert!(!html.contains("display:grid"), "{html}");
    assert_eq!(node_paths(&html).len(), 4);
}

#[test]
fn a_virtualized_block_with_no_runtime_to_finish_it_emits_every_row() {
    let names: Vec<String> = (0..40).map(|n| format!("row {n}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut spec = site(vec![virtualized_page(Some(56.0))]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&refs));
    spec.web.runtime = false;

    let html = page_html(&spec, "index.html");

    assert_eq!(
        node_paths(&html).len(),
        42,
        "nothing runs to add the rest, so a bound would delete them"
    );
}

#[test]
fn a_row_field_the_records_do_not_carry_is_reported() {
    let mut label = element("label", labelled("{row.title}"), Vec::new());
    label.interpolations = vec![InterpolationSlot::Row("title".to_string())];
    let mut spec = site(vec![list_page(vec![label])]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&["one"]));

    let site = emitted(&spec);

    assert!(
        site.warnings
            .iter()
            .any(|warning| warning.contains("title")),
        "a field no record carries is a build warning: {:?}",
        site.warnings
    );
}

#[test]
fn the_seed_block_is_json_the_runtime_can_read() {
    let mut page = simple_page();
    page.seed = Seed::new();
    page.seed.globals.insert("count".into(), SeedValue::I64(3));
    let html = page_html(&site(vec![page]), "index.html");

    let block = html
        .split(r#"<script type="application/json" id="lm-seed">"#)
        .nth(1)
        .expect("seed block")
        .split("</script>")
        .next()
        .expect("seed block end");
    let seed: Seed = serde_json::from_str(block).expect("seed parses");
    assert_eq!(seed.globals.get("count"), Some(&SeedValue::I64(3)));
    assert_eq!(seed.contract_version, LM_CONTRACT_VERSION);
}

#[test]
fn the_head_carries_what_a_crawler_reads() {
    let mut spec = site(vec![simple_page()]);
    spec.web.url = Some("https://example.com".into());
    spec.web.base_path = "/docs".into();
    spec.web.description = Some("A demo app".into());
    spec.web.og_image = Some("card.png".into());
    let html = page_html(&spec, "index.html");

    assert!(html.starts_with("<!doctype html>\n<html lang=\"en-US\" dir=\"ltr\""));
    assert!(html.contains(&format!(r#"data-lm-contract="{LM_CONTRACT_VERSION}""#)));
    assert!(html.contains(r#"data-lm-page="index""#));
    assert!(html.contains(r#"data-lm-base="/docs/""#));
    assert!(html.contains("<title>Demo</title>"));
    assert!(html.contains(r#"<meta name="description" content="A demo app">"#));
    assert!(html.contains(r#"<link rel="canonical" href="https://example.com/docs/index.html">"#));
    assert!(
        html.contains(r#"<meta property="og:image" content="https://example.com/docs/card.png">"#)
    );
    assert!(html.contains(r#"<meta name="twitter:card" content="summary_large_image">"#));
    assert!(html.contains(r#"<link rel="stylesheet" href="/docs/styles.css">"#));
    assert_well_formed(&html);
}

#[test]
fn a_page_title_beats_the_site_title() {
    let mut page = simple_page();
    page.title = Some("Settings".into());
    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains("<title>Settings</title>"));
}

#[test]
fn every_page_boots_the_same_way() {
    let spec = site(vec![
        simple_page(),
        PageSpec::new("about", ir(element("root", Attributes::default(), vec![]))),
    ]);
    let site = emitted(&spec);
    // The manifest is the one file a site writes under a name of its own, so
    // the URL a page fetches it from carries the build's marker instead.
    let boot = format!(
        r#"<script type="module">import init, {{ boot }} from "/lumen-web.js";init({{ module_or_path: "/lumen-web.wasm" }}).then(() => boot("/lumen.web.json?v={}"));</script>"#,
        lumen_web::build_id(&spec)
    );
    for file in site.files.iter().filter(|f| f.path.ends_with(".html")) {
        assert!(file.contents.contains(&boot), "{} has no boot", file.path);
    }
}

#[test]
fn locale_direction_follows_the_language() {
    let mut spec = site(vec![simple_page()]);
    spec.locale = LocaleSpec::new("ar-EG");
    let html = page_html(&spec, "index.html");
    assert!(html.contains(r#"<html lang="ar-EG" dir="rtl""#));
}

#[test]
fn a_tag_with_no_html_mapping_is_an_error() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![element("sparkline", Attributes::default(), Vec::new())],
        )),
    );
    assert_eq!(
        emit(&site(vec![page])),
        Err(EmitError::UnknownTag {
            page: "index".into(),
            tag: "sparkline".into(),
        })
    );
}

/// A site whose one page holds an add-on's element, with the add-on in the
/// site settings.
fn addon_site() -> SiteSpec {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![
                element(
                    "echo-view",
                    Attributes {
                        id: Some("view".into()),
                        text: Some("Loading".into()),
                        ..Attributes::default()
                    },
                    vec![element("label", labelled("inside"), Vec::new())],
                ),
                element("label", labelled("after"), Vec::new()),
            ],
        )),
    );
    let mut spec = site(vec![page]);
    spec.web.foreign.insert(
        "echo-view".into(),
        ForeignElement {
            html: "section".into(),
            void: false,
        },
    );
    spec.web.addons.push(WebAddon {
        name: "echo".into(),
        module: CheckedFile {
            path: "addons/echo.0123/echo.js".into(),
            integrity: "sha384-module".into(),
        },
        styles: vec![CheckedFile {
            path: "addons/echo.0123/echo.css".into(),
            integrity: "sha384-style".into(),
        }],
        head: Some(CheckedFile {
            path: "addons/echo.0123/early.js".into(),
            integrity: "sha384-head".into(),
        }),
        config: None,
    });
    spec
}

#[test]
fn an_addon_element_is_written_as_its_element_with_the_markup_inside() {
    let html = page_html(&addon_site(), "index.html");
    assert!(
        html.contains(
            r#"<section class="lm-echo-view" id="view" data-lm="0.0" data-lm-foreign="echo-view">Loading<span class="lm-label">inside</span></section>"#
        ),
        "{html}"
    );
    // The node after it keeps its path: the content inside took none.
    assert!(
        html.contains(r#"<span class="lm-label" data-lm="0.1">after</span>"#),
        "{html}"
    );
}

#[test]
fn an_addon_is_loaded_checked_and_handed_to_the_runtime() {
    let html = page_html(&addon_site(), "index.html");
    assert!(
        html.contains(
            r#"<link rel="stylesheet" href="/addons/echo.0123/echo.css" integrity="sha384-style">"#
        ),
        "{html}"
    );
    assert!(
        html.contains(r#"<script type="importmap">{"integrity":{"/addons/echo.0123/echo.js":"sha384-module"}}</script>"#),
        "{html}"
    );
    assert!(
        html.contains(
            r#"<script src="/addons/echo.0123/early.js" integrity="sha384-head"></script>"#
        ),
        "{html}"
    );
    assert!(
        html.contains(r#"<link rel="modulepreload" href="/addons/echo.0123/echo.js" integrity="sha384-module">"#),
        "{html}"
    );
    // The import map is in place before any module is fetched.
    let map = html.find("importmap").expect("an import map");
    let first_module = html.find("modulepreload").expect("a preload");
    assert!(map < first_module, "{html}");
    assert!(
        html.contains(r#"import * as a0 from "/addons/echo.0123/echo.js";"#),
        "{html}"
    );
    assert!(html.contains(", [a0]));</script>"), "{html}");

    let site = emitted(&addon_site());
    let manifest: Manifest =
        serde_json::from_str(&site.file(DEFAULT_MANIFEST_FILE).expect("manifest").contents)
            .expect("parses");
    assert_eq!(manifest.addons.len(), 1);
    assert_eq!(manifest.addons[0].name, "echo");
    assert_eq!(manifest.addons[0].module, "addons/echo.0123/echo.js");
    assert_eq!(manifest.foreign["echo-view"].html, "section");
}

#[test]
fn a_site_with_no_addon_boots_the_way_it_always_has() {
    let html = page_html(&site(vec![simple_page()]), "index.html");
    assert!(!html.contains("importmap"), "{html}");
    assert!(!html.contains("import * as"), "{html}");
}

#[test]
fn an_addon_runs_nothing_on_a_page_that_carries_no_runtime() {
    let mut spec = addon_site();
    spec.web.runtime = false;
    let html = page_html(&spec, "index.html");
    // What styles the fallback content still arrives.
    assert!(html.contains("/addons/echo.0123/echo.css"), "{html}");
    assert!(!html.contains("echo.js"), "{html}");
    assert!(!html.contains("early.js"), "{html}");
}

#[test]
fn a_site_needs_pages_with_distinct_keys() {
    assert_eq!(emit(&site(Vec::new())), Err(EmitError::NoPages));
    assert_eq!(
        emit(&site(vec![simple_page(), simple_page()])),
        Err(EmitError::DuplicatePage("index".into()))
    );

    let mut spec = site(vec![simple_page()]);
    spec.web.entry = "missing".into();
    assert_eq!(emit(&spec), Err(EmitError::UnknownEntry("missing".into())));

    let mut spec = site(vec![PageSpec::new(
        "",
        ir(element("root", Attributes::default(), vec![])),
    )]);
    spec.web.entry = String::new();
    assert_eq!(emit(&spec), Err(EmitError::EmptyPageKey));
}

#[test]
fn the_entry_page_is_the_document_a_server_hands_out_for_the_site() {
    let mut spec = site(vec![
        PageSpec::new("main", ir(element("root", Attributes::default(), vec![]))),
        PageSpec::new(
            "settings",
            ir(element("root", Attributes::default(), vec![])),
        ),
    ]);
    spec.web.entry = "main".into();
    let site = emitted(&spec);
    let paths: Vec<&str> = site.files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.contains(&"index.html"), "{paths:?}");
    assert!(!paths.contains(&"main.html"), "{paths:?}");

    let manifest: Manifest =
        serde_json::from_str(&site.file(DEFAULT_MANIFEST_FILE).expect("manifest").contents)
            .expect("manifest parses");
    assert_eq!(
        manifest
            .pages
            .get("main")
            .map(|page| page.document.as_str()),
        Some("index.html")
    );

    // Two pages cannot both be the site's front door.
    let mut clash = site_spec_with_index_and_main();
    clash.web.entry = "main".into();
    assert_eq!(
        emit(&clash),
        Err(EmitError::DuplicateDocument("index.html".into()))
    );
}

/// A site keyed both `index` and `main`, which only collides once `main` is
/// the entry.
fn site_spec_with_index_and_main() -> SiteSpec {
    site(vec![
        PageSpec::new("main", ir(element("root", Attributes::default(), vec![]))),
        simple_page(),
    ])
}

#[test]
fn a_link_to_a_page_points_at_the_document_it_was_emitted_as() {
    let mut spec = site(vec![
        simple_page(),
        PageSpec::new(
            "settings",
            ir(element("root", Attributes::default(), vec![])),
        ),
    ]);
    spec.web.base_path = "/docs".into();
    let html = page_html(&spec, "index.html");
    assert!(html.contains(r#"href="/docs/settings.html""#), "{html}");
}

#[test]
fn every_site_carries_the_shell_a_deep_path_falls_back_to() {
    let mut page = simple_page();
    page.signals = SignalEnv::new().with_global("route.path", "index");
    Arc::make_mut(&mut page.ir).root.children.push(element(
        "if",
        Attributes {
            if_signal: Some("route.path".into()),
            if_eq: Some("index".into()),
            ..Attributes::default()
        },
        vec![element("label", labelled("Only on the page"), Vec::new())],
    ));
    let site = emitted(&site(vec![page]));
    let shell = site
        .file("404.html")
        .expect("the shell is emitted")
        .contents
        .clone();
    // The shell shows no page: which one it is comes from the address bar.
    assert!(!shell.contains("Only on the page"), "{shell}");
    assert!(shell.contains(r#"data-lm-page="index""#));
    assert!(
        site.file("index.html")
            .expect("index")
            .contents
            .contains("Only on the page")
    );
}

#[test]
fn a_host_that_can_rewrite_gets_the_file_that_tells_it_to() {
    let mut spec = site(vec![simple_page()]);
    spec.web.base_path = "/docs".into();
    spec.web.host = HostRewrite::Netlify;
    assert_eq!(
        emitted(&spec)
            .file("_redirects")
            .expect("rewrites")
            .contents,
        "/docs/*  /docs/404.html  200\n"
    );

    spec.web.host = HostRewrite::Vercel;
    assert!(
        emitted(&spec)
            .file("vercel.json")
            .expect("rewrites")
            .contents
            .contains("\"destination\": \"/docs/404.html\"")
    );

    spec.web.host = HostRewrite::Static;
    assert!(emitted(&spec).file("_redirects").is_none());
    assert!(emitted(&spec).file("vercel.json").is_none());
}

#[test]
fn a_locale_tree_sits_under_its_tag_and_shares_the_site_s_files() {
    let mut spec = site(vec![
        simple_page(),
        PageSpec::new(
            "settings",
            ir(element("root", Attributes::default(), vec![])),
        ),
    ]);
    spec.web.url = Some("https://example.com".into());
    spec.locale = LocaleSpec {
        default_locale: "en-US".into(),
        alternates: vec!["en-US".into()],
        ..LocaleSpec::new("de-DE")
    };
    let site = emitted(&spec);
    let paths: Vec<&str> = site.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["de-DE/index.html", "de-DE/settings.html", "de-DE/404.html"]
    );

    let html = site
        .file("de-DE/index.html")
        .expect("the German home page")
        .contents
        .clone();
    // Its own links stay in its own tree; the stylesheet is the site's.
    assert!(html.contains(r#"href="/de-DE/settings.html""#), "{html}");
    assert!(html.contains(r#"href="/styles.css""#), "{html}");
    assert!(
        html.contains(r#"<link rel="canonical" href="https://example.com/de-DE/index.html">"#),
        "{html}"
    );
    assert!(
        html.contains(r#"hreflang="en-US" href="https://example.com/index.html""#),
        "{html}"
    );
    assert!(
        html.contains(r#"hreflang="x-default" href="https://example.com/index.html""#),
        "{html}"
    );
}

#[test]
fn a_site_with_a_url_lists_its_pages_for_a_crawler() {
    let mut spec = site(vec![
        simple_page(),
        PageSpec::new(
            "settings",
            ir(element("root", Attributes::default(), vec![])),
        ),
    ]);
    spec.web.url = Some("https://example.com".into());
    spec.web.sitemap = true;
    spec.pages[1].modified = Some(UNIX_EPOCH + Duration::from_secs(1_781_953_200));
    let sitemap = sitemap(&spec);
    assert!(
        sitemap.contains("<loc>https://example.com/index.html</loc>"),
        "{sitemap}"
    );
    assert!(
        sitemap.contains("<loc>https://example.com/settings.html</loc>"),
        "{sitemap}"
    );
    // A page that can be dated says when it changed; one that cannot is
    // listed without a date rather than with a made-up one.
    assert!(
        sitemap.contains("<lastmod>2026-06-20T11:00:00Z</lastmod>"),
        "{sitemap}"
    );
    assert_eq!(sitemap.matches("<lastmod>").count(), 1, "{sitemap}");
    // One language cross-links to nothing, so the namespace stays out.
    assert!(!sitemap.contains("xhtml"), "{sitemap}");

    spec.web.sitemap = false;
    assert!(emitted(&spec).file("sitemap.xml").is_none());
}

#[test]
fn a_page_kept_out_of_an_index_says_so_and_is_not_listed() {
    let mut spec = site(vec![
        simple_page(),
        PageSpec {
            index: false,
            ..PageSpec::new(
                "settings",
                ir(element("root", Attributes::default(), vec![])),
            )
        },
    ]);
    spec.web.url = Some("https://example.com".into());
    spec.web.sitemap = true;

    let settings = page_html(&spec, "settings.html");
    assert!(
        settings.contains(r#"<meta name="robots" content="noindex">"#),
        "{settings}"
    );
    // The rest of what the head says about the page is unchanged: a link to
    // it still previews where someone pastes it.
    assert!(
        settings.contains(r#"<link rel="canonical" href="https://example.com/settings.html">"#),
        "{settings}"
    );
    let index = page_html(&spec, "index.html");
    assert!(!index.contains("name=\"robots\""), "{index}");

    let sitemap = sitemap(&spec);
    assert!(!sitemap.contains("settings.html"), "{sitemap}");
    assert!(
        sitemap.contains("<loc>https://example.com/index.html</loc>"),
        "{sitemap}"
    );

    // With nothing left to list there is no list, and so nothing for
    // `robots.txt` to point at either.
    spec.pages[0].index = false;
    spec.web.robots = true;
    let site = emitted(&spec);
    assert!(site.file("sitemap.xml").is_none());
    let robots = &site.file("robots.txt").expect("a robots file").contents;
    assert!(!robots.contains("Sitemap:"), "{robots}");
}

#[test]
fn robots_txt_names_the_sitemap_it_was_written_beside() {
    let mut spec = site(vec![simple_page()]);
    spec.web.url = Some("https://example.com".into());
    spec.web.base_path = "/docs/".into();
    spec.web.sitemap = true;
    spec.web.robots = true;

    let robots = emitted(&spec)
        .file("robots.txt")
        .expect("a robots file")
        .contents
        .clone();
    assert_eq!(
        robots,
        "User-agent: *\nAllow: /\n\nSitemap: https://example.com/docs/sitemap.xml\n"
    );

    spec.web.robots = false;
    assert!(emitted(&spec).file("robots.txt").is_none());
}

#[test]
fn a_translated_page_is_listed_beside_its_other_languages() {
    let mut spec = site(vec![
        simple_page(),
        PageSpec::new(
            "settings",
            ir(element("root", Attributes::default(), vec![])),
        ),
    ]);
    spec.web.url = Some("https://example.com".into());
    // A site published at two addresses lists the one its pages call
    // canonical, or the sitemap argues with the documents it lists.
    spec.web.canonical = Some("https://www.example.com".into());
    spec.web.sitemap = true;
    spec.locale.alternates = vec!["de-DE".into()];
    let sitemap = sitemap(&spec);

    assert_eq!(sitemap.matches("<url>").count(), 4, "{sitemap}");
    assert!(
        sitemap.contains(r#"<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:xhtml="http://www.w3.org/1999/xhtml">"#),
        "{sitemap}"
    );
    for location in [
        "https://www.example.com/index.html",
        "https://www.example.com/de-DE/index.html",
        "https://www.example.com/settings.html",
        "https://www.example.com/de-DE/settings.html",
    ] {
        assert!(
            sitemap.contains(&format!("<loc>{location}</loc>")),
            "{sitemap}"
        );
    }
    assert!(!sitemap.contains("https://example.com/"), "{sitemap}");

    // Every entry for a page carries the whole set, itself included, which
    // is what tells a crawler the languages belong together.
    let links: Vec<&str> = sitemap
        .match_indices("<xhtml:link")
        .map(|(at, _)| {
            let rest = &sitemap[at..];
            &rest[..rest.find("/>").expect("a closed link") + 2]
        })
        .collect();
    assert_eq!(links.len(), 12, "{sitemap}");
    // The last two entries are the two languages of `settings`, and both
    // carry the same three links.
    let settings = [
        r#"<xhtml:link rel="alternate" hreflang="en-US" href="https://www.example.com/settings.html"/>"#,
        r#"<xhtml:link rel="alternate" hreflang="de-DE" href="https://www.example.com/de-DE/settings.html"/>"#,
        r#"<xhtml:link rel="alternate" hreflang="x-default" href="https://www.example.com/settings.html"/>"#,
    ];
    assert_eq!(links[6..9], settings);
    assert_eq!(links[9..12], settings);
}

#[test]
fn a_site_emitted_without_the_runtime_loads_nothing() {
    let mut spec = site(vec![simple_page()]);
    spec.web.runtime = false;
    let html = page_html(&spec, "index.html");
    assert!(!html.contains("<script"), "{html}");
    assert!(!html.contains("lumen-web.wasm"), "{html}");
    assert!(!html.contains("lumen.web.json"), "{html}");
    // The page itself is all there, which is the point of the mode.
    assert!(html.contains("Hello"));
    assert!(html.contains(r#"href="/styles.css""#));
}

/// A component the build could not run reaches the page as the box the
/// runtime replaces.
///
/// The build fills these before the emitter sees them, so a tree that still
/// carries one is an app whose component could not be called at all; `lumenc
/// web` names it. Writing the box rather than refusing keeps the rest of the
/// site emittable, and what the use site wrote inside the marker goes when the
/// marker does, so the box is empty.
#[test]
fn a_component_that_could_not_be_run_is_an_empty_box_in_the_page() {
    let inside = element(
        "label",
        Attributes {
            text: Some("placeholder".into()),
            ..Attributes::default()
        },
        Vec::new(),
    );
    let mut marker = element("Card", Attributes::default(), vec![inside]);
    marker.frag_use = Some(Box::new(FragmentUse {
        key: "Card".into(),
        args: Vec::new(),
        slot_children: false,
    }));
    let page = PageSpec::new(
        "index",
        ir(element("root", Attributes::default(), vec![marker])),
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(
        html.contains(r#"<div class="lm-fragment" data-lm="0.0"></div>"#),
        "{html}"
    );
    assert!(!html.contains("placeholder"), "{html}");
}

/// What a page's app wrote onto one node while it ran.
fn node_state(tag: &str) -> NodeState {
    NodeState {
        tag: tag.to_string(),
        ..NodeState::default()
    }
}

/// A page whose run settled with `nodes` written onto it.
fn run_page(root: Element, nodes: &[(&str, NodeState)]) -> PageSpec {
    PageSpec {
        nodes: nodes
            .iter()
            .map(|(path, state)| ((*path).to_string(), state.clone()))
            .collect(),
        ..PageSpec::new("index", ir(root))
    }
}

/// The class a script set reaches both the element and the seed. The seed is
/// what stops the runtime writing the markup's own list back over it on the
/// first tick.
#[test]
fn a_class_the_app_set_reaches_the_page_and_the_seed() {
    let page = run_page(
        element(
            "root",
            Attributes::default(),
            vec![element("label", labelled("Hello"), Vec::new())],
        ),
        &[
            (
                "0",
                NodeState {
                    classes: vec!["theme-dark".into()],
                    ..node_state("root")
                },
            ),
            (
                "0.0",
                NodeState {
                    classes: vec!["lit".into()],
                    ..node_state("label")
                },
            ),
        ],
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(
        html.contains(r#"<div class="lm-root theme-dark""#),
        "{html}"
    );
    assert!(html.contains(r#"<span class="lm-label lit""#), "{html}");
    assert!(
        html.contains(r#""nodes":{"0":{"classes":["theme-dark"]}"#),
        "{html}"
    );
}

/// An element's `style` attribute is written as its inline style, the way a
/// browser reads one.
#[test]
fn the_style_the_markup_wrote_is_the_elements_inline_style() {
    let page = PageSpec::new(
        "index",
        ir(element(
            "root",
            Attributes::default(),
            vec![element(
                "label",
                Attributes {
                    inline_style: vec![
                        ("display".to_string(), "none".to_string()),
                        ("color".to_string(), "red".to_string()),
                    ],
                    ..labelled("Hello")
                },
                Vec::new(),
            )],
        )),
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(
        html.contains(r#"style="display: none; color: red;""#),
        "{html}"
    );
}

/// What a run left on a node is its whole inline style, and it replaces the
/// markup's rather than adding to it.
#[test]
fn a_run_s_inline_style_replaces_the_markup_s() {
    let page = run_page(
        element(
            "root",
            Attributes::default(),
            vec![element(
                "label",
                Attributes {
                    inline_style: vec![("color".to_string(), "red".to_string())],
                    ..labelled("Hello")
                },
                Vec::new(),
            )],
        ),
        &[(
            "0.0",
            NodeState {
                style: vec![("color".to_string(), "blue".to_string())],
                ..node_state("label")
            },
        )],
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains(r#"style="color: blue;""#), "{html}");
    assert!(!html.contains("color: red"), "{html}");
}

/// An attribute, an inline style and a text a script set all reach the page.
#[test]
fn what_a_script_set_on_a_node_reaches_the_page() {
    let page = run_page(
        element(
            "root",
            Attributes::default(),
            vec![element("label", labelled("Hello"), Vec::new())],
        ),
        &[(
            "0.0",
            NodeState {
                attrs: [("role".to_string(), "status".to_string())]
                    .into_iter()
                    .collect(),
                style: vec![("color".to_string(), "red".to_string())],
                text: Some("Goodbye".into()),
                ..node_state("label")
            },
        )],
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains(r#"role="status""#), "{html}");
    assert!(html.contains(r#"style="color: red;""#), "{html}");
    assert!(html.contains(">Goodbye</span>"), "{html}");
    assert!(!html.contains(">Hello<"), "{html}");
}

/// A node the app never touched is written the way it always was, so a page
/// whose app writes onto nothing carries no node seed at all.
#[test]
fn a_node_the_app_left_alone_is_written_as_it_was() {
    let root = element(
        "root",
        Attributes::default(),
        vec![element("label", labelled("Hello"), Vec::new())],
    );
    let untouched = page_html(
        &site(vec![PageSpec::new("index", ir(root.clone()))]),
        "index.html",
    );
    let run = run_page(root, &[("0.0", node_state("label"))]);
    assert_eq!(page_html(&site(vec![run]), "index.html"), untouched);
}

/// A translatable element keeps the text the catalogue gave it. The app runs
/// once and every locale is emitted from that run, so writing its text here
/// would put the default locale's string in every other locale's document.
#[test]
fn a_translatable_node_keeps_the_emitted_text() {
    let label = element(
        "label",
        Attributes {
            translatable: Some("greeting".into()),
            ..labelled("Bonjour")
        },
        Vec::new(),
    );
    let page = run_page(
        element("root", Attributes::default(), vec![label]),
        &[(
            "0.0",
            NodeState {
                text: Some("Hello".into()),
                ..node_state("label")
            },
        )],
    );
    let html = page_html(&site(vec![page]), "index.html");
    assert!(html.contains(">Bonjour</span>"), "{html}");
    assert!(!html.contains("Hello"), "{html}");
}

/// A script that changes the shape of the tree while it runs renumbers every
/// node after the change, so a path names a different node in each half. The
/// page is written from its markup from there on, and the build says so.
#[test]
fn a_tree_the_app_reshaped_stops_the_overrides_and_warns() {
    let page = run_page(
        element(
            "root",
            Attributes::default(),
            vec![
                element("label", labelled("first"), Vec::new()),
                element("label", labelled("second"), Vec::new()),
            ],
        ),
        &[
            ("0.0", node_state("box")),
            (
                "0.1",
                NodeState {
                    classes: vec!["lit".into()],
                    ..node_state("label")
                },
            ),
        ],
    );
    let site = emitted(&site(vec![page]));
    let html = site
        .file("index.html")
        .expect("the page emits")
        .contents
        .clone();
    assert!(!html.contains("lit"), "{html}");
    assert_eq!(
        site.warnings,
        [
            "page `index`: the app changed the shape of the tree while it ran, so what it wrote \
          onto nodes is not written into the document"
        ]
    );
}

/// A component element inside a `<for>` row template, which is the marker the
/// runtime fills once per row.
fn row_marker() -> Element {
    let mut marker = element("Ticket", Attributes::default(), Vec::new());
    marker.frag_use = Some(Box::new(FragmentUse {
        key: "Ticket".into(),
        args: vec![("title".into(), "{row.name}".into())],
        slot_children: false,
    }));
    marker
}

/// A `<for>` row's component is written into the document as the body the
/// call produced for that row, at the path the marker stands at.
#[test]
fn a_row_component_body_is_written_where_its_box_would_have_been() {
    let mut spec = site(vec![list_page(vec![row_marker()])]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&["one", "two"]));
    spec.pages[0]
        .fills
        .with_block("0.0".into(), "items".into(), 2);
    spec.pages[0]
        .fills
        .with_body("0.0::0".into(), element("label", labelled("one!"), vec![]));
    spec.pages[0]
        .fills
        .with_body("0.0::1".into(), element("label", labelled("two!"), vec![]));

    let site = emitted(&spec);
    let html = site
        .file("index.html")
        .expect("the page emits")
        .contents
        .clone();

    assert!(
        html.contains(r#"<span class="lm-label" data-lm="0.0::0">one!</span>"#),
        "{html}"
    );
    assert!(html.contains(r#"data-lm="0.0::1">two!<"#), "{html}");
    assert!(!html.contains("lm-fragment"), "no box is left: {html}");
    assert_eq!(site.warnings, Vec::<String>::new());
    assert_well_formed(&html);
}

/// A row marker the build read no body for keeps its box and is reported
/// once, because an empty element is what a reader would not notice.
#[test]
fn a_row_component_with_no_body_is_a_reported_box() {
    let mut spec = site(vec![list_page(vec![row_marker()])]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&["one", "two"]));

    let site = emitted(&spec);
    let html = site
        .file("index.html")
        .expect("the page emits")
        .contents
        .clone();

    assert_eq!(
        html.matches("lm-fragment").count(),
        2,
        "one box per row: {html}"
    );
    let said: Vec<&String> = site
        .warnings
        .iter()
        .filter(|warning| warning.contains("Ticket"))
        .collect();
    assert_eq!(said.len(), 1, "said once per page: {:?}", site.warnings);
}

/// Bodies read off a list the page is not written from are dropped rather
/// than written: a card built for a row the document does not show is a wrong
/// page, and the box says nothing rather than something false.
#[test]
fn a_block_whose_rows_moved_loses_its_bodies() {
    let mut spec = site(vec![list_page(vec![row_marker()])]);
    spec.pages[0].signals = SignalEnv::new().with_array("items", items(&["one"]));
    spec.pages[0]
        .fills
        .with_block("0.0".into(), "items".into(), 2);
    spec.pages[0]
        .fills
        .with_body("0.0::0".into(), element("label", labelled("one!"), vec![]));

    let site = emitted(&spec);
    let html = site
        .file("index.html")
        .expect("the page emits")
        .contents
        .clone();

    assert!(!html.contains("one!"), "{html}");
    assert!(html.contains("lm-fragment"), "{html}");
    assert!(
        site.warnings
            .iter()
            .any(|warning| warning.contains("a different list")),
        "{:?}",
        site.warnings
    );
}
