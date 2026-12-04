# Rust apps

The `lumenui` crate writes a Lumen app's code in Rust. The app is described by
`lumen.toml` like any Lumen app, its UI lives in `src/`, and the build
compiles that UI into the executable. Rust code drives it the way a script
does: handlers on element ids, signals by name, and the element tree. The
engine's ECS (`bevy_ecs`) is there too, for systems where they fit better.
The app links the engine directly and does not go through the
[C ABI](../reference/c-abi.md).

## Quickstart

Install the Lumen toolchain (see [Installing Lumen](../getting-started/install.md))
and rustup, then scaffold and run the Rust template:

```sh
lumenc new my-app rust
lumenc run my-app
```

`lumenc run` builds and starts the app with cargo; `cargo run` in the app
directory does the same. The first build downloads the release's prebuilt
engine and, through `rust-toolchain.toml`, the Rust compiler it was built
with.

```rust
use lumenui::prelude::*;

fn main() -> lumenui::Result<()> {
    lumenui::app!()
        .signal("clicks", 0i64)
        .on_click("bump", |ui, _| ui.update("clicks", |n: i64| n + 1))
        .on_click("reset", |ui, _| ui.set("clicks", 0i64))
        .run()
}
```

Runnable examples live in `public/lumenui/rust/engine/examples`, and
`public/lumenui/rust/smoke` is a whole app in this shape (`lumen.toml`,
`build.rs`, `src/`).

## Setting up a project

`lumenc new <name> rust` writes the three pieces a Rust app needs. To add
them to a project of your own, add `lumenui`, `lumenui-build` for the build
script, and pin the Rust toolchain the Lumen release was built with:

```toml
# Cargo.toml
[dependencies]
lumenui = "X.Y.Z"

[build-dependencies]
lumenui-build = "X.Y.Z"
```

```rust
// build.rs
fn main() {
    lumenui_build::compile();
}
```

```toml
# rust-toolchain.toml, beside Cargo.toml
[toolchain]
channel = "<the rustc that Lumen X.Y.Z names>"
```

`lumenui_build::compile()` compiles the UI `lumen.toml` names (the entry and
everything it includes and imports, templates, pages, scripts, translations)
into an artifact in the build's `OUT_DIR`, and the app's executable carries
it. A markup or style error fails `cargo build` with the compiler's message.
It compiles with `lumenc` of the same version, because an engine reads only
what its own release's compiler wrote. The `lumenc` it runs is the one
`LUMEN_LUMENC` names (`lumenc run`, `build` and `package` set it to
themselves), else a `lumenc` on `PATH` of that version, else the release's
toolchain archive for the machine, downloaded once, checked against the
release's `sha256sums.txt`, and kept beside the engine set in the user cache
directory (`toolchain/` next to `lumenui-engine/`).

