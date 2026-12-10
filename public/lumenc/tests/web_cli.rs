//! `lumenc web` end to end, on the apps in this repository.
//!
//! Each case runs the real binary against a real app and reads what landed on
//! disk: the file set, the documents themselves, and whether a link in one
//! points at another. The browser runtime stands in as two files in a
//! directory named by `--lib-dir`, so a build here copies what it is given
//! and never reaches the network.

use std::collections::BTreeSet;
use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The repository this test is built from.
fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("public/lumenc sits two levels under the repository")
        .to_path_buf()
}

/// A fresh directory of its own for one case.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumen-web-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the scratch directory");
    dir
}

/// A stand-in for the prebuilt browser runtime: what a build copies is not
/// this test's subject, only that it copies it.
fn runtime_dir(scratch: &Path) -> PathBuf {
    let dir = scratch.join("lib");
    std::fs::create_dir_all(&dir).expect("create the runtime directory");
    // An empty module carrying the section that says which artifact format
    // it reads, which `lumenc web` checks before writing a site.
    let mut wasm = b"\0asm\x01\0\0\0".to_vec();
    wasm.extend(lumen_ir::format_marker::wasm_section(
        lumen_ir::artifact::FORMAT_VERSION,
    ));
    std::fs::write(dir.join("lumen-web.wasm"), wasm).expect("write the wasm stub");
    std::fs::write(dir.join("lumen-web.js"), b"export function boot() {}\n")
        .expect("write the module stub");
    dir
}

/// Build `app` into `out`, and hand back what the command printed.
fn web(app: &str, out: &Path, extra: &[&str]) -> String {
    let scratch = out.parent().expect("the site sits inside a scratch dir");
    let mut command = Command::new(env!("CARGO_BIN_EXE_lumenc"));
    command
        .arg("web")
        .arg(repo().join(app))
        .arg("--out")
        .arg(out)
        .arg("--lib-dir")
        .arg(runtime_dir(scratch))
        .args(extra);
    let output = command.output().expect("running lumenc web");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "lumenc web {app} failed:\n{text}");
    text
}

/// Every file in the site, as paths relative to its root.
fn files(root: &Path) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read the site").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.insert(
                    path.strip_prefix(root)
                        .expect("inside the site")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    found
}

/// `path` with the content hash taken back out, when it carries one.
///
/// Every file a build writes but the documents themselves is named after its
/// own bytes, so a test asks for `styles.css` and gets the name the build
/// chose for it.
fn unhashed(path: &str) -> Option<String> {
    let (before, ext) = path.rsplit_once('.')?;
    let (stem, hash) = before.rsplit_once('.')?;
    (hash.len() == 16 && hash.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| format!("{stem}.{ext}"))
}

/// The single file in the site that was written as `name`.
fn hashed(root: &Path, name: &str) -> String {
    let files = files(root);
    let mut found: Vec<String> = files
        .iter()
        .filter(|path| unhashed(path).as_deref() == Some(name))
        .cloned()
        .collect();
    assert_eq!(found.len(), 1, "no single `{name}` in {files:?}");
    found.remove(0)
}

/// Whether the site carries a file that was written as `name`.
fn carries(root: &Path, name: &str) -> bool {
    files(root)
        .iter()
        .any(|path| unhashed(path).as_deref() == Some(name))
}

fn read(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(name)).unwrap_or_else(|e| panic!("read {name}: {e}"))
}

/// Every document in the site.
fn documents(root: &Path) -> Vec<String> {
    files(root)
        .into_iter()
        .filter(|path| path.ends_with(".html"))
        .collect()
}

/// Fail unless every element in `html` is closed, in order.
///
/// An HTML document is not XML - `<img>` and `<meta>` carry no end tag - so
/// this walks the tags rather than handing them to the XML parser.
fn assert_well_formed(name: &str, html: &str) {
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
        if let Some(close) = inner.strip_prefix('/') {
            assert_eq!(
                stack.pop().as_deref(),
                Some(close.trim()),
                "{name}: `</{close}>` closes nothing"
            );
            continue;
        }
        let tag = inner
            .split(|c: char| c.is_whitespace())
            .next()
            .expect("a tag name")
            .to_string();
        assert!(!tag.is_empty(), "{name}: empty tag name");
        if lumen_html::is_void(&tag) {
            continue;
        }
        if tag == "script" || tag == "style" {
            let close = format!("</{tag}>");
            i += html[i..].find(&close).expect("unterminated script") + close.len();
            continue;
        }
        stack.push(tag);
    }
    assert!(stack.is_empty(), "{name}: unclosed elements {stack:?}");
}

/// Every value of one attribute in a document, in document order.
fn attribute_values(html: &str, attribute: &str) -> Vec<String> {
    let needle = format!("{attribute}=\"");
    let mut values = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find(&needle) {
        rest = &rest[at + needle.len()..];
        let end = rest.find('"').expect("unterminated attribute");
        values.push(rest[..end].to_string());
        rest = &rest[end..];
    }
    values
}

/// Fail unless every node of the page has a path of its own: the browser
/// runtime binds to those, so a repeat would bind the wrong node.
fn assert_paths_are_unique(name: &str, html: &str) {
    let paths = attribute_values(html, "data-lm");
    let mut unique: Vec<String> = paths.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        paths.len(),
        unique.len(),
        "{name}: repeated data-lm {paths:?}"
    );
}

/// Fail unless every reference into the site reaches the file it names, or,
/// for a page, the shell that answers a path with no document of its own.
///
/// A file the build wrote is named after its own contents, so a reference to
/// one is either exactly right or points at nothing.
fn assert_links_resolve(root: &Path, base: &str, name: &str, html: &str) {
    for attribute in ["href", "src"] {
        for reference in attribute_values(html, attribute) {
            if !reference.starts_with(base) {
                continue;
            }
            let relative = reference.trim_start_matches(base);
            let relative = relative.split('?').next().unwrap_or(relative);
            if relative.is_empty() {
                continue;
            }
            let target = root.join(relative);
            // A page's URL is a document, and a path with no document of its
            // own is served the shell.
            if relative.ends_with(".html") || !relative.contains('.') {
                assert!(
                    target.exists() || root.join("404.html").exists(),
                    "{name}: `{reference}` reaches neither a document nor the shell"
                );
                continue;
            }
            assert!(target.is_file(), "{name}: `{reference}` names no file");
        }
    }
}

fn check_documents(root: &Path, base: &str) {
    for name in documents(root) {
        let html = read(root, &name);
        assert_well_formed(&name, &html);
        assert_paths_are_unique(&name, &html);
        assert_links_resolve(root, base, &name, &html);
    }
}