Your build compiles your code and `lumenui`, and none of the engine. Each Lumen
release ships the engine's compiled crates for every desktop target, and
`lumenui`'s build script downloads the set for its own version: the release
tagged `vX.Y.Z`, checked against that release's `sha256sums.txt`. The set is
large, so it is downloaded once per version and kept in the user cache
directory (`~/.cache/lumen/lumenui-engine/` on Linux, under `XDG_CACHE_HOME`
when that is set; `~/Library/Caches/lumen/lumenui-engine/` on macOS;
`%LOCALAPPDATA%\lumen\lumenui-engine\` on Windows). Delete a version's
directory there to reclaim the space.

Three rules follow from linking compiled crates:

- **The compiler is pinned.** Compiled Rust crates are readable only by the
  exact `rustc` that produced them. When the toolchain in use differs, the
  build stops before compiling anything and names the version to put in
  `rust-toolchain.toml`. `lumenc new` writes that file for a Rust template.
- **Name the engine's crates through `lumenui`.** `bevy_ecs`, `glam`, and the
  `lumen-*` crates are already inside the engine. A dependency of your own on
  any of them compiles a second copy, whose types are not the engine's, so
  nothing typed against it fits. `lumenui::prelude::*` brings the everyday
  items, the ECS derives (`Component`, `Resource`, `Message`, `Bundle`) and
  `Widget` among them; `lumenui::bevy_ecs`, `lumenui::glam` and the other
  re-exports reach the rest. Import the prelude with a glob: the `bevy_ecs`
  derives find their crate through the `bevy_ecs` name it brings in.
- **Build on the machine you target.** The set carries the proc-macro
  libraries your derives run, and those are built for one kind of machine, so
  cross-compiling is refused. The targets are `x86_64` and `aarch64` Linux,
  macOS, and Windows. On Linux the final link needs the development packages
  of the system libraries the engine links (GTK 3, X11, xkbcommon, Wayland),
  as a source build does.

The engine set's features are fixed by the release: it carries the full
default stack. Set `LUMEN_ENGINE_ARTIFACTS` to the directory of an unpacked
set to build against it instead of the release's, which is how a Lumen
checkout tests an unreleased version: `tools/release/lumenui-engine.py build`
then `collect` makes one.

## Handlers and events

`lumenui::app!()` starts an `App` from the UI the build script compiled. Code
reaches the UI the way a script does. A handler is a closure on an element id
that gets a `Ui` (the app) and an `Event` (what happened), as the
quickstart's `on_click("bump", ...)` does.

| Method | Runs when |
| --- | --- |
| `on_click(id, f)` | the element `id`, or anything inside it, is clicked |
| `on_double_click(id, f)` | it is double-clicked; that tick its plain click does not fire |
| `on_long_press(id, f)` | a press on it is held past the long-press threshold |
| `on_context_menu(id, f)` | a context menu is asked for on it (right click, the ContextMenu key, Shift+F10) |
| `on_toggle(id, f)` | the `<toggle>`, `<switch>` or `<checkbox>` `id` flips |
| `on_slider(id, f)` | the `<slider>` `id` moves |
| `on_menu(id, f)` | the `<menuitem>` `id` is chosen |
| `on_drag_start(id, f)` | an in-app drag begins on `id` (an element with a `drag-payload`) |
| `on_drop(id, f)` | something is dropped on the drop target `id`: an in-app drag its `accept` list takes, or a file from another application (`text/uri-list`) |
| `on_any_click(f)`, `on(kind, id, f)`, `on_any(kind, f)` | the same, for any element or kind |
| `on_ready(f)` | once, on the first tick the element tree can be queried |

An event goes to the nearest element at or above its target that has a
handler of that kind, so a click on a button's icon runs the button's
handler. With none, it goes to the `on_any_*` handler of its kind. The
`Event` says what happened: `id()` (the id of the element whose handler runs;
for an `on_any_*` handler, the nearest id at or above the target), `target()`
(the innermost element, as a `Node`), `row()` (the `<for>` row the target is
in), `position()` (window coordinates), `local()` (relative to the target's
top-left as it is painted, scrolling included), `button()`, `checked()`,
`value()` and `modifiers()`. A drag start or a drop reads its payload with
`types()` (the MIME types it carries) and `data(kind)` (one of them, as
text).

The DOM events with no `EventKind` of their own (a virtualized `<for>`'s
`rangechange`, a popover's `beforetoggle` and `toggle`, `pointermove`, the
key events) are heard on the element itself, with `Node::on`:
`ui.get_by_id("assets").unwrap().on("rangechange", |ev| ...)` from an
`on_ready` handler.

A module's own events are a kind too: `on(EventKind::Custom("layoutchange"),
"editor", f)` runs when the module raises `layoutchange` on `editor` or
anything inside it. `detail()` is what the event carries, and
`default_prevented()` whether a script or native handler cancelled it first.

## The element tree, signals and lists

`Ui` is everything a handler works with:

- Signals: `get::<T>(name)` (the type's default when unset), `try_get`,
  `set(name, value)`, `update(name, f)`, `toggle(name)`. `App::signal(name,
  value)` seeds one before the first frame.
- Lists: `set_list(name, rows)` replaces the array signal a
  `<for each="$name">` renders, `push_row` appends, `list_len` counts. A row
  is a `Record` (`Record::new().with("id", 3).with("name", "Ink")`). A click
  inside a row reads it back through `Event::row()`: `list()`, `key()`,
  `index()`, `field(name)`.
- The element tree: `get_by_id(id)`, `query(selector)` and `create(tag)`
  return `Node` handles, the same DOM surface the script hosts have
  (`set_text`, `add_class`, `set_class_on(class, on)`, `set_attr`,
  `set_style`, `append`, `rect`, `computed_style_of`, `on(event, f)` and the
  rest).
- Menus, popovers and pages: `open_menu(id)`, `open_menu_at(id, x, y)`,
  `close_menu(id)`, `toggle_menu(id)`, `show_popover(id)`,
  `hide_popover(id)`, `toggle_popover(id)`, `navigate(path)`. A menu's items are
  `Node`s like any element, there before the menu first opens: add, remove
  and relabel them with the DOM surface above.
- The app's own state: `resource::<T>()` and `resource_mut::<T>()` over the
  resources inserted with `App::insert_resource`, and `resource_scope` to
  change one alongside the rest of the app.
- Dialogs: `show_dialog(dialog, then)`, below.

Every write lands on the tick the handler runs, so what it wrote is on
screen when that tick paints.

```rust
use lumenui::prelude::*;

#[derive(Resource, Default)]
struct Editor { layers: Vec<String>, active: usize }

fn main() -> lumenui::Result<()> {
    lumenui::app!()
        .insert_resource(Editor::default())
        .on_click("add-layer", |ui, _| {
            let n = ui.resource::<Editor>().layers.len() + 1;
            ui.resource_mut::<Editor>().layers.push(format!("Layer {n}"));
            show_layers(ui);
        })
        // `<for id="layers" each="$layers" key="id">` in the markup.
        .on_click("layers", |ui, ev| {
            if let Some(row) = ev.row() {
                ui.resource_mut::<Editor>().active = row.index();
                show_layers(ui);
            }
        })
        .run()
}

fn show_layers(ui: &mut Ui) {
    let editor = ui.resource::<Editor>();
    let rows: Vec<Record> = editor.layers.iter().enumerate().map(|(i, name)| {
        Record::new().with("id", i).with("name", name).with("active", i == editor.active)
    }).collect();
    ui.set_list("layers", rows);
}
```

## Systems

The same `App` takes `bevy_ecs` systems where they fit better than a handler,
such as work every tick or over many entities. `add_systems(TickStage::Systems,
s)` puts them in the app's slot of the tick (`AppSet`): after the tick's input
has become element events, every control has pushed its value into its
signal and the handlers have run (`HandlerSet`), and before signals are
written back into the tree and a canvas encodes what was drawn. A system
there sees what a handler changed on the same tick, and reads this tick's messages
(`PointerMoved`, `ClickEvent`, `KeyPressed`, ...) and writes what this tick's
frame shows, with no ordering of its own; `.chain()` and `.after` between your
own systems still apply. `Signals` is the system parameter for signals (and
for lists: `set_list`, `list_len`), run
conditions such as `on_click("id")` gate a system on a click, and
`App::add_computed` derives a signal from others.

Two markers say where the pointer is. `Hovered` sits on the innermost element
under the pointer, painted or not, the one a click and the pointer events
name. `HoverWithin` sits on that element and on every ancestor of it, which is
what CSS `:hover` matches, so a system that asks whether a card is hovered,
its children included, queries `With<HoverWithin>`. Presses pair the same
way: `Pressed` sits on the element a press went down on and `PressWithin` on
it and its ancestors, which is what CSS `:active` matches.

```rust
use lumenui::prelude::*;

#[derive(Resource, Default)]
struct Stroke(Vec<Vec2>);

fn main() -> lumenui::Result<()> {
    lumenui::app!()
        .insert_resource(Stroke::default())
        .on_click("clear", |ui, _| ui.resource_mut::<Stroke>().0.clear())
        .add_systems(TickStage::Systems, paint)
        .run()
}

fn paint(mut moves: MessageReader<PointerMoved>, mut stroke: ResMut<Stroke>) {
    stroke.0.extend(moves.read().map(|m| m.position));
}
```

A system also drives the built-in widgets the way a plugin does: it reads and
sets a `<split>`'s pane sizes through `SplitSizes` and hears the user end a
resize through `SplitResized`, picks a `<tabs>`' tab through `TabPicks`, and
raises an element event of its own with a `CustomEvent` message. See
[Composing the built-in widgets](../contributing/plugins.md#composing-the-built-in-widgets)
and [Raising element events](../contributing/plugins.md#raising-element-events).

A system that looks elements up or reads them (`dom::get_by_id`,
`dom::query`, `Node` traversal, a node's text, style or computed style, the
focused node) or binds a listener (`Node::on`) takes `Res<AppDom>` and holds
`dom.enter()` while it runs, so the call reaches its own app. A system that
does not reaches the process's only app; while several apps run in one
process, such as the tests of a test binary, its reads come back empty and its
listeners reach no app.

```rust
fn mark_done(mut clicks: MessageReader<ClickEvent>, dom: Res<AppDom>) {
    let _dom = dom.enter();
    if clicks.read().count() > 0 && let Some(label) = dom::get_by_id("status") {
        label.set_text("done");
    }
}
```

## Script functions

`native_fn` exposes a Rust function to the app's scripts: it takes a name,
an arity, and a closure over `ScriptValue`, and registers into every host the
app runs, so scripts call it whatever language they are written in. A candela
script calls it as `native::answer()`; see
[candela scripting](../reference/scripting-candela.md#native-functions-from-the-embedder).

```rust
use lumenui::ScriptValue;

fn main() -> lumenui::Result<()> {
    lumenui::app!()
        .native_fn("answer", 0, |_args| ScriptValue::I64(42))
        .run()
}
```

`script_fn` takes a described function rather than a bare closure: parameter
types, a return type, a one-line doc, a namespace of your choosing, and the
languages that may see it. `ScriptFn::from_fn` reads the types off a plain
Rust closure, and `ScriptFn::new` spells them out.

```rust
use lumenui::{ScriptFn, ScriptTy, ScriptValue};

lumenui::app!()
    .script_fn(ScriptFn::from_fn("set_pin", |pin: i64| pin > 0).param_names(["pin"]))
    .script_fn(
        ScriptFn::new("read_pin")
            .param("pin", ScriptTy::Int)
            .ret(ScriptTy::Int)
            .doc("Read a GPIO pin.")
            .build(|cx| match cx.int_arg(0) {
                pin @ 0..=27 => Ok(ScriptValue::I64(pin)),
                pin => Err(format!("pin {pin} is out of range")),
            }),
    )
    .run()
```

A `script_fn` body may fail: `Err(message)` raises `message` in the script that
called it, as a candela `host_fn_error`, a Rhai runtime error, or a Lua
error. A `native_fn` closure always succeeds.

Both land in the same registry as the C ABI's
[exposed functions](../reference/c-abi.md#exposed-functions) and as anything a
plugin registers. A plugin is the third way in, and it goes through `add_plugin`: that
installs it before the markup is parsed and before the script hosts load, which
is the window a registration has to arrive in, and the one a widget plugin's
tag has to arrive in for the markup to use it. See [Writing plugins](../contributing/plugins.md) for what a plugin
can expose and how each language spells a namespace.

A widget an app defines with `#[derive(Widget)]` is an element its markup
can use: the build script reads the `tag` of every `#[widget(...)]` in the
crate's `src/`, so the UI compiles with it, and the plugin the derive
generates, added with `add_plugin`, makes the element at run time. A widget
from another crate is not seen by the compile.

## Debug and release builds

Both start from the compiled UI. A debug build also watches `src/` and
reloads the UI from source on an edit while the window stays open; signals
and the app's resources keep their values. A change to what Rust code names
(an id a handler is on, a signal it reads) takes a rebuild like any other
code change.

For a test, a tool, or an example with no build script of its own,
`CompiledUi::compile(dir)` compiles an app directory when the program starts
(`App::new(CompiledUi::compile(dir)?)`), and `App::from_markup(text)` runs
markup given as text. `App::app_dir(dir)` reads `lumen.toml` and the assets
from `dir`, which is how a test runs the app over a `lumen.toml` of its own.
`window_title` and `window_size` override `[window]` for a value the app
works out when it starts; a fixed one belongs in `lumen.toml`.

## Packaging

A Rust app links the engine into its own executable, on every platform:
`lumenui` points the compiler at the release's compiled crates, and those are
static libraries. `lumenc run`, `lumenc build` and `lumenc package` build the
app with plain cargo, the same build `cargo build` does, so the executable
needs no Lumen library beside it. Package the app with `lumenc package
my-app`; [Packaging](packaging.md#apps-written-against-an-sdk) covers the
command for every kind of app.

The executable also carries the compiled UI, so what has to sit beside it is
`lumen.toml` and the assets the UI names (images, fonts, `assets/`).
`lumenc package` copies those and leaves the markup, stylesheets and scripts
behind. Run from anywhere else, an app reads `lumen.toml` and its assets from
the executable's directory when that holds a `lumen.toml`, else from the
directory it was built in when that is still there, else the working
directory.

In a Lumen checkout the SDK's code is the `lumenui-engine` crate in
`public/lumenui/rust/engine`, which an app can depend on by path under the name
`lumenui` (`lumenui = { package = "lumenui-engine", path = "..." }`); that
compiles the engine from source and links it in the same way.

Because the engine is inside the executable, a Rust app cannot load a
[runtime module](../reference/lumen-toml.md#dependencies), which loads only into the shared
engine; `lumenc package` refuses one. A portable plugin loads into a Rust app
like any other.

## Crash reports

`App::run` installs [crash handling](packaging.md#when-the-app-crashes)
before the window opens: a panic on any thread or a native fault leaves a
report in the app's data directory, and the `lumen-crash` helper, found beside
the executable, writes the minidump and shows the message box. `lumenui`'s
build script puts the helper in `target/<profile>/` beside the app, and
`lumenc package` copies it into the package. The headless runs install none.

The panic hook goes in front of the one already set, which still runs. To use
your own crash handling instead, set `[crash] enabled = false` in `lumen.toml`
and install yours; a hook set with `std::panic::set_hook` after `App::run`
started replaces Lumen's for panics, while native faults still reach Lumen's
handler.

## Threading

Handlers and systems run inside the app's tick, so one that blocks stalls the
app, rendering and input included, until it returns. Handler closures are
`Send + Sync`. Hand long work to a thread of your own and bring the result
back through something a system reads each tick, such as a channel kept in a
resource; the system then writes signals or the element tree.

## Errors

`App::run`, its headless forms and `CompiledUi::compile` return
`lumenui::Result`, whose `lumenui::Error` is `Setup` for a failure before the
runtime started and `Run` for one inside it: the UI compile, a stylesheet, an
asset, the window. A `script_fn` body returns `Err(message)` to raise in the
script that called it. The module crates return their own error types where
a script function answers `false`: `CanvasError`, `DockError`,
`CommandError`.

## Running headless

`App::run_headless_rendered` runs the whole pipeline with no window: layout,
rendering on the app's `[render] backend` into an offscreen target, scripts,
and the introspection server when `[mcp] simulate` is on. It is the mode
`lumenc run --headless` runs a markup app in. `HeadlessOptions` sets the
target's device pixel ratio, an optional tick bound, and the virtual desktop
the app's windows open on (`monitors`, `positioning`, `toplevel_drag`, as
`lumenc run --monitors`, `--positioning` and `--toplevel-drag` set them); without a tick bound the run lasts
until SIGINT or SIGTERM. Images decode on worker threads, so a run bounded to a
few ticks can end before they land; `wait_for_loads: true` keeps the run
ticking past its last tick until nothing the page shows is still loading, for
up to ten seconds, and the closing frame shows the page complete. The viewport is the window size. `App::run_headless`
is the cheaper mode that ticks the app and paints nothing.

`App::screenshot` runs the same way and returns the frame the closing tick
painted in the primary window, as a `Frame` of straight-alpha RGBA8 pixels. `save_png` and
`open_png` read and write PNG files, and two frames compare equal when every
pixel does, so an app can screenshot itself or check a view against a golden
image in its own tests:

```rust
use lumenui::prelude::*;

#[test]
fn the_main_view_matches_its_golden() {
    let frame = app::app()
        .screenshot(HeadlessOptions { dpr: 1.0, ticks: Some(3), ..Default::default() })
        .unwrap();
    assert!(frame == Frame::open_png("tests/golden/main.png").unwrap());
}
```

`lumenc run <app> --headless` works on a Rust app too. lumenc runs the app
with cargo and sets `LUMEN_HEADLESS` (with `LUMEN_HEADLESS_TICKS`,
`LUMEN_HEADLESS_DPR` and `LUMEN_HEADLESS_SIZE` for `--ticks`, `--dpr` and
`--size`) on its process, and `App::run` reads them and takes the rendered
headless path with those options. Setting the variables yourself does the
same for a `cargo run`. A malformed value stops the app with an error rather
than opening a window.

## Animations

`Node::animate` plays keyframes on an element and returns an `Animation` that
controls it, the Web Animations API's `element.animate`. The element needs an
`id`. See [animation](animations.md#from-a-script) for the options.

```rust
use lumenui::prelude::*;

fn fade_in(card: Node) {
    let frames = [Keyframe::new().set("opacity", "0"), Keyframe::new().set("opacity", "1")];
    let options = AnimateOptions { duration_ms: 300.0, ..AnimateOptions::default() };
    if let Ok(fade) = card.animate(&frames, &options) {
        fade.pause();
    }
}
```

`Animation` has `play`, `pause`, `reverse`, `finish`, `cancel`,
`set_current_time` and `set_playback_rate`, and reads back `current_time`,
`playback_rate` and `play_state`.

## The window

`lumenui::dom::window` reads and changes the app's window: `title`,
`set_title`, `size`, `set_size`, `dpr`, and `close`. `lumenui::dom::app::quit`
quits the app. The setters ask for a change, which the window takes after the
tick, and the getters report what the window has. `close` and `quit` run the
close hooks first, as the window's close button does.

A system that wants to keep the window open reads
`lumenui::lumen_core::input::CloseRequest`, whose `reason` says what asked
(`Platform` for the close button, `Shutdown` for a signal, `WindowClose` and
`AppQuit` for the app itself), and writes a `CloseRequest { vetoed: true, .. }`
in the same tick. The window is an entity carrying
`lumenui::lumen_core::window::Window` and `PrimaryWindow`; a system may write
`Window`'s `title` and `size` directly, which is what `set_title` and
`set_size` do; `set_size` also clears `maximized`, restoring a maximized
window.

## Dialogs and the clipboard

`FileDialog` opens the native file dialogs, the same ones the script
functions open. Pick the kind with `FileDialog::open()`, `open_multiple()`,
`save()` or `pick_folder()`, add `filter(label, &["png"])`, a starting
`directory(path)` and a suggested `file_name(name)`, then open it from a
handler with `ui.show_dialog(dialog, then)`. `then` runs on the main thread on
a tick after the dialog closes, with a `Ui` and the chosen paths, and with no
paths when the user cancelled. From a system, queue it with
`commands.queue(dialog.then(callback))`, whose callback gets the world.

```rust
use lumenui::prelude::*;

#[derive(Resource, Default)]
struct Document(Option<std::path::PathBuf>);

fn main() -> lumenui::Result<()> {
    lumenui::app!()
        .insert_resource(Document::default())
        .on_click("open", |ui, _| {
            let dialog = FileDialog::open().filter("Images", &["png"]);
            ui.show_dialog(dialog, |ui, paths| {
                if let Some(path) = paths.into_iter().next() {
                    ui.set("title", path.display().to_string());
                    ui.resource_mut::<Document>().0 = Some(path);
                }
            });
        })
        .run()
}
```

`Clipboard` is a system parameter over the system clipboard: `text()` and
`set_text(text)`, and `image()` and `set_image(&image)` for images as RGBA8
pixels in memory (`RgbaImage`, four bytes per pixel, rows top to bottom). A
system that takes it runs on the main thread. With no clipboard the reads find
nothing and the writes return `false`. In a test, give the app a clipboard of
its own with
`world.insert_non_send(lumenui::clipboard::ClipboardHost::in_memory())`: copy and
paste work against it and the desktop's clipboard is never touched.

```rust
fn paste(clipboard: Clipboard) {
    if let Some(image) = clipboard.image() {
        println!("pasted {}x{}", image.width(), image.height());
    }
}
```

## Frame timing and the renderer

`FrameTiming` is a resource holding when the last tick ran, phase by phase. A
system reads the tick before its own: `frame` is that tick's `Tick::frame`,
`start` its start, `update_end` the end of input, app systems, style and
layout, `extract_end` the moment the render world held its scene, `encoded`
when the renderer had built its draw commands, `submitted` when it handed them
to the GPU (or finished rasterizing, on the CPU renderer), `render_end` the end
of the render step, and `presented` when a window put the frame on screen. A
tick that painted nothing has every field from `extract_end` on `None`, and
`painted()` says so; `duration()` runs from `start` to the last instant
recorded. The instants are CPU clock readings: `submitted` on the GPU renderer
is when the work was queued, not when the GPU finished it, and an offscreen
(headless) frame is never `presented`.

Every pointer, wheel and key message carries the moment the event happened:
`PointerData::time_stamp` on `PointerMoved`, `PointerPressed`,
`PointerReleased` and `PointerCancelled`, and `time_stamp` on `MouseWheel`,
`KeyPressed` and `KeyReleased`. In a page it is the browser's `timeStamp`; a
desktop window stamps the event when it receives it. The time from an input to
the frame that shows it is the `presented` (or `submitted`) instant of that
frame's `FrameTiming` minus the event's `time_stamp`.

```rust
use std::time::Instant;
use lumenui::prelude::*;

/// Frame time, and how long the latest pointer move took to reach the screen.
fn measure(
    timing: Res<FrameTiming>,
    mut moves: MessageReader<PointerMoved>,
    mut pending: Local<Option<Instant>>,
) {
    // `timing` is the tick before this one, which drew what that tick's
    // moves changed.
    if timing.painted()
        && let Some(input) = pending.take()
    {
        let shown = timing.presented.unwrap_or(timing.end());
        println!("frame {:?}, latency {:?}", timing.duration(), shown - input);
    }
    if let Some(latest) = moves.read().last() {
        *pending = Some(latest.pointer.time_stamp);
    }
}
```

`RendererInfo` is a resource saying which renderer draws the app, present
once it has drawn a frame: `backend` is its `[render] backend` name (`gpu` or
`cpu`, so under `auto` it tells which one started), `device`, `device_kind`,
`vendor_id`, `device_id`, `api` and `driver` describe what it runs on, and
`max_texture_side` is the largest texture it makes. On the GPU renderer
`memory` holds the bytes its allocations use (`allocated`) and the bytes of the
blocks they come from (`reserved`), refreshed at most twice a second. No
portable graphics API reports how much memory the device has, so that is not
here.

## Canvas

The `lumenui-canvas` crate gives a Rust app the [`<canvas>`](../reference/tags.md#canvas)
element and draws on it from Rust: the same canvas module scripts use, so a
script and the app can draw on one canvas and share one buffer. Add it beside
`lumenui`, at the same version:

```toml
[dependencies]
lumenui = "X.Y.Z"
lumenui-canvas = "X.Y.Z"
```

It builds nothing of its own: the module is compiled into the same engine set
`lumenui` downloads, under the same pinned compiler. Install `CanvasPlugin`
with `add_plugin`, which registers the tag before the markup is parsed.
`lumenc check` reads the app's `Cargo.toml` for the same reason: a
`lumenui-<name>` (or `lumen-<name>`) dependency on a bundled module counts as a
dependency on that module, so the elements it brings check without a
`lumen.toml` entry, which a Rust app cannot carry.

`Context2d::new(id)` is the drawing context of the canvas whose element has
that `id`, the counterpart of the HTML canvas's `CanvasRenderingContext2D`:
paths (`begin_path`, `move_to`, `line_to`, `quad_to`, `bezier_to`, `arc`,
`rect`, `close_path`, `fill`, `fill_evenodd`, `stroke`), rectangles,
`clear_rect`, `clip` and `clip_evenodd`, colours, line style,
`set_global_alpha`, `set_global_composite_operation`, `save` / `restore`, the
transform, `set_font` and `fill_text`, `clear` and `resize`.
`Context2d::of(&canvas)` takes the `Canvas` component of an adopted element.
The calls that parse text (`set_fill_style`, `set_stroke_style`, `set_font`)
return a `CanvasError` where the script functions answer `false`;
`CompositeOperation`, `LineCap` and `LineJoin` parse from their HTML
spellings with `str::parse`.

`PixelBuffer::new(width, height)` is a straight RGBA8 buffer the app owns; it
is freed when dropped. Every pixel call lives on its `BufferId` handle, which
`raw()` hands to a script and `BufferId::from_raw` takes back:

| Call | Effect |
| --- | --- |
| `write_rgba8(x, y, w, h, &[u8])` | Write a rectangle from straight RGBA8 rows in one call. |
| `write_packed(x, y, w, h, &[u32])` | The same from `0xRRGGBBAA` values. |
| `read_rgba8(x, y, w, h, &mut [u8])` | Read a rectangle back; outside the buffer reads transparent. |
| `read_packed(x, y, w, h, &mut [u32])` | The same as `0xRRGGBBAA` values. |
| `fill_rect`, `pixel`, `set_pixel` | One colour over a rectangle, one pixel at a time. |
| `resize(w, h)` | Change the size, keeping the pixels both sizes share at the top left. |
| `load_png(path)`, `save_png(path)` | PNG in and out; a relative path resolves against the app. |

`ctx.draw_buffer(&buffer, x, y)` and `draw_buffer_scaled(&buffer, x, y, w,
h)` put a buffer on the canvas. `ctx.set_image_smoothing(false)` samples the
nearest pixel when a buffer is drawn at another size, so zoomed pixel art
stays sharp; smoothing is on by default, as `imageSmoothingEnabled` is on the
web, and `save` / `restore` carry it.

A draw takes the buffer's pixels at the call, as `drawImage` does on the web: a
write after it, even before the tick encodes, changes the buffer and not what
was drawn. So redraw after a write: `clear`, then draw the buffer again. That
is cheap whatever the buffer's size: drawing an unchanged buffer uploads
nothing, and drawing one after a write uploads only the area the write touched.
Drawing calls land in the frame of the tick that encodes them. The encode runs
after the app's handlers and the systems `add_systems(TickStage::Systems, ..)`
added, so what they draw is in that tick's frame; a system added to the ECS
app another way orders itself `.before(CanvasSet::Encode)`.

`CanvasReader` reads a canvas back, the counterpart of `getImageData`. It is a
system parameter, because a read rasterizes everything drawn so far and text
needs the app's shaper; calls not yet encoded are encoded first, so a read sees
every call made before it. `reader.read_rgba8(&ctx, x, y, w, h, &mut out)` fills
a slice with straight RGBA8 rows, one pixel per canvas unit, and
`read_packed` fills `0xRRGGBBAA` values. It answers `CanvasError::NoRenderer`
until the renderer has drawn its first frame. The read is a full rasterize of
the region on the app's renderer: vello_cpu on the CPU renderer, and on the
GPU renderer a render into a texture of the region's size followed by a copy
back that waits for the GPU, whose first read also builds a second set of
vello's pipelines. `ctx.get_image_data(x, y, w, h)` is the script form: it
returns a `PixelBuffer` that is filled when the canvas next encodes.

```rust
use lumenui::prelude::*;
use lumenui_canvas::{CanvasReader, Context2d};

fn eyedropper(mut reader: CanvasReader) {
    let mut pixel = [0u8; 4];
    if reader.read_rgba8(&Context2d::new("art"), 10, 10, 1, 1, &mut pixel).is_ok() {
        // `pixel` is what the canvas shows at canvas unit (10, 10).
    }
}
```

```rust
use lumenui::prelude::*;
use lumenui_canvas::{CanvasPlugin, Context2d, PixelBuffer};

#[derive(Resource)]
struct Art(PixelBuffer);

fn paint(art: Res<Art>) {
    art.0.write_rgba8(16, 16, 2, 2, &[255, 0, 0, 255].repeat(4)).unwrap();
    let ctx = Context2d::new("art");
    ctx.clear();
    ctx.set_image_smoothing(false);
    ctx.draw_buffer_scaled(&art.0, 0.0, 0.0, 512.0, 512.0);
}

// src/main.lmn holds `<canvas id="art" width="512" height="512"/>`.
fn main() -> lumenui::Result<()> {
    lumenui::app!()
        .add_plugin(CanvasPlugin::default())
        .insert_resource(Art(PixelBuffer::new(64, 64).unwrap()))
        .add_systems(TickStage::Systems, paint)
        .run()
}
```

A small pixel painter lives in `std/canvas/sdk/examples/paint.rs`. The
buffer caps from the module's `config` table (see [candela's
Canvas section](../reference/scripting-candela.md#pixel-buffers)) apply to a Rust app too,
set with `CanvasPlugin::with_caps`; the region cap does not, since a slice
crosses no script boundary.

## Surfaces

The `lumenui-surface` crate gives a Rust app the [`<surface>`](../reference/tags.md#surface)
element: frames another renderer draws on the GPU, shown in place. Add it
beside `lumenui`, at the same version, and install `SurfacePlugin` with
`add_plugin`:

```toml
[dependencies]
lumenui = "X.Y.Z"
lumenui-surface = "X.Y.Z"
```

```rust
use lumenui::prelude::*;
use lumenui_surface::{SurfaceEvent, SurfaceFrame, SurfacePlugin, Surfaces};

fn main() -> lumenui::Result<()> {
    lumenui::app!()
        .add_plugin(SurfacePlugin::default())
        .on_ready(|ui| {
            let endpoint = Surfaces.endpoint("scene").expect("the element is mounted");
            std::process::Command::new("./game")
                .env("LUMEN_SURFACE", endpoint)
                .spawn()
                .expect("the game starts");
        })
        .run()
}
```

`Surfaces` answers by element id: `endpoint` (the string a producer connects
with), `state`, `frame`, `request_frame`, `send` (bytes for the producer's
application), `disconnect`, and `to_texture(id, position)`, which maps a
window position (an event's `position()`) into the frame's pixels, undoing
the element's drawn box, its `object-fit` and the device pixel ratio; `None`
before the first frame. On the element's entity, `SurfaceState` says
where it stands and `SurfaceFrame` is the frame on screen, with the producer's
bytes about it in `meta()`. `SurfaceEvent` messages report connects,
resizes, stalls, disconnects, errors and the producer's messages, the same
things the element's `surface*` DOM events carry.

An engine linked into the app is a producer too: `Surfaces.loopback(id)`
hands it a `LoopbackProducer`, whose `context()` is the renderer's own GPU
device and whose `present(texture, meta)` shows a texture made on it, with no
socket and nothing imported. Make the texture with the `wgpu` the crate
re-exports, `lumenui_surface::wgpu`, which is the renderer's own. `SurfacePlugin { default_pacing, stall_timeout }`
sets what an element that does not say gets.

A producer in another process speaks the Lumen surface protocol, through the
`lumen-surface-protocol` crate or its C library; see
[Showing another renderer's frames](surfaces.md).

The C ABI, C++ and Python reach the same calls through the module's generated
wrappers: `<lumen_surface.hpp>` (`lumen::surface::endpoint("scene")`) and
`lumen.surface`.

## Docks

The `lumenui-dock` crate gives a Rust app [`<dock>` and
`<dock-panel>`](../reference/tags.md#dock-and-its-panels): tab stacks in resizable splits,
panels popped out into windows of their own and docked back, and dialog
windows. Add it beside `lumenui`, at the same version, and install
`DockPlugin` with `add_plugin`:

```toml
[dependencies]
lumenui = "X.Y.Z"
lumenui-dock = "X.Y.Z"
```

```rust
use lumenui::prelude::*;
use lumenui_dock::{Dock, DockPlugin, Persist};

fn pop_out(dock: Dock, mut clicks: MessageReader<ClickEvent>, ids: Query<&LumenId>) {
    for click in clicks.read() {
        if ids.get(click.entity).is_ok_and(|id| id.0 == "pop-out") {
            let _ = dock.detach("inspector");
        }
    }
}

fn main() -> lumenui::Result<()> {
    lumenui::app!()
        .add_plugin(DockPlugin {
            persist: Persist::Auto,
            ..DockPlugin::default()
        })
        .add_systems(TickStage::Systems, pop_out)
        .run()
}
```

`Dock` is a system parameter with the same operations the
[`dock` namespace](../reference/scripting-candela.md#docks-and-windows) has: `show`,
`hide`, `toggle`, `focus`, `activate`, `close`, `move_to`, `detach`,
`detach_group`, `attach`, `float` (with a `model::Rect`), `pin`,
`collapse`, `maximize`, `restore_maximized`,
`is_shown`, `panels`, `window_of`, the named layouts, and `forget`. Each
returns a `DockError` where a script function answers `false`. `save` returns
the arrangement as a `Layout` value, which a Rust app keeps, edits and hands
back to `restore`; `Layout::to_json` and `Layout::from_json` read and write
the same text `dock::save` does, and `restore_json` takes that text directly.
`DockPlugin { persist, layout_version, window_close, keys }` takes what the
module's `config` table sets.

On each panel's element sits `DockPanel { id }`, on each dock's `DockElement
{ id }`, on each window of panels `DockWindow { id }`, and on each float
`DockFloat { id }`. `DockEvent`
messages report what the dock's DOM events report, for a system that reads
messages rather than handling events.

The C ABI, C++ and Python reach the same calls through the module's generated
wrappers: `<lumen_dock.hpp>` (`lumen::dock::detach("inspector")`) and
`lumen.dock`.

## Commands

The `lumenui-commands` crate gives a Rust app
[commands](os-integration.md#commands-and-shortcuts): named actions
with keyboard shortcuts that `<menuitem command>` and the command palette
run, with keys the user rebinds. Add it beside `lumenui`, at the same version,
and install `CommandsPlugin`:

```toml
[dependencies]
lumenui = "X.Y.Z"
lumenui-commands = "X.Y.Z"
```

```rust
use lumenui::prelude::*;
use lumenui_commands::{CommandRun, CommandsPlugin};

fn setup(commands: lumenui_commands::Commands) {
    commands.register("view.zoom_in", "Zoom in", "CommandOrControl+Plus").ok();
}

fn ran(mut runs: MessageReader<CommandRun>) {
    for run in runs.read() {
        if run.id == "view.zoom_in" { /* zoom */ }
    }
}

fn main() -> lumenui::Result<()> {
    lumenui::app!()
        .add_plugin(CommandsPlugin::default())
        .add_systems(TickStage::Systems, (setup, ran))
        .run()
}
```

`Commands` is a system parameter with the operations the
[`commands` namespace](../reference/scripting-candela.md#commands) has: `register`,
`unregister`, `run`, `set_enabled`, `keys` and `bind` (with
`lumenui_commands::Chord` values), `reset`, `record` and `open_palette`, plus
`ids`, `label` and `is_enabled`. A call that fails returns a `CommandError`.
A command that runs raises the `command` event on the document, which
`App::on(EventKind::Custom("command"), ...)` hears, and writes a `CommandRun`
message. `CommandsPlugin { persist }` takes what the module's `config` table
sets.

The C ABI, C++ and Python reach the same calls through the module's generated
wrappers: `<lumen_commands.hpp>` (`lumen::commands::run("file.save")`) and
`lumen.commands`.