#[test]
fn a_page_of_the_app_becomes_a_document_of_the_site() {
    let scratch = scratch("pages");
    let out = scratch.join("site");
    web("apps/pages-demo", &out, &[]);

    let files = files(&out);
    // The documents are the site's URLs, so they keep their names.
    for expected in [
        "index.html",
        "settings.html",
        "user.html",
        "404.html",
        "lumen.web.json",
    ] {
        assert!(files.contains(expected), "no `{expected}` in {files:?}");
    }
    // Everything else is named after its own contents.
    for expected in ["styles.css", "app.lmna", "lumen-web.wasm", "lumen-web.js"] {
        assert!(
            carries(&out, expected),
            "no hashed `{expected}` in {files:?}"
        );
        assert!(
            !files.contains(expected),
            "`{expected}` is unhashed in {files:?}"
        );
    }
    check_documents(&out, "/");

    let index = read(&out, "index.html");
    // The home page's own content is in the document, not fetched later.
    assert!(
        index.contains("Welcome to the file-based pages demo."),
        "{index}"
    );
    // A link to a page is a link to that page's document; a deeper path
    // stays the path the author wrote, for the app to resolve.
    assert!(index.contains(r#"href="/settings.html""#), "{index}");
    assert!(index.contains(r#"href="/user/42""#), "{index}");
    // A page the visitor is not on is an empty anchor waiting for it.
    let settings = read(&out, "settings.html");
    assert!(
        settings.contains(r#"data-lm-page="settings""#),
        "{settings}"
    );
    assert!(!settings.contains("Welcome to the file-based pages demo."));
}

#[test]
fn a_static_site_is_the_same_pages_with_nothing_to_run_them() {
    let scratch = scratch("static");
    let out = scratch.join("site");
    // No `--lib-dir`: a static site is asked for the pages alone, so there is
    // nothing for the build to go looking for.
    let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .args(["web"])
        .arg(repo().join("apps/pages-demo"))
        .arg("--out")
        .arg(&out)
        .args(["--render", "static"])
        .output()
        .expect("running lumenc web");
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{printed}");
    // A missing runtime is what a `csr` build warns about, and this one was
    // never looking for one.
    assert!(
        !printed.contains("nothing runs in the browser"),
        "{printed}"
    );

    let files = files(&out);
    for expected in ["index.html", "settings.html", "404.html"] {
        assert!(files.contains(expected), "no `{expected}` in {files:?}");
    }
    assert!(carries(&out, "styles.css"), "no stylesheet in {files:?}");
    for absent in ["lumen-web.wasm", "lumen-web.js", "app.lmna"] {
        assert!(!carries(&out, absent), "`{absent}` in {files:?}");
    }
    assert!(!files.contains("lumen.web.json"), "{files:?}");
    check_documents(&out, "/");

    // The markup is all there; what is gone is everything that would run it.
    let index = read(&out, "index.html");
    assert!(
        index.contains("Welcome to the file-based pages demo."),
        "{index}"
    );
    assert!(index.contains(r#"href="/settings.html""#), "{index}");
    assert!(!index.contains("<script"), "{index}");
}

/// A runtime from another release reads another artifact format, so a site
/// built with it would never start. The build stops before writing anything
/// and says what each side reads and how to pair them, for a runtime named by
/// `--lib-dir` as much as for a downloaded one; a runtime from before the
/// format marker is refused the same way.
#[test]
fn a_runtime_in_another_format_stops_the_build() {
    let format = lumen_ir::artifact::FORMAT_VERSION;
    let mut older = b"\0asm\x01\0\0\0".to_vec();
    older.extend(lumen_ir::format_marker::wasm_section(format - 1));
    let unmarked = b"\0asm\x01\0\0\0".to_vec();
    for (case, wasm, says) in [
        (
            "older",
            older,
            format!("reads artifact format {}", format - 1),
        ),
        (
            "unmarked",
            unmarked,
            "carries no artifact format marker".to_string(),
        ),
    ] {
        let scratch = scratch(&format!("mismatch-{case}"));
        let lib = runtime_dir(&scratch);
        std::fs::write(lib.join("lumen-web.wasm"), wasm).expect("write the runtime");
        let out = scratch.join("site");
        let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
            .arg("web")
            .arg(repo().join("apps/pages-demo"))
            .arg("--out")
            .arg(&out)
            .arg("--lib-dir")
            .arg(&lib)
            .output()
            .expect("running lumenc web");
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.status.code(), Some(1), "{case}: {printed}");
        for needle in [
            format!("writes artifact format {format}"),
            says,
            lib.join("lumen-web.wasm").display().to_string(),
            "--lib-dir".to_string(),
            "LUMEN_LIB_DIR".to_string(),
            "install.sh --version".to_string(),
        ] {
            assert!(printed.contains(&needle), "{case}: {needle:?} in {printed}");
        }
        assert!(!out.exists(), "{case}: the build wrote {:?}", files(&out));
    }
}

#[test]
fn a_static_site_says_a_runtime_it_was_handed_has_nowhere_to_go() {
    let scratch = scratch("static-lib");
    let out = scratch.join("site");
    let printed = web("apps/pages-demo", &out, &["--render", "static"]);
    assert!(printed.contains("--lib-dir"), "{printed}");
    assert!(!carries(&out, "lumen-web.wasm"), "{:?}", files(&out));
}

#[test]
fn the_shell_answers_for_a_path_with_no_document() {
    let scratch = scratch("shell");
    let out = scratch.join("site");
    let printed = web("apps/pages-demo", &out, &[]);

    let shell = read(&out, "404.html");
    assert!(shell.contains("data-lm-contract"), "{shell}");
    // It carries the app and shows no page: the address bar picks that.
    assert!(
        !shell.contains("Welcome to the file-based pages demo."),
        "{shell}"
    );
    // A page that reads the leftover part of a path is named, because a
    // plain file server answers those paths through the shell.
    assert!(printed.contains("route.segment"), "{printed}");
    assert!(printed.contains("/user/42"), "{printed}");
}

#[test]
fn an_app_s_assets_travel_with_the_site() {
    let scratch = scratch("assets");
    let out = scratch.join("site");
    web("apps/kanban", &out, &[]);

    let files = files(&out);
    assert!(
        files.iter().any(|path| path.starts_with("assets/")),
        "no assets were copied: {files:?}"
    );
    assert!(carries(&out, "assets/icons/close.png"), "{files:?}");
    check_documents(&out, "/");
}

/// A site ships the font its stylesheet declares.
///
/// The `@font-face` block reaches `styles.css`, the file it names is copied
/// under `assets/` beside every other asset, and the block points at the
/// copy rather than at where the file sits on the machine that built it.
#[test]
fn a_site_ships_the_font_its_stylesheet_declares() {
    let scratch = scratch("font");
    let out = scratch.join("site");
    web(
        "fixtures/web-font",
        &out,
        &["--render", "static", "--no-runtime"],
    );

    let styles = read(&out, &hashed(&out, "styles.css"));
    let block = styles
        .split_once("@font-face")
        .map(|(_, rest)| rest)
        .unwrap_or_else(|| panic!("no @font-face in the stylesheet:\n{styles}"));
    assert!(block.contains(r#"font-family: "Demo""#), "{styles}");

    let font = hashed(&out, "assets/fonts/demo.woff2");
    assert!(
        block.contains(&format!("url(\"{font}\")")),
        "the block names the file the build placed, not the one the app wrote:\n{styles}"
    );
    assert_eq!(
        std::fs::read(out.join(&font)).expect("the font is copied into the site"),
        std::fs::read(repo().join("fixtures/web-font/fonts/demo.woff2")).expect("the source font"),
        "the copy is the file the app ships"
    );
    check_documents(&out, "/");
}

/// A site ships the images its backgrounds name.
///
/// A `url()` reached through a custom property and one written in a `bg`
/// attribute are both copied under `assets/`, the stylesheet points at the
/// copies, and every image background says how it is placed: once, sized by
/// its `bg-fit`, with that fit kept from reaching the children.
#[test]
fn a_site_ships_the_images_its_backgrounds_name() {
    let scratch = scratch("bg-image");
    let out = scratch.join("site");
    web(
        "fixtures/web-bg-image",
        &out,
        &["--render", "static", "--no-runtime"],
    );

    let styles = read(&out, &hashed(&out, "styles.css"));
    let hero = hashed(&out, "assets/art/hero.png");
    let badge = hashed(&out, "assets/art/badge.png");
    for (path, source) in [(&hero, "art/hero.png"), (&badge, "art/badge.png")] {
        assert_eq!(
            std::fs::read(out.join(path)).expect("the image is copied into the site"),
            std::fs::read(repo().join("fixtures/web-bg-image").join(source))
                .expect("the source image"),
        );
    }
    assert!(
        styles.contains(&format!("--art: url(\"{hero}\")")),
        "the custom property names the placed file:\n{styles}"
    );
    assert!(
        styles.contains(&format!("background: url(\"{badge}\")")),
        "the attribute's image names the placed file:\n{styles}"
    );
    for placement in [
        "background: var(--art);",
        "background-size: var(--lm-bg-size, cover);",
        "background-position: var(--lm-bg-position, center);",
        "background-repeat: no-repeat;",
        "background-origin: border-box;",
        "--lm-bg-size: contain;",
        "--lm-bg-size: auto;",
        "--lm-bg-position: 0 0;",
        "@property --lm-bg-size { syntax: \"*\"; inherits: false; }",
    ] {
        assert!(styles.contains(placement), "no `{placement}` in:\n{styles}");
    }
    check_documents(&out, "/");
}

#[test]
fn a_candela_app_ships_the_program_the_browser_runs() {
    let scratch = scratch("candela");
    let out = scratch.join("site");
    web("fixtures/candela-smoke", &out, &[]);

    let bytecode = hashed(&out, "app.cdlb");
    assert!(out.join(&bytecode).is_file(), "no bytecode was written");
    let manifest = read(&out, "lumen.web.json");
    assert!(manifest.contains(r#""engine": "candela""#), "{manifest}");
    // The name in the manifest is the file that landed on disk.
    assert!(
        manifest.contains(&format!(r#""path": "{bytecode}""#)),
        "{manifest}"
    );
    assert!(manifest.contains(r#""format": "cdlb""#), "{manifest}");
    check_documents(&out, "/");
}

/// A component written inside a `<for>` reaches the document once per row,
/// each with the value the call worked out for that row.
///
/// The build runs the app, the reconciler builds a row per record, and what
/// each call returned is written where the row's marker stands. Nothing is
/// left as an empty box, and nothing is reported: the component works.
#[test]
fn a_component_inside_a_for_is_written_into_every_row() {
    let scratch = scratch("row-components");
    let out = scratch.join("site");
    let said = web(
        "fixtures/candela-components",
        &out,
        &["--render", "static", "--prerender", "run"],
    );

    let html = read(&out, "index.html");
    assert!(html.contains("ticket Alpha!"), "{html}");
    assert!(html.contains("ticket Beta!"), "{html}");
    assert!(!html.contains("lm-fragment"), "no box is left: {html}");
    assert!(
        !said.contains("inside a `<for>`") && !said.contains("returned no markup"),
        "{said}"
    );
    check_documents(&out, "/");
}

/// With no run behind it a page shows the rows `[web.seed]` declares, and the
/// components inside them are written from the boot the build makes anyway.
#[test]
fn a_seeded_row_carries_its_component_body() {
    let scratch = scratch("row-components-seeded");
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app directory");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root>\n  <for each=\"rows\" key=\"id\">\n    <Ticket title=\"{title}\" />\n  \
         </for>\n  <script src=\"main.cdl\" />\n</root>\n",
    )
    .expect("write the markup");
    std::fs::write(
        app.join("src").join("main.cdl"),
        "import \"lumen.cdl\";\n\nfn Ticket(title: string) {\n    let shout = title + \
         \"!\";\n    return lmn!(<label class=\"ticket\" text=\"ticket $shout\"/>);\n}\n\
         \nfn main() {}\n",
    )
    .expect("write the script");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nid = \"com.lumen.tests.seed-row-components\"\n\n[script]\nengine = \
         \"candela\"\n\n[mcp]\nport = 0\n\n[[web.seed.rows]]\nid = \"a\"\ntitle = \
         \"Alpha\"\n\n[[web.seed.rows]]\nid = \"b\"\ntitle = \"Beta\"\n",
    )
    .expect("write the config");

    let out = scratch.join("site");
    let said = web(
        app.to_str().expect("a scratch path is text"),
        &out,
        &["--render", "static", "--prerender", "seeds"],
    );

    let html = read(&out, "index.html");
    // One body per declared row, each carrying what the call worked out for
    // that row rather than the argument it was written with.
    assert!(html.contains(r#"data-lm="0.0::0">ticket Alpha!"#), "{html}");
    assert!(html.contains(r#"data-lm="0.0::1">ticket Beta!"#), "{html}");
    assert!(!html.contains("lm-fragment"), "no box is left: {html}");
    assert!(!said.contains("returned no markup"), "{said}");
}

/// No rows means no bodies and no boxes: the block is emitted as the anchor
/// the runtime mounts its rows into.
#[test]
fn a_block_with_no_rows_emits_neither_body_nor_box() {
    let scratch = scratch("row-components-none");
    let out = scratch.join("site");
    web(
        "fixtures/candela-components",
        &out,
        &["--render", "static", "--prerender", "none"],
    );

    let html = read(&out, "index.html");
    assert!(!html.contains("lm-fragment"), "{html}");
    assert!(!html.contains("ticket "), "{html}");
}

#[test]
fn a_function_with_a_bare_parameter_is_named_once() {
    // A function a host calls by name with a parameter that says nothing about
    // its type is exported taking `any`, which the compiler warns about. The
    // build relays that warning on its own channel, once.
    let scratch = scratch("exports");
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app directory");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nentry = \"main.lmn\"\nid = \"lumen.test.exports\"\n\n[script]\nengine = \
         \"candela\"\n",
    )
    .expect("write lumen.toml");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root>\n  <label bind-text=\"label\" />\n  <script src=\"main.cdl\" />\n</root>\n",
    )
    .expect("write the markup");
    std::fs::write(
        app.join("src").join("main.cdl"),
        "import \"lumen.cdl\";\n\nfn calc_label(n) { return \"seen\"; }\n\nfn on_start() {\n    \
         lumen::derive(\"label\", [\"count\"], \"calc_label\");\n}\n\nfn main() {}\n",
    )
    .expect("write the script");

    let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .arg("web")
        .arg(&app)
        .arg("--out")
        .arg(scratch.join("site"))
        .arg("--lib-dir")
        .arg(runtime_dir(&scratch))
        .output()
        .expect("running lumenc web");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("lumenc web: warning: ")
            && stderr.contains("`calc_label` takes `n` with no type"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("calc_label").count(), 1, "{stderr}");
}

/// Write one app whose only component is `fn Greet` as `source` declares it,
/// and hand back the directory it sits in.
fn component_app(scratch: &Path, markup: &str, source: &str) -> PathBuf {
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app directory");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nentry = \"main.lmn\"\nid = \"lumen.test.component\"\n\n[script]\nengine = \
         \"candela\"\n",
    )
    .expect("write lumen.toml");
    std::fs::write(app.join("src").join("main.lmn"), markup).expect("write the markup");
    std::fs::write(app.join("src").join("main.cdl"), source).expect("write the script");
    app
}

/// Build `app` and hand back its exit status and what it printed.
fn build_app(app: &Path, scratch: &Path, extra: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .arg("web")
        .arg(app)
        .arg("--out")
        .arg(scratch.join("site"))
        .arg("--lib-dir")
        .arg(runtime_dir(scratch))
        .args(extra)
        .output()
        .expect("running lumenc web");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// candela raises a warning per bare parameter; the build prints one line
/// per function naming them all, and `--strict` fails on it.
#[test]
fn a_component_with_bare_parameters_is_one_warning() {
    let scratch = scratch("component-signature");
    let app = component_app(
        &scratch,
        "<root>\n  <Greet name=\"world\" />\n  <script src=\"main.cdl\" />\n</root>\n",
        "import \"lumen.cdl\";\n\nfn Greet(name, count) {\n    let who = string(name) + \
         string(count);\n    return lmn!(<label text=\"{who}\" />);\n}\n\nfn main() {}\n",
    );

    let (ok, stderr) = build_app(&app, &scratch, &[]);
    assert!(ok, "{stderr}");
    assert!(
        stderr.contains("`Greet` takes `name`, `count` with no type"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("Greet").count(), 1, "{stderr}");
    // Taking `any` is still a function the page calls, so its body is in it.
    let html = read(&scratch.join("site"), "index.html");
    assert!(!html.contains("lm-fragment"), "{html}");

    // The same gap is a failed build for anyone who asks for one.
    let (ok, stderr) = build_app(&app, &scratch, &["--strict"]);
    assert!(!ok, "--strict has a warning to fail on: {stderr}");
    assert!(stderr.contains("--strict"), "{stderr}");
}

/// A component inside a `<for>` is called once per row, and its bare
/// parameter is one warning, not one per row or per compile.
#[test]
fn a_component_inside_a_for_is_reported_once() {
    let scratch = scratch("component-row");
    let app = component_app(
        &scratch,
        "<root>\n  <for each=\"rows\" key=\"id\">\n    <Row label=\"{row.label}\" />\n  \
         </for>\n  <script src=\"main.cdl\" />\n</root>\n",
        "import \"lumen.cdl\";\n\nfn Row(label) {\n    let t = string(label);\n    return \
         lmn!(<label text=\"{t}\" />);\n}\n\nfn on_start() {\n    \
         let rows = [{\"id\": \"a\", \"label\": \"Alpha\"}];\n    \
         signal<{string: any}[]>(\"rows\").set(rows);\n}\
         \n\nfn main() {}\n",
    );

    // The rows only exist once the app has run, and the row is where the
    // build reads what the component built.
    let (ok, stderr) = build_app(&app, &scratch, &["--prerender", "run"]);
    assert!(ok, "{stderr}");
    let mentions = stderr.matches("Row").count();
    assert_eq!(mentions, 1, "{stderr}");
    assert!(
        stderr.contains("`Row` takes `label` with no type"),
        "{stderr}"
    );
    let html = read(&scratch.join("site"), "index.html");
    assert!(html.contains("Alpha"), "the row carries its body: {html}");
}

#[test]
fn a_base_path_roots_every_reference() {
    let scratch = scratch("base");
    let out = scratch.join("site");
    web("apps/pages-demo", &out, &["--base", "/docs"]);

    let index = read(&out, "index.html");
    let sheet = hashed(&out, "styles.css");
    assert!(
        index.contains(&format!(r#"href="/docs/{sheet}""#)),
        "{index}"
    );
    assert!(index.contains(r#"href="/docs/settings.html""#), "{index}");
    assert!(index.contains(r#"data-lm-base="/docs/""#), "{index}");
    check_documents(&out, "/docs/");
}

#[test]
fn a_locale_gets_a_tree_of_its_own_under_its_tag() {
    let scratch = scratch("locales");
    let out = scratch.join("site");
    web(
        "apps/pages-demo",
        &out,
        &["--locale", "en-US", "--locale", "de-DE"],
    );

    let files = files(&out);
    assert!(files.contains("index.html"), "{files:?}");
    assert!(files.contains("de-DE/index.html"), "{files:?}");
    // What the whole site shares is written once, at its root.
    let sheet = hashed(&out, "styles.css");
    assert!(!files.contains(&format!("de-DE/{sheet}")), "{files:?}");
    assert!(!files.contains("de-DE/lumen.web.json"), "{files:?}");

    let german = read(&out, "de-DE/index.html");
    assert!(german.contains(r#"<html lang="de-DE""#), "{german}");
    assert!(
        german.contains(r#"href="/de-DE/settings.html""#),
        "{german}"
    );
    assert!(german.contains(&format!(r#"href="/{sheet}""#)), "{german}");
    // Both trees fetch the one manifest, under the one marker.
    let index = read(&out, "index.html");
    let marker = |html: &str| {
        let at = html
            .find("lumen.web.json?v=")
            .expect("the manifest is fetched");
        html[at..at + "lumen.web.json?v=".len() + 16].to_string()
    };
    assert_eq!(marker(&german), marker(&index));
    check_documents(&out, "/");
}

/// The catalogue a locale reads through travels with the site, because the
/// browser resolves every key the build had nothing to write into a document:
/// a row of a list a script fills, and whatever a script's own `t()` returns.
#[test]
fn every_locale_the_site_is_emitted_in_carries_its_catalogue() {
    let scratch = scratch("catalogues");
    let out = scratch.join("site");
    web(
        "fixtures/i18n-web",
        &out,
        &["--locale", "en-US", "--locale", "de-DE"],
    );

    let manifest = read(&out, "lumen.web.json");
    for tag in ["en-US", "de-DE"] {
        let path = hashed(&out, &format!("locale/{tag}.ftl"));
        assert!(
            manifest.contains(&format!("\"{tag}\": \"{path}\"")),
            "{manifest}"
        );
    }
    // The catalogue is the source the desktop reads, not a resolved table.
    let german = read(&out, &hashed(&out, "locale/de-DE.ftl"));
    assert!(german.contains("row-label = Zeile"), "{german}");
}

/// `[app] fallback_locale` names the language a key missing from the page's
/// own catalogue is written in, and the build resolves through it exactly as
/// a desktop run does. The `en-US` catalogue beside it is never read, so it
/// does not travel with the site either.
#[test]
fn a_named_fallback_locale_writes_the_pages() {
    let scratch = scratch("fallback-locale");
    let out = scratch.join("site");
    web("fixtures/i18n-fallback", &out, &[]);

    let index = read(&out, "index.html");
    assert!(index.contains("Bonjour !"), "{index}");
    assert!(index.contains("Auf Wiedersehen!"), "{index}");
    // Only en-US carries `thanks`, and nothing consults it.
    assert!(index.contains("Danke"), "{index}");
    assert!(!index.contains("Thank you!"), "{index}");
    assert!(!index.contains("Goodbye!"), "{index}");

    let files = files(&out);
    assert!(
        !files.iter().any(|path| path.contains("en-US.ftl")),
        "{files:?}"
    );

    // The runtime that owns the page afterwards falls through the same chain:
    // the artifact records it, and the catalogue it names travels beside it.
    // The catalogues themselves are files the manifest names, so the
    // artifact the browser downloads carries none of them.
    let artifact = std::fs::read(out.join(hashed(&out, "app.lmna"))).expect("the artifact");
    let compiled = lumen_ir::artifact::read_bytes(&artifact).expect("it decodes");
    assert_eq!(compiled.i18n.fallback, ["de-DE"]);
    assert!(
        compiled.i18n.catalogues.is_empty(),
        "{:?}",
        compiled.i18n.catalogues
    );
    let manifest = read(&out, "lumen.web.json");
    let german = hashed(&out, "locale/de-DE.ftl");
    assert!(
        manifest.contains(&format!("\"de-DE\": \"{german}\"")),
        "{manifest}"
    );
}

/// Prehydration runs the app once per page and locale, so what a script
/// writes through `t()` while it starts is written into each tree in that
/// tree's language.
#[test]
fn a_prehydrated_page_carries_what_t_answered_in_its_locale() {
    let scratch = scratch("prehydrate-locales");
    let out = scratch.join("site");
    let said = web(
        "fixtures/ssr-site",
        &out,
        &["--render", "csr", "--prerender", "run"],
    );
    // The fixture sets a render policy, which nothing here renders with.
    assert!(
        said.contains("[web.ssr] says what a render may reach"),
        "{said}"
    );

    let english = read(&out, "index.html");
    assert!(english.contains("Ready to go"), "{english}");
    assert!(!english.contains("Startklar"), "{english}");
    let german = read(&out, "de-DE/index.html");
    assert!(german.contains("Startklar"), "{german}");
    assert!(!german.contains("Ready to go"), "{german}");
}

/// A static site resolved its text into its documents and loads no runtime,
/// so nothing on it would ever read a catalogue.
#[test]
fn a_static_site_ships_no_catalogue() {
    let scratch = scratch("catalogues-static");
    let out = scratch.join("site");
    web(
        "fixtures/i18n-web",
        &out,
        &[
            "--render", "static", "--locale", "en-US", "--locale", "de-DE",
        ],
    );

    let files = files(&out);
    assert!(
        !files.iter().any(|path| path.starts_with("locale/")),
        "{files:?}"
    );
    // The German document still reads in German: that was resolved as it was
    // written.
    let german = read(&out, "de-DE/index.html");
    assert!(german.contains("Hallo"), "{german}");
}

#[test]
fn two_builds_of_one_app_write_the_same_bytes() {
    let scratch = scratch("repeat");
    let first = scratch.join("first");
    let second = scratch.join("second");
    web("apps/pages-demo", &first, &[]);
    web("apps/pages-demo", &second, &[]);

    assert_eq!(files(&first), files(&second));
    for name in files(&first) {
        assert_eq!(
            std::fs::read(first.join(&name)).expect("read the first build"),
            std::fs::read(second.join(&name)).expect("read the second build"),
            "`{name}` differs between two builds of the same app"
        );
    }
}

/// The dates in the sitemap come off the sources, so they say something a
/// crawler can use: a page that has not changed keeps its date across builds,
/// and a page that has moves alone.
#[test]
fn the_sitemap_dates_each_page_from_the_sources_behind_it() {
    let scratch = scratch("sitemap-dates");
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app directory");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nentry = \"index.lmn\"\nid = \"lumen.test.sitemap\"\n\n[web]\nurl = \
         \"https://example.com\"\n",
    )
    .expect("write lumen.toml");
    std::fs::write(
        app.join("src").join("index.lmn"),
        "<root>\n  <label text=\"Home\" />\n</root>\n",
    )
    .expect("write the entry page");
    std::fs::write(
        app.join("src").join("settings.lmn"),
        "<root>\n  <label text=\"Settings\" />\n</root>\n",
    )
    .expect("write the second page");

    let stamp = |path: PathBuf, seconds: u64| {
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open the file")
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .expect("set the file's date");
    };
    let touch = |name: &str, seconds: u64| stamp(app.join("src").join(name), seconds);
    // Every page is dated at least as late as what the whole app is built
    // from, so `lumen.toml` has to be older than the pages for their own
    // dates to show.
    stamp(app.join("lumen.toml"), 1_600_000_000);
    touch("index.lmn", 1_700_000_000);
    touch("settings.lmn", 1_781_953_200);

    let dates = |root: &Path| -> Vec<(String, String)> {
        let sitemap = read(root, "sitemap.xml");
        sitemap
            .split("<url>")
            .skip(1)
            .map(|entry| {
                let field = |tag: &str| {
                    let open = format!("<{tag}>");
                    let at = entry
                        .find(&open)
                        .unwrap_or_else(|| panic!("no `{tag}` in {entry}"));
                    let rest = &entry[at + open.len()..];
                    rest[..rest.find('<').expect("a closed field")].to_string()
                };
                (field("loc"), field("lastmod"))
            })
            .collect()
    };

    let first = scratch.join("first");
    web(app.to_str().expect("a scratch path is text"), &first, &[]);
    let before = dates(&first);
    assert_eq!(
        before,
        vec![
            (
                "https://example.com/index.html".to_string(),
                "2023-11-14T22:13:20Z".to_string()
            ),
            (
                "https://example.com/settings.html".to_string(),
                "2026-06-20T11:00:00Z".to_string()
            ),
        ]
    );

    // Editing one page moves that page's date and leaves the other alone.
    touch("index.lmn", 1_790_000_000);
    let second = scratch.join("second");
    web(app.to_str().expect("a scratch path is text"), &second, &[]);
    let after = dates(&second);
    assert_eq!(after[0].1, "2026-09-21T14:13:20Z");
    assert_eq!(after[1], before[1]);
}

/// A name is only worth anything if it is the name of the bytes under it: a
/// stylesheet the build hashed and a stylesheet the emitter wrote have to be
/// the same file.
#[test]
fn every_hashed_name_is_the_hash_of_the_file_it_names() {
    let scratch = scratch("hash-names");
    let out = scratch.join("site");
    web("apps/kanban", &out, &[]);

    let mut checked = 0;
    for path in files(&out) {
        let Some(name) = unhashed(&path) else {
            continue;
        };
        let bytes = std::fs::read(out.join(&path)).expect("read the file");
        assert_eq!(
            lumen_web::content_name(&name, &bytes),
            path,
            "`{path}` is not named after what is in it"
        );
        checked += 1;
    }
    // The stylesheet, the artifact, the runtime pair and an asset.
    assert!(
        checked >= 5,
        "only {checked} files carried a name of their own"
    );
}

/// A build that changes one file changes that file's name and no other, which
/// is what lets a host keep the rest.
#[test]
fn a_changed_style_renames_the_stylesheet_and_leaves_the_rest_alone() {
    let scratch = scratch("rename");
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app directory");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nentry = \"main.lmn\"\nid = \"lumen.test.rename\"\n",
    )
    .expect("write lumen.toml");
    let markup = |color: &str| format!("<root>\n  <label text=\"hi\" bg=\"{color}\" />\n</root>\n");
    std::fs::write(app.join("src").join("main.lmn"), markup("#101014")).expect("write the markup");

    let before = scratch.join("before");
    web(app.to_str().expect("a path"), &before, &[]);
    let sheet = hashed(&before, "styles.css");
    let wasm = hashed(&before, "lumen-web.wasm");

    std::fs::write(app.join("src").join("main.lmn"), markup("#202024")).expect("restyle the app");
    let after = scratch.join("after");
    web(app.to_str().expect("a path"), &after, &[]);

    assert_ne!(sheet, hashed(&after, "styles.css"));
    // The runtime did not change, so neither did what a visitor fetches it as.
    assert_eq!(wasm, hashed(&after, "lumen-web.wasm"));
    // And the document that has to find the new one does.
    let index = read(&after, "index.html");
    assert!(
        index.contains(&format!(r#"href="/{}""#, hashed(&after, "styles.css"))),
        "{index}"
    );
    // A stale manifest would name files this build did not write, so the URL
    // the pages fetch it from moves with it.
    assert_ne!(
        read(&before, "index.html")
            .split("lumen.web.json?v=")
            .nth(1)
            .map(|rest| rest[..16].to_string()),
        index
            .split("lumen.web.json?v=")
            .nth(1)
            .map(|rest| rest[..16].to_string()),
    );
}

/// `lumenc web --serve` on `app`, with `extra` flags, until it says where it
/// listens.
fn serving(app: &str, scratch: &Path, extra: &[&str]) -> (Served, std::net::SocketAddr) {
    let mut child = Served(
        Command::new(env!("CARGO_BIN_EXE_lumenc"))
            .arg("web")
            .arg(repo().join(app))
            .arg("--out")
            .arg(scratch.join("site"))
            .arg("--lib-dir")
            .arg(runtime_dir(scratch))
            .args(["--serve", "--port", "0"])
            .args(extra)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("running lumenc web --serve"),
    );
    match serving_at(&mut child) {
        Some(address) => (child, address),
        None => {
            stop(child);
            panic!("the server never said where it was listening");
        }
    }
}

#[test]
fn the_served_site_is_what_a_browser_needs() {
    let scratch = scratch("serve");
    let (child, address) = serving("apps/pages-demo", &scratch, &[]);
    let out = scratch.join("site");

    let root = request(address, "/");
    // The one that breaks silently: a browser refuses to instantiate a
    // streamed module served as anything else. The name comes from the
    // manifest, which is where the runtime reads it.
    let wasm = request(address, &format!("/{}", hashed(&out, "lumen-web.wasm")));
    // A deep path has no file, so it is answered by the shell, with the
    // status a static host would send.
    let deep = request(address, "/user/42");
    stop(child);

    assert!(root.starts_with("HTTP/1.1 200 "), "{root}");
    assert!(root.contains("Content-Type: text/html"), "{root}");
    assert!(root.contains("<!doctype html>"), "{root}");
    assert!(wasm.starts_with("HTTP/1.1 200 "), "{wasm}");
    assert!(wasm.contains("Content-Type: application/wasm"), "{wasm}");
    assert!(deep.starts_with("HTTP/1.1 404 "), "{deep}");
    assert!(deep.contains("Content-Type: text/html"), "{deep}");
    assert!(deep.contains("data-lm-contract"), "{deep}");
}

#[test]
fn a_served_site_of_files_answers_under_its_base_path() {
    let scratch = scratch("serve-base");
    let (child, address) = serving(
        "apps/pages-demo",
        &scratch,
        &["--render", "static", "--base", "/docs"],
    );
    let under = request(address, "/docs/settings.html");
    let outside = request(address, "/settings.html");
    stop(child);

    assert!(under.starts_with("HTTP/1.1 200 "), "{under}");
    assert!(under.contains(r#"data-lm-page="settings""#), "{under}");
    assert!(outside.starts_with("HTTP/1.1 404 "), "{outside}");
}

/// A stop lumenc is sent reaches the server, which finishes and exits, and
/// lumenc exits the way the server did.
#[cfg(unix)]
#[test]
fn a_sigterm_to_lumenc_stops_the_server_it_started() {
    let scratch = scratch("serve-sigterm");
    let (mut child, address) = serving("apps/pages-demo", &scratch, &[]);
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("run kill");
    assert!(status.success());
    let exit = wait_for(&mut child, std::time::Duration::from_secs(30));
    assert_eq!(exit.and_then(|exit| exit.code()), Some(0), "{exit:?}");
    assert!(
        TcpStream::connect(address).is_err(),
        "the server still answers after lumenc exited"
    );
}

/// A lumenc that is killed outright takes the server with it.
#[cfg(unix)]
#[test]
fn a_killed_lumenc_leaves_no_server_behind() {
    let scratch = scratch("serve-sigkill");
    let (mut child, address) = serving("apps/pages-demo", &scratch, &["--render", "ssr"]);
    // lumenc alone: the guard would take the server down itself.
    let _ = child.kill();
    let _ = child.wait();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while TcpStream::connect(address).is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "the server still answers on {address} after lumenc was killed"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A case that panics while it serves takes lumenc and its server down as it
/// unwinds, so nothing outlives the test still listening or holding what the
/// test process had open.
#[cfg(unix)]
#[test]
fn a_case_that_panics_while_serving_leaves_nothing_running() {
    let scratch = scratch("serve-panic");
    let (child, address) = serving("apps/pages-demo", &scratch, &[]);
    let lumenc = child.id();
    let servers = children(lumenc);
    assert!(
        !servers.is_empty(),
        "lumenc {lumenc} is serving on {address} with no server process of its own"
    );
    let failed = std::thread::spawn(move || {
        let _served = child;
        panic!("a failed assertion while the server runs");
    })
    .join();
    assert!(failed.is_err(), "the case was meant to panic");

    for pid in std::iter::once(lumenc).chain(servers) {
        assert!(
            !alive(pid),
            "process {pid} outlived the case that started it"
        );
    }
    assert!(
        TcpStream::connect(address).is_err(),
        "the server still answers on {address} after the case ended"
    );
}

/// Wait for `child` to exit, for up to `within`.
#[cfg(unix)]
fn wait_for(
    child: &mut std::process::Child,
    within: std::time::Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + within;
    while std::time::Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// One GET, start to finish.
fn request(address: std::net::SocketAddr, path: &str) -> String {
    asking(address, path, "")
}

/// A `GET`, with `extra` written in as further header lines.
fn asking(address: std::net::SocketAddr, path: &str, extra: &str) -> String {
    let mut stream = TcpStream::connect(address).expect("connect to the server");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\n{extra}Connection: close\r\n\r\n"
    )
    .expect("send the request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .expect("read the response");
    String::from_utf8_lossy(&response).into_owned()
}

#[test]
fn the_command_says_what_it_cannot_do() {
    let out = scratch("usage");
    for (args, expected) in [
        (vec!["web"], "missing <app_dir>"),
        (vec!["web", "--frobnicate"], "unknown flag"),
        // Rendering per request is a value of --render, and the flag it was
        // once asked for separately is gone rather than kept beside it.
        (vec!["web", "--ssr"], "unknown flag"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
            .args(&args)
            .output()
            .expect("running lumenc web");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
    }

    // A mode the build does not have is named back rather than swapped for
    // one it does.
    let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .args(["web"])
        .arg(repo().join("apps/pages-demo"))
        .arg("--out")
        .arg(out.join("site"))
        .args(["--prerender", "sometimes"])
        .output()
        .expect("running lumenc web");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown --prerender mode `sometimes`"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_list_named_in_the_config_is_in_the_document() {
    let scratch = scratch("seed-rows");
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app directory");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root>\n  <for each=\"todos\" key=\"id\">\n    <label class=\"todo\" \
         text=\"{row.title}\" />\n  </for>\n</root>\n",
    )
    .expect("write the markup");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nid = \"com.lumen.tests.seed-rows\"\n\n[[web.seed.todos]]\ntitle = \"write it \
         down\"\n\n[[web.seed.todos]]\ntitle = \"do it\"\n",
    )
    .expect("write the config");

    let out = scratch.join("site");
    web(app.to_str().expect("a scratch path is text"), &out, &[]);

    let index = read(&out, "index.html");
    check_documents(&out, "/");
    assert!(
        index.contains("write it down") && index.contains("do it"),
        "the rows the config names are in the page: {index}"
    );
    assert!(
        index.contains(r#"data-lm="0.0::0""#) && index.contains(r#"data-lm="0.0::1""#),
        "each row carries the path the runtime looks it up by: {index}"
    );
    // The runtime starts from the same list the document shows, so the rows
    // are adopted rather than built a second time.
    assert!(
        index.contains(r#""todos":[{"title":"write it down"}"#),
        "{index}"
    );
}

/// An app whose list and whose branch come from its own script, so nothing in
/// the page can be traced back to a declared value.
fn app_that_publishes_on_start(scratch: &Path) -> PathBuf {
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app directory");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root>\n  <if signal=\"loaded\">\n    <label class=\"banner\" text=\"ready\" />\n  \
         </if>\n  <for each=\"todos\" key=\"id\">\n    <label class=\"todo\" \
         text=\"{row.title}\" />\n  </for>\n  <script src=\"main.cdl\" />\n</root>\n",
    )
    .expect("write the markup");
    std::fs::write(
        app.join("src").join("main.cdl"),
        "import \"lumen.cdl\";\n\nfn main() {}\n\nfn on_start() {\n    \
         signal<string>(\"loaded\").set(\"true\");\n    let todos = \
         [\n        {\"id\": \"1\", \"title\": \"written by the app\"},\n        {\"id\": \"2\", \
         \"title\": \"and so was this\"}\n    ];\n    signal<{string: any}[]>(\"todos\").set(todos);\n}\n",
    )
    .expect("write the script");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nid = \"com.lumen.tests.prehydrate\"\n\n[script]\nengine = \
         \"candela\"\n\n[mcp]\nport = 0\n",
    )
    .expect("write the config");
    app
}

#[test]
fn the_state_the_app_settles_into_is_in_the_page() {
    let scratch = scratch("prerender-run");
    let app = app_that_publishes_on_start(&scratch);
    let out = scratch.join("site");
    let report = web(
        app.to_str().expect("a scratch path is text"),
        &out,
        &["--prerender", "run", "--render", "static"],
    );

    let index = read(&out, "index.html");
    check_documents(&out, "/");
    assert!(
        index.contains("written by the app") && index.contains("and so was this"),
        "the list the script published is in the page: {index}"
    );
    assert!(
        index.contains(">ready<"),
        "the branch the script opened is taken: {index}"
    );
    // A static site carries no runtime and so no seed block, and the pages
    // still hold everything the run produced.
    assert!(!index.contains("lm-seed"), "{index}");
    // An app that publishes on start reaches its answer, and reaches the same
    // one twice.
    assert!(
        !report.contains("still changing") && !report.contains("settled differently"),
        "{report}"
    );
}

#[test]
fn a_page_written_from_a_run_carries_the_state_the_runtime_adopts() {
    let scratch = scratch("prerender-run-csr");
    let app = app_that_publishes_on_start(&scratch);
    let out = scratch.join("site");
    web(
        app.to_str().expect("a scratch path is text"),
        &out,
        &["--prerender", "run"],
    );

    let index = read(&out, "index.html");
    assert!(
        index.contains(r#""todos":[{"id":"1","title":"written by the app"}"#),
        "the runtime starts from the list the document shows: {index}"
    );
    assert!(
        index.contains(r#""loaded":{"t":"str","v":"true"}"#),
        "{index}"
    );
}

#[test]
fn an_address_a_run_will_not_ask_for_is_reported() {
    let scratch = scratch("prerender-run-fetch");
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app directory");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root>\n  <label bind-text=\"status\" text=\"\" />\n  <script src=\"main.cdl\" \
         />\n</root>\n",
    )
    .expect("write the markup");
    std::fs::write(
        app.join("src").join("main.cdl"),
        "import \"lumen.cdl\";\n\nfn main() {}\n\nfn on_start() {\n    \
         lumen::fetch(\"https://example.invalid/items.json\", \"items\");\n}\n",
    )
    .expect("write the script");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nid = \"com.lumen.tests.prehydrate-fetch\"\n\n[script]\nengine = \
         \"candela\"\n\n[mcp]\nport = 0\n",
    )
    .expect("write the config");

    let out = scratch.join("site");
    let report = web(
        app.to_str().expect("a scratch path is text"),
        &out,
        &["--prerender", "run"],
    );
    assert!(
        report.contains("https://example.invalid/items.json"),
        "the build says which address went unanswered: {report}"
    );
}

#[test]
fn a_served_render_answers_every_link_a_document_carries() {
    let scratch = scratch("serve-ssr-links");
    // The same app written out as documents, which is where the addresses a
    // link in the site produces come from. A rendered site writes none of
    // them, and the two are the same pages either way.
    let built = scratch.join("built");
    web("apps/pages-demo", &built, &["--render", "static"]);

    let out = scratch.join("site");
    let mut child = Served(
        Command::new(env!("CARGO_BIN_EXE_lumenc"))
            .arg("web")
            .arg(repo().join("apps/pages-demo"))
            .arg("--out")
            .arg(&out)
            .arg("--lib-dir")
            .arg(runtime_dir(&scratch))
            .args(["--render", "ssr", "--serve", "--port", "0"])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("running lumenc web --render ssr"),
    );
    let address = match serving_at(&mut child) {
        Some(address) => address,
        None => {
            stop(child);
            panic!("the server never said where it was listening");
        }
    };

    // Every document a build of the app writes, which is every URL a link in
    // the site points at. What each one is expected to answer with comes from
    // the file itself, so a page added to the app is walked here without this
    // test being told about it.
    let mut asked: Vec<(String, String)> = documents(&built)
        .into_iter()
        .filter(|name| name != "404.html")
        .map(|name| {
            let document = read(&built, &name);
            let page = page_of(&document)
                .unwrap_or_else(|| panic!("the built `{name}` says which page it is"));
            (format!("/{name}"), page)
        })
        .collect();
    assert!(
        asked.len() > 1,
        "the app under test has more than one page: {asked:?}"
    );

    // The addresses beside the documents: the site root, a page named the way
    // its author wrote it, a path deeper than a page, and a document carrying
    // a query string or a fragment. All of them name a page.
    let entry_page = page_of(&read(&built, "index.html")).expect("the entry document names a page");
    let settings =
        page_of(&read(&built, "settings.html")).expect("the settings document names one");
    let user = page_of(&read(&built, "user.html")).expect("the user document names one");
    asked.push(("/".to_string(), entry_page));
    asked.push(("/settings".to_string(), settings.clone()));
    asked.push(("/settings.html?from=nav".to_string(), settings.clone()));
    asked.push(("/settings.html#top".to_string(), settings));
    asked.push(("/user/42".to_string(), user));

    let answers: Vec<(String, String, String)> = asked
        .into_iter()
        .map(|(path, page)| {
            let answer = request(address, &path);
            (path, page, answer)
        })
        .collect();
    stop(child);

    for (path, page, answer) in answers {
        assert!(answer.starts_with("HTTP/1.1 200 "), "{path}: {answer}");
        assert_eq!(
            page_of(&answer).as_deref(),
            Some(page.as_str()),
            "{path} was answered with another page: {answer}"
        );
    }
}

/// The page a document says it is, read off the `data-lm-page` attribute the
/// emitter writes on `<html>`.
fn page_of(document: &str) -> Option<String> {
    document
        .split_once("data-lm-page=\"")
        .and_then(|(_, rest)| rest.split('"').next())
        .map(str::to_string)
}

#[test]
fn a_served_render_answers_a_path_no_document_stands_for() {
    let scratch = scratch("serve-ssr");
    let out = scratch.join("site");
    let mut child = Served(
        Command::new(env!("CARGO_BIN_EXE_lumenc"))
            .arg("web")
            .arg(repo().join("apps/pages-demo"))
            .arg("--out")
            .arg(&out)
            .arg("--lib-dir")
            .arg(runtime_dir(&scratch))
            .args(["--render", "ssr", "--serve", "--port", "0"])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("running lumenc web --render ssr"),
    );
    let address = match serving_at(&mut child) {
        Some(address) => address,
        None => {
            stop(child);
            panic!("the server never said where it was listening");
        }
    };

    // A path deeper than a page, which a file server has nothing for and a
    // render answers with the page it resolves to.
    let deep = request(address, "/user/42");
    stop(child);

    assert!(deep.starts_with("HTTP/1.1 200 "), "{deep}");
    assert!(deep.contains(r#"data-lm-page="user""#), "{deep}");
    // Nothing on disk could have answered it: the pages are the render's, and
    // the directory holds what a render needs beside them.
    assert!(
        documents(&out).is_empty(),
        "a rendered site wrote documents: {:?}",
        documents(&out)
    );
}

#[test]
fn a_rendered_site_answers_in_the_locale_the_request_asks_for() {
    let scratch = scratch("serve-ssr-locales");
    let out = scratch.join("site");
    let mut child = Served(
        Command::new(env!("CARGO_BIN_EXE_lumenc"))
            .arg("web")
            .arg(repo().join("apps/pages-demo"))
            .arg("--out")
            .arg(&out)
            .arg("--lib-dir")
            .arg(runtime_dir(&scratch))
            .args(["--locale", "en-US", "--locale", "de-DE"])
            .args(["--render", "ssr", "--serve", "--port", "0"])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("running lumenc web --render ssr"),
    );
    let address = match serving_at(&mut child) {
        Some(address) => address,
        None => {
            stop(child);
            panic!("the server never said where it was listening");
        }
    };

    let negotiated = asking(address, "/", "Accept-Language: de-DE,de;q=0.9,en;q=0.5\r\n");
    // The address the site's own `hreflang` links point at.
    let prefixed = request(address, "/de-DE/settings.html");
    let english = asking(address, "/", "Accept-Language: fr-FR\r\n");
    stop(child);

    for answer in [&negotiated, &prefixed] {
        assert!(answer.contains(r#"<html lang="de-DE""#), "{answer}");
        assert!(answer.contains("Content-Language: de-DE"), "{answer}");
        assert!(answer.contains("Vary: Accept-Language"), "{answer}");
    }
    assert!(english.contains(r#"<html lang="en-US""#), "{english}");
    assert!(english.contains("Content-Language: en-US"), "{english}");
    // Every locale is rendered, so the build wrote no tree for any of them.
    assert!(
        documents(&out).is_empty(),
        "a rendered site wrote documents: {:?}",
        documents(&out)
    );
}

#[test]
fn a_rendered_site_is_the_files_a_render_needs_and_no_documents() {
    let scratch = scratch("ssr-files");
    let out = scratch.join("site");
    let printed = web("apps/pages-demo", &out, &["--render", "ssr"]);
    // A build that renders nothing itself says how the pages are reached.
    assert!(printed.contains("--serve"), "{printed}");
    assert!(printed.contains("lumen-ssr"), "{printed}");

    let files = files(&out);
    assert!(files.contains("lumen.web.json"), "{files:?}");
    // And what a server needs beyond the app, under a name of its own.
    assert!(files.contains("lumen.site.json"), "{files:?}");
    for expected in ["styles.css", "app.lmna", "lumen-web.wasm", "lumen-web.js"] {
        assert!(carries(&out, expected), "no `{expected}` in {files:?}");
    }
    // Nothing here is a document, so the build says which file a server
    // renders from.
    assert!(printed.contains(&hashed(&out, "app.lmna")), "{printed}");
    assert!(
        documents(&out).is_empty(),
        "a rendered site wrote documents: {:?}",
        documents(&out)
    );
}

/// A process has one renderer, so the cases that start one take it in turn.
static ONE_RENDERER: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Every `href` and `src` a document names on its own site, without the query
/// a cache-busting reference carries.
fn local_references(html: &str) -> Vec<String> {
    let mut found = Vec::new();
    for attr in ["href=\"", "src=\""] {
        let mut rest = html;
        while let Some(at) = rest.find(attr) {
            rest = &rest[at + attr.len()..];
            let end = rest.find('"').unwrap_or(rest.len());
            let value = &rest[..end];
            if value.starts_with('/') && !value.starts_with("//") {
                found.push(value.split('?').next().unwrap_or(value).to_string());
            }
        }
    }
    found
}

/// A server that has only what the build wrote renders the site the build
/// knew: the spec file names the hashed files, the address, the page titles,
/// the image sizes, the locales and their catalogues, the declared state and
/// the app's own policy.
#[test]
fn an_embedder_renders_a_site_from_the_files_the_build_wrote() {
    use std::sync::Arc;

    use lumen_ssr::{RenderOptions, Renderer, SERVER_SPEC_FILE, ServerSpec, SsrRequest, SsrSite};

    let _turn = ONE_RENDERER.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = scratch("ssr-spec");
    let out = scratch.join("site");
    let said = web("fixtures/ssr-site", &out, &[]);
    assert!(!said.contains("[web.ssr] says"), "{said}");

    let spec = ServerSpec::from_json(read(&out, SERVER_SPEC_FILE).as_bytes())
        .expect("the build wrote a spec this build reads");
    assert_eq!(spec.locales, ["en-US", "de-DE"]);
    // The app names no fallback locale, and the spec says so the way the
    // compiled app does: the default chain is the reader's to take.
    assert!(spec.fallback.is_empty(), "{:?}", spec.fallback);
    assert_eq!(spec.policy.allow_hosts, ["api.example.com"]);
    let artifact = std::fs::read(out.join(&spec.web.artifact)).expect("the artifact it names");
    let catalogues: Vec<(String, String)> = spec
        .web
        .catalogues
        .iter()
        .map(|(tag, path)| (tag.clone(), read(&out, path)))
        .collect();
    assert_eq!(catalogues.len(), 2, "{:?}", spec.web.catalogues);
    let site = SsrSite::from_build(&artifact, &spec, catalogues).expect("the site loads");

    // The app's policy reaches the options a server renders with.
    let options = RenderOptions::default().with_policy(site.policy());
    assert!(options.fetch.hosts.contains("api.example.com"));
    assert!(options.headers.allows("authorization"));

    let renderer = Renderer::start(Arc::new(site), options).expect("nothing else renders here");
    let english = renderer
        .render(SsrRequest::get("/"))
        .expect("the document is written")
        .body;
    let german = renderer
        .render(SsrRequest::get("/de-DE/"))
        .expect("the document is written")
        .body;
    drop(renderer);

    // Every file a document points at is one the build wrote.
    for (name, html) in [("/", &english), ("/de-DE/", &german)] {
        let references = local_references(html);
        assert!(
            references.iter().any(|path| path.contains("styles.")),
            "{name}: {references:?}"
        );
        for path in references {
            assert!(
                out.join(path.trim_start_matches('/')).is_file(),
                "{name} points at `{path}`, which the build did not write"
            );
        }
    }
    assert!(english.contains(&spec.web.css), "{english}");

    // The address, the title and the image size are the build's.
    assert!(
        english.contains(r#"<link rel="canonical" href="https://example.com/index.html">"#),
        "{english}"
    );
    assert!(english.contains("<title>Welcome</title>"), "{english}");
    assert!(english.contains(r#"width="256""#), "{english}");
    // The declared state is the build's too.
    assert!(english.contains("declared"), "{english}");

    // And the German tree reads in German, markup and script alike.
    assert!(
        english.contains("Hello") && english.contains("Ready to go"),
        "{english}"
    );
    assert!(german.contains(r#"lang="de-DE""#), "{german}");
    assert!(
        german.contains("Hallo") && german.contains("Startklar"),
        "{german}"
    );
    assert!(
        german.contains(r#"<link rel="canonical" href="https://example.com/de-DE/index.html">"#),
        "{german}"
    );
}

/// A site whose pages load no runtime writes no catalogue beside them, and a
/// server renders every language from what the compiled app carries.
#[test]
fn a_rendered_site_with_no_runtime_renders_its_locales_from_the_artifact() {
    use std::sync::Arc;

    use lumen_ssr::{RenderOptions, Renderer, SERVER_SPEC_FILE, ServerSpec, SsrRequest, SsrSite};

    let _turn = ONE_RENDERER.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = scratch("ssr-artifact-catalogues");
    let out = scratch.join("site");
    web("fixtures/ssr-site", &out, &["--no-runtime"]);

    let files = files(&out);
    assert!(
        !files.iter().any(|path| path.starts_with("locale/")),
        "{files:?}"
    );
    let spec = ServerSpec::from_json(read(&out, SERVER_SPEC_FILE).as_bytes())
        .expect("the build wrote a spec");
    assert!(spec.web.catalogues.is_empty(), "{:?}", spec.web.catalogues);
    let artifact = std::fs::read(out.join(&spec.web.artifact)).expect("the artifact it names");
    let site = SsrSite::from_build(&artifact, &spec, Vec::new()).expect("the site loads");
    assert_eq!(site.locales(), ["en-US", "de-DE"]);

    let renderer =
        Renderer::start(Arc::new(site), RenderOptions::default()).expect("nothing else renders");
    let german = renderer
        .render(SsrRequest::get("/de-DE/"))
        .expect("the document is written")
        .body;
    drop(renderer);
    assert!(
        german.contains("Hallo") && german.contains("Startklar"),
        "{german}"
    );
}

/// The catalogues and the fallback chain an app names are in what it
/// compiles to.
#[test]
fn a_compiled_app_carries_its_catalogues_and_its_fallback() {
    let compiled =
        lumenc::compile_app(&repo().join("fixtures/i18n-fallback")).expect("the fixture compiles");
    let tags: Vec<&str> = compiled
        .i18n
        .catalogues
        .iter()
        .map(|(tag, _)| tag.as_str())
        .collect();
    assert_eq!(tags, ["de-DE", "en-US", "fr-FR"]);
    assert_eq!(compiled.i18n.fallback, ["de-DE"]);
}

#[test]
fn a_rendered_site_can_be_asked_for_pages_with_nothing_to_run_them() {
    let scratch = scratch("ssr-no-runtime");
    let out = scratch.join("site");
    let printed = web(
        "apps/pages-demo",
        &out,
        &["--render", "ssr", "--no-runtime"],
    );
    // The runtime the helper handed it has nowhere to go, and the build says
    // so rather than copying it in for nobody.
    assert!(printed.contains("--lib-dir"), "{printed}");

    let files = files(&out);
    // What the server renders from stays; what only a browser would load goes.
    assert!(carries(&out, "styles.css"), "{files:?}");
    assert!(carries(&out, "app.lmna"), "{files:?}");
    assert!(files.contains("lumen.site.json"), "{files:?}");
    assert!(!files.contains("lumen.web.json"), "{files:?}");
    for absent in ["lumen-web.wasm", "lumen-web.js", "app.cdlb"] {
        assert!(!carries(&out, absent), "`{absent}` in {files:?}");
    }
    assert!(
        documents(&out).is_empty(),
        "a rendered site wrote documents: {:?}",
        documents(&out)
    );
}

#[test]
fn a_rendered_page_with_no_runtime_carries_nothing_to_run() {
    let scratch = scratch("serve-ssr-no-runtime");
    let out = scratch.join("site");
    let mut child = Served(
        Command::new(env!("CARGO_BIN_EXE_lumenc"))
            .arg("web")
            .arg(repo().join("apps/pages-demo"))
            .arg("--out")
            .arg(&out)
            .args(["--render", "ssr", "--no-runtime", "--serve", "--port", "0"])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("running lumenc web --render ssr --no-runtime"),
    );
    let address = match serving_at(&mut child) {
        Some(address) => address,
        None => {
            stop(child);
            panic!("the server never said where it was listening");
        }
    };
    let page = request(address, "/settings.html");
    stop(child);

    assert!(page.starts_with("HTTP/1.1 200 "), "{page}");
    // The page is the app's, rendered for this request.
    assert!(page.contains(r#"data-lm-page="settings""#), "{page}");
    // And there is nothing in it to take it over.
    assert!(!page.contains("<script"), "{page}");
    assert!(!page.contains("lumen-web"), "{page}");
}

#[test]
fn a_runtime_setting_that_contradicts_the_render_mode_is_refused() {
    // Each mode that answers the runtime question itself, and the setting
    // that says the opposite. The message names the mode that means it.
    for (mode, flag, named) in [
        ("static", "--runtime", "csr"),
        ("csr", "--no-runtime", "static"),
    ] {
        let out = scratch(&format!("runtime-{mode}"));
        let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
            .args(["web"])
            .arg(repo().join("apps/pages-demo"))
            .arg("--out")
            .arg(out.join("site"))
            .args(["--render", mode, flag])
            .output()
            .expect("running lumenc web");
        assert!(
            !output.status.success(),
            "`--render {mode} {flag}` was built"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(&format!("render `{mode}`")), "{stderr}");
        assert!(stderr.contains(&format!("render `{named}`")), "{stderr}");
    }
}

#[test]
fn a_runtime_setting_the_render_mode_agrees_with_is_taken() {
    let scratch = scratch("runtime-agrees");
    let out = scratch.join("site");
    // `static` already means no runtime, so saying it again changes nothing.
    web(
        "apps/pages-demo",
        &out,
        &["--render", "static", "--no-runtime"],
    );
    let files = files(&out);
    assert!(files.contains("index.html"), "{files:?}");
    assert!(!carries(&out, "lumen-web.wasm"), "{files:?}");
}

#[test]
fn a_page_comes_from_a_run_or_from_the_request_and_not_from_both() {
    let out = scratch("ssr-prerender-run");
    let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .args(["web"])
        .arg(repo().join("apps/pages-demo"))
        .arg("--out")
        .arg(out.join("site"))
        .args(["--render", "ssr", "--prerender", "run"])
        .output()
        .expect("running lumenc web");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("render `ssr`"), "{stderr}");
    assert!(stderr.contains("prerender `run`"), "{stderr}");
}

/// A `lumenc web --serve` a test started. Dropping it kills the
/// `lumen-server` lumenc started and lumenc itself, and waits for both, so a
/// test that panics between starting the server and stopping it (a refused
/// connection, a failed assertion) leaves nothing running and nothing holding
/// what the test process had open.
///
/// The server is killed here rather than left to notice lumenc is gone: it
/// drains when its parent exits, and a drain still holds the port and every
/// descriptor it inherited after the test has moved on.
struct Served(std::process::Child);

impl std::ops::Deref for Served {
    type Target = std::process::Child;
    fn deref(&self) -> &std::process::Child {
        &self.0
    }
}

impl std::ops::DerefMut for Served {
    fn deref_mut(&mut self) -> &mut std::process::Child {
        &mut self.0
    }
}

impl Drop for Served {
    #[cfg(unix)]
    fn drop(&mut self) {
        let lumenc = self.0.id();
        // Stopped first, so lumenc starts no server between the look for one
        // and its own end. A lumenc that has exited already is sent nothing.
        let running = matches!(self.0.try_wait(), Ok(None));
        if running {
            signal("STOP", &[lumenc]);
        }
        let servers = if running {
            children(lumenc)
        } else {
            Vec::new()
        };
        signal("KILL", &servers);
        let _ = self.0.kill();
        let _ = self.0.wait();
        // The servers were lumenc's, so whatever adopts them reaps them; this
        // waits until it has, which is when the last of them is gone.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while servers.iter().any(|&pid| alive(pid)) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// `taskkill /T` ends lumenc and every process it started.
    #[cfg(windows)]
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &self.0.id().to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The processes `parent` started that are still running.
#[cfg(unix)]
fn children(parent: u32) -> Vec<u32> {
    Command::new("pgrep")
        .args(["-P", &parent.to_string()])
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .filter_map(|pid| pid.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Send `signal` (a name `kill` takes, such as `KILL`) to each of `pids`.
#[cfg(unix)]
fn signal(signal: &str, pids: &[u32]) {
    if pids.is_empty() {
        return;
    }
    let _ = Command::new("kill")
        .arg(format!("-{signal}"))
        .args(pids.iter().map(u32::to_string))
        .stderr(std::process::Stdio::null())
        .status();
}

/// Whether `pid` still names a process. One that has exited and is waiting
/// to be reaped still counts.
#[cfg(unix)]
fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Stop a server a test started.
fn stop(child: Served) {
    drop(child);
}

/// Read the server's log on a thread of its own, and hand back the address it
/// says it is listening on.
///
/// The reader keeps reading for as long as the server runs, rather than
/// stopping at the line this wants. A pipe nobody reads fills up, and a pipe
/// whose reader has gone is broken for the writer; neither belongs between a
/// test and the process it is asking for pages.
fn serving_at(child: &mut std::process::Child) -> Option<std::net::SocketAddr> {
    // `--serve` runs the lumen-server beside lumenc, which a build of this
    // package alone does not produce.
    let server = Path::new(env!("CARGO_BIN_EXE_lumenc"))
        .with_file_name(format!("lumen-server{}", std::env::consts::EXE_SUFFIX));
    assert!(
        server.is_file(),
        "no {} beside lumenc; `cargo build -p lumen-server` builds it, and a workspace test run \
         builds it too",
        server.display()
    );
    let stderr = child.stderr.take()?;
    let (found, address) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if let Some(url) = line.split(" at http://").nth(1) {
                let address: String = url
                    .chars()
                    .take_while(|c| !c.is_whitespace() && *c != '/' && *c != ',')
                    .collect();
                let _ = found.send(address);
            }
        }
    });
    address
        .recv_timeout(std::time::Duration::from_secs(120))
        .ok()?
        .parse()
        .ok()
}

/// What a run wrote onto a node is state too, and none of it is in the signal
/// stores: `set_root_class` and `set_class` write onto elements, and a node
/// handle's `set_style` writes onto one. A page written from the stores alone
/// would carry none of them.
#[test]
fn what_the_app_wrote_onto_a_node_is_in_the_page() {
    let scratch = scratch("prerender-run-nodes");
    let out = scratch.join("site");
    web(
        "fixtures/web-prerender-nodes",
        &out,
        &["--prerender", "run"],
    );

    let index = read(&out, "index.html");
    check_documents(&out, "/");
    assert!(
        index.contains(r#"<div class="lm-root theme-dark""#),
        "the root wears the class the script set: {index}"
    );
    assert!(
        index.contains(r#"<span class="lm-label lit""#),
        "the labelled element wears its own: {index}"
    );
    assert!(
        index.contains(r#"style="bg: #ff0000;""#),
        "the inline style a node handle set is on the page: {index}"
    );
    // The seed says the same, so the runtime adopts what the page shows
    // instead of writing the markup's own class list back over it.
    assert!(
        index.contains(
            r##""nodes":{"0":{"classes":["theme-dark"]},"0.0":{"classes":["lit"],"style":[["bg","#ff0000"]]}}"##
        ),
        "{index}"
    );
}

/// The same app with nothing run for it writes the document it always did. A
/// page carries the difference between what the app wrote and what its markup
/// says, so a page with no run behind it carries no node seed at all.
#[test]
fn a_page_no_run_wrote_carries_no_node_seed() {
    let scratch = scratch("prerender-seeds-nodes");
    let out = scratch.join("site");
    web(
        "fixtures/web-prerender-nodes",
        &out,
        &["--prerender", "seeds"],
    );

    let index = read(&out, "index.html");
    assert!(index.contains(r#"<div class="lm-root""#), "{index}");
    assert!(
        !index.contains("theme-dark") && !index.contains("\"nodes\""),
        "{index}"
    );
}
