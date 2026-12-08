# lumen.toml reference

`lumen.toml` sits at the app root, beside the `src/` directory holding the
app's code, and declares everything static about the app: its entry file,
window, skin, locale, script engine, render backend, runtime modules, build
hooks, and subsystem settings. The file is optional; every key has a default.

Unknown top-level sections and unknown keys inside a section are rejected with
a parse error naming the offending key. A parse error aborts the command.

Command line flags override the matching config key.

```toml
[app]
entry = "main.lmn"
locale = "de-DE"

[window]
title = "My App"
size = [1280, 720]

[skin]
name = "auto"

[script]
engine = "candela"
```

## [app]

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `entry` | string | `"main.lmn"` | Markup entry filename, resolved under the app's `src/` directory. |
| `id` | string | the app directory name | Stable identifier for per-app state directories, including the one a script's `lumen::data_dir()` answers, and the app id notifications are attributed to. |
| `kind` | `"markup"`, `"rust"`, `"cpp"`, `"python"` | auto-detected | Pins the build and run route instead of letting the directory contents decide. |
| `locale` | BCP-47 tag | the OS locale, else `en-US` | The locale the app starts in. Selects which `locale/<tag>.ftl` catalogue `translatable` markup and the scripts' `t()` builtin resolve against; every catalogue in the directory is loaded regardless. It also picks the number, date, and currency formatter behind the `format` attribute and the scripts' `format_*` builtins, and sets the app's base writing direction, which a `dir` attribute overrides. A script changes the locale later with `set_locale(tag)`; this names where the app starts. A tag that is not valid BCP-47 is a parse error. |
| `fallback_locale` | BCP-47 tag | `en-US` | The language the app's source strings are written in. A key missing from the active locale's catalogue is looked up here before the element falls back to its own authored text. Set it to the active locale to leave nothing to fall through to. It is also the catalogue `lumenc i18n extract` writes by default. A tag that is not valid BCP-47 is a parse error. |
| `quit` | `"primary"`, `"explicit"` | `"primary"` | When the app ends. `primary` quits when the primary window closes, through the same `on_close` veto as any close. `explicit` hides every window instead and keeps the app running until a script calls `app.quit()` or the process is signalled; use it for an app that lives in the tray. Closing any other window only closes that window. |
| `single_instance` | bool | `false` | A second launch forwards its command-line arguments to the already-running window (`on_second_instance(args)`) and exits instead of opening a second one. Windowed runs only; a `--headless` run never locks. See [OS integration](../guides/os-integration.md#single-instance-launches). |

Auto-detection for `kind` looks for a `Cargo.toml` depending on `lumen`
(`rust`), a `CMakeLists.txt` (`cpp`), or a `.py` file importing `lumen`
(`python`), and falls back to `markup`.

## [window]

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `title` | string | the app directory name | The primary window's title. |
| `size` | `[w, h]` integers | `[960, 720]` | The primary window's size in logical pixels. The window opens maximized and takes this size when it is restored. `lumenc run --size` overrides it. |
| `remember_state` | bool | `false` | Persists window position, size, and maximised state on close and restores them on the next launch. A headless run (`lumenc run --headless`) neither restores nor saves this state; it takes its size from `--size`, else `size`. |
| `menubar` | `"native"`, `"window"` | `"native"` | Where a [`<menubar>`](tags.md#menubar) shows. `native` hands it to the OS menu bar on macOS and Windows; `window` draws it at the top of the window, styled by the skin, on every platform. Linux has no OS menu bar, so there it is drawn in the window either way. |

## [pages]

Multi-page navigation. See [Pages](../guides/pages.md).

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `entry` | string | see below | Home page key: a filename stem with no `.lmn`. Ignored when no page has that key. |
| `enabled` | bool | on when `src/` holds more than one `.lmn` file, or `include` names more than one page that exists | Forces multi-page mode on or off. |
| `include` | array of strings | directory discovery | Explicit ordered page-file list. When set, only these files are pages. Paths are relative to `src/` and may point into a subdirectory. An entry whose file does not exist is skipped with a warning. |

Without `include`, every `.lmn` file in `src/` is a page except `layout.lmn`,
which contributes its `<template>` declarations to every page instead of
becoming one. Discovery does not descend into subdirectories, so a page kept in
one needs an `include` entry naming it, plus `enabled = true` when `src/`
itself holds fewer than two `.lmn` files. A page's key is its filename stem
either way: `pages/settings.lmn` is `settings`.

An `include` entry naming a file that is not there yet is skipped: `lumenc`
prints a warning naming the path, the page is not navigable, and it does not
count toward the multi-page default. So the block can list the pages an app
will have before they are written. When every entry is missing there is no
page set left to run, and the app fails to load naming the file the list asked
for.

The entry key resolves in this order: `[pages] entry` when it names an
existing page, then `index`, then the `[app] entry` stem, then `main`, then
the first page alphabetically. A skipped entry is not an existing page, so an
`entry` naming one falls through to the next candidate.

## [skin]

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `name` | `"default"`, `"macos"`, `"windows"`, `"linux"`, `"auto"` | none | Applies an embedded platform skin beneath the app's own CSS. Equivalent to `<root skin="...">`. `auto` picks the skin matching the host OS. |

With no skin named, no platform skin applies. A small user-agent stylesheet
setting per-tag sizing floors applies to every app either way.

## [script]

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `engine` | language name: `"candela"`, or a deprecated `"rhai"` / `"lua"` | per file | Forces every script in the app onto one language. A name no installed host module runs leaves the app's script unrun, with a banner that says so. |

With the key absent, each script file belongs to the language its extension
names: a `.cdl` file to candela, a `.lua` file to Lua and a `.rhai` file to
Rhai. An app holding more than one language runs one host per
language. An inline `<script>` block has no extension to read; it joins the
app's one external language when there is exactly one, and candela otherwise.
Set `engine` when that is not the language you want, most often for an inline
script written in something other than candela.

The host that runs each language is a runtime module the toolchain ships, and
Lumen loads it for you: it is never listed under `[dependencies]`.

## [render]

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `backend` | `"auto"`, `"gpu"`, `"cpu"` | `"auto"` | Which renderer draws the app. |

```toml
[render]
backend = "cpu"
```

`gpu` renders through wgpu on the machine's graphics adapter. `cpu` rasterizes
on the processor and needs no GPU or driver at all, spreading a large frame
across the processor's cores. Both draw the same frame.

`auto` tries the GPU and falls back to the CPU when no GPU renderer starts, in
a window and in a headless run alike, and prints which one it fell back to.
`gpu` and `cpu` are hard choices: when the named renderer cannot start, or the
build does not carry it, the launch fails with an error naming this key.

`lumenc package` links only the renderers this key selects, into the engine
beside the executable or, with `--static`, into the executable: a `cpu` app
carries no GPU code, and a `gpu` app no CPU rasterizer. Pick one for a
small app that draws a static UI and should pay for one renderer only; leave
`auto` for an app that has to start on any machine. The `render-gpu` and
`render-cpu` entries under `[capabilities]` override the choice for the link.

## [mcp]

The introspection and automation server. See [Testing](../guides/testing.md)
and [Tooling](tooling.md#mcp-server).

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `port` | integer | `7878` | TCP port the server listens on, bound to `127.0.0.1`. `0` disables the server outright. |
| `simulate` | bool | `false` | Lets the server inject pointer, key, and scroll events. Required by `lumenc click`, `type`, `key`, and `scroll`. |
| `issues` | bool | `false` | Lets `lumen_framework_status` shell out to `git` and `gh` to list the checkout's open GitHub issues. |

The server runs by default for a windowed run. A headless run turns it off
unless `simulate = true` or `[runtime] mcp = true`.

With `simulate` on, the server snapshots every tick instead of once a second,
so an automation driver sees each frame.

The introspection port has no authentication, so `issues` defaults to off:
turning it on lets any caller that can reach `127.0.0.1:<port>` trigger a
`git`/`gh` subprocess. With it off, `lumen_framework_status` reports that
the lookup is disabled instead of running either command.

## [profile]

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `mode` | `"off"`, `"chrome"`, `"tracy"`, `"stderr"` | `"off"` | Installs the tracing profiler for `lumenc run`. `--profile` overrides it. |

`chrome` writes `lumen-trace.json` in the current directory, `tracy` connects
to a running `tracy-profiler`, and `stderr` prints per-system spans live. All
three need a `lumenc` built with the `profiling` cargo feature; `tracy` also
needs `profiling-tracy`.

## [asset_roots]

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `paths` | array of strings | empty | Extra directories scanned for relative `src=` paths written in the markup; a path a `{...}` placeholder fills in resolves against the app directory only. Relative entries resolve against the app directory; absolute entries are used as given. |

## [perf]

Per-cache memory budgets.

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `images_mb` | integer | `64` | Decoded-image cache cap, in MB. |
| `shape_entries` | integer | `512` | Text shape-cache cap, in entries. |
| `scene_fragments` | integer | `256` | Scene-fragment cache cap, in entries. |

## [runtime]

Forces a subsystem on or off at startup instead of letting the runtime decide.
Every key is optional; leaving one out keeps the automatic behaviour.

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `mcp` | bool | on for a windowed run, off for a headless one | Runs the introspection server. `[mcp] port = 0` still disables it. |
| `hot_reload` | bool | on only for a windowed run from source | Watches source files and reloads on change. Off for headless, bounded, and artifact runs. |
| `threads` | integer | `min(cpu count, 4)` | Worker-thread budget for the app's systems. The CPU renderer rasterizes on threads of its own. `LUMEN_THREADS` overrides this. |

These gate startup, not linkage: the code is still in the binary. To leave a
subsystem out of a build, use `[capabilities]`.

## [crash]

Crash handling: a report and a message box when the app dies of a panic or a
native fault. See [When the app crashes](../guides/packaging.md#when-the-app-crashes).

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `enabled` | bool | `true` | Installs the panic hook and the fault handler and starts the `lumen-crash` helper on every windowed launch. `false` leaves all three out; a Rust app that wants its own panic hook sets this and installs it. A headless run never installs crash handling. |

## [capabilities]

Which optional subsystems a build of this app carries, one key per
capability name. `lumenc package` reads it for the engine it links for the
app, whether that engine sits beside the executable in a folder package or
inside it with `--static`, and `lumenc bundle --static` reads it for the
runtime it compiles from source. `lumenc run` always carries everything and
ignores this section.

An entry settles its capability outright. A capability the section leaves
out follows its own rule: most are carried when the app's sources (markup,
scripts, styles, this file) mention the builtins they answer, and the
development ones only when asked for here. A C++ or Python app's program is
not something the sources show, so for one of those every capability a
program could call is carried unless an entry here says otherwise. A Rust
app ships the engine its own cargo build linked, and packaging one with
this section set prints a line saying the section does not apply. A key
naming a capability the kit does not carry stops the package and lists what
it does.

When a package cannot link an engine for the app (no engine kit for this
release, another platform's package, a failed link), it carries the full
engine, and an entry here that turns a capability off stops the package
rather than being ignored. A capability left out while the app's sources
call into it is warned about when packaging, and the first call to each of
its builtins prints a warning when the app runs.

| Key | Carried by default when | Effect |
|-----|-------------------------|--------|
| `animations` | the app's sources mention `@keyframes`, `animation` or `animate(` | The keyframe engine: `@keyframes`, the `animation` properties and `animations::animate`. Without it they parse and do nothing on the desktop; transitions are not part of it and always run. |
| `http-fetch` | the app calls `fetch(` or `http(` | The HTTP client behind the scripts' `fetch()` and `http()` builtins. Without it both calls report the missing client. |
| `async` | the app calls a file-dialog builtin | The async bridge file dialogs resolve on; on macOS they do not open without it. |
| `os-filedialog` | the app calls a file-dialog builtin | The file dialogs. |
| `os-hotkey` | the app calls `register_hotkey` | Global hotkeys. |
| `os-notify` | the app calls `notify` | Notifications. |
| `os-tray` | the app calls `tray_icon` | The tray icon. |
| `os-launcher` | the app calls `open_url`, `open_path` or `reveal_path` | The URL and file launcher. |
| `os-power` | the app calls `keep_awake` | Sleep inhibit. |
| `os-lifecycle` | the app uses recent files, autostart or `single_instance` | Recent files, autostart, single-instance launch. |
| `os-crash` | every app | Crash handling: the panic hook, the fault handler, and the start of the `lumen-crash` helper. `[crash] enabled = false` turns it off at startup instead. |
| `render-gpu` | `[render] backend` is `gpu` or `auto` | The GPU renderer. |
| `render-cpu` | `[render] backend` is `cpu` or `auto` | The CPU renderer. |
| `window-winit-drag` | the app declares the `lumen-dock` module | Drags that cross the app's windows: tearing a dock tab off into a window of its own and dragging a window's tab back into a dock. Without it a tab drags within its window, and Move to new window and Dock back still work. |
| `mcp` | never; `mcp = true` asks for it | The introspection server. |
| `devtools` | never; `devtools = true` asks for it | The in-window devtools overlay. |

`bundle --static` maps the names it knows (`http-fetch`, `async`, `mcp`) to
the features it compiles with and ignores the rest.

The script host is a runtime module chosen by `[script] engine` or the app's
script files, not here. A package carries the host its compiled program runs
on: beside the engine on Linux and macOS, linked in on Windows and under
`--static`.

## [web]

What `lumenc web` needs that only a site has. The rest of the file still
describes the app: `[window] title` is the documents' title, `[app]` gives the
entry file and the locale, `[pages]` the page set, `[asset_roots]` where an
asset comes from, and `[script] engine` which language the app's code is in.

`[capabilities]` does not apply. A site loads one prebuilt runtime that ships
with the toolchain, so there is nothing per-app to compile or trim.

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `out_dir` | string | `dist/web` | Where the site is written, relative to the app directory unless absolute. |
| `base_path` | string | `/` | URL prefix the site is served under. Every link and asset reference hangs off it. |
| `url` | string | none | Absolute site URL. The canonical link, the social metadata, the `hreflang` links and the sitemap need an address; without `url` or `canonical` they are left out. |
| `description` | string | none | Description any page without one of its own carries. |
| `og_image` | string | none | Image for social previews, relative to the site root or absolute. |
| `canonical` | string | `url` | Absolute URL the pages declare as canonical, for a site published at more than one address. |
| `locales` | array of BCP-47 tags | the app's locale | Emit the site in each locale. `render = "static"` and `render = "csr"` write one document tree per locale; `render = "ssr"` writes none and a render answers in the locale the request asks for. |
| `default_locale` | BCP-47 tag | `[app] locale`, else `en-US` | Which of the emitted locales is served from the site root; the others sit under `/<tag>/`. This picks a tree, not a fallback: what a missing key resolves to is [`[app] fallback_locale`](#app). |
| `skin` | string | `[skin] name`, else `default` | Skin the site is styled with. `auto` is not read here: it means the machine's own OS, and a site is served to every OS. |
| `css` | `"sheet"`, `"computed"` | `sheet` | `sheet` emits the stylesheet the app was written with. `computed` writes the values Lumen's cascade resolved onto each element instead, which answers what Lumen resolved but loses states, media queries and anything created later. |
| `widgets` | `"semantic"`, `"verbatim"` | `semantic` | Which shape a widget the parser built out of smaller elements is emitted as. Today both emit the parts. |
| `render` | `"static"`, `"csr"`, `"ssr"` | `csr` | Where a page's document comes from. `csr` writes it, along with the runtime, the compiled app and the manifest the pages load. `static` writes it and nothing to run it. `ssr` writes what a render needs and no documents: a page is produced for the request that asks, by `lumen-server`, by `lumenc web --serve` while developing, or by a server built on `lumen-ssr`. Every value writes the whole markup tree, so a reader and a crawler get the same document. |
| `runtime` | bool | what `render` implies | Whether the documents carry the browser runtime. `render = "static"` already means `false` and `render = "csr"` already means `true`, so saying the opposite alongside either is refused, naming the value that means it. `render = "ssr"` is the one that leaves the question open: with `false`, a page is produced for the request that asks and carries no wasm and no boot script, so it is read and never taken over. |
| `prerender` | `"seeds"`, `"run"`, `"none"` | `seeds` | Where the state the pages are rendered with comes from. `seeds` uses `[web.seed]` and the defaults the markup declares; `run` starts from those and then runs the app during the build, writing each page with the state it settles into; `none` renders the markup alone. `run` with `render = "ssr"` is refused: a rendered page settles its own state per request. |
| `hash_assets` | bool | `false` | Add a content hash to asset file names. Not applied yet. |
| `debug_attrs` | bool | `false` | Write the extra `data-lm-*` attributes naming what an element came from. Not written yet. |
| `menubar` | `"omit"`, `"nav"` | `omit` | What an app menu bar becomes in a document. |
| `sitemap` | bool | on when the site has an address | Write `sitemap.xml`: every page that asks to be indexed, in every locale, each entry carrying when its sources last changed and an `hreflang` link to the same page in the site's other languages. The URLs are built from `canonical`, else `url`; with neither, no file is written. |
| `robots` | bool | on when a sitemap is written | Write `robots.txt`: it allows every crawler everything and names the sitemap when one was written. It carries no `Disallow` for a page with `index = false`, because a crawler that does not fetch a page never reads the tag that keeps it out of an index. Set it to write the file with no sitemap to name, or unset it to ship your own. |
| `host` | `"static"`, `"netlify"`, `"vercel"`, `"apache"`, `"nginx"` | `static` | Where the site is deployed. A named host also gets the file that makes it serve a deep path with a 200 (`_redirects`, `vercel.json`, `.htaccess`, `nginx.conf`); `static` relies on the emitted `404.html`, which every host serves. Under `render = "ssr"` no rewrite file is written, because a render answers a deep path itself. |
| `navigation` | `"soft"`, `"hard"` | `soft` | How the app moves to another page of the same site, from a link or from a script. `soft` swaps the page in place with the app still running, puts that page's own URL in the address bar, and wires the browser's back and forward buttons to the site. `hard` loads each page as its own document, the same as an ordinary site: a link and a script's `page()` call both load the target document as a new history entry, and `page_back()` and `page_forward()` step the browser's history. Under `hard` script state does not carry from one page to the next. A single-file app ignores the key: `page(path)` swaps its one page in place with the rest of the path on `route.segment`. |

```toml
[web]
out_dir   = "dist/web"
base_path = "/"
url  = "https://example.com"
host = "netlify"
locales = ["en-US", "de-DE"]

[web.seed]
count = 3
greeting = "Hello"

[[web.seed.todos]]
id    = "1"
title = "write it down"

[web.pages.settings]
title = "Settings"
description = "Everything you can change"
index = false
```

`[web.seed]` gives the signals the pages are rendered with, and the same
values are handed to the runtime so it starts where the page left off. A value
is a string, a number or a boolean. A name written as `[[web.seed.<name>]]`
instead is an array signal: each entry is one row, its keys are the fields a
`<for>` row template reads, and the values are strings. A `<for each="<name>">`
is emitted with those rows in it, and an element bound to a seeded signal with
`bind-text`, `bind-checked`, `bind-value` or `bind-disabled` is emitted showing
that value. A seeded signal beats the default the markup beside the binding
would have set, and a script that publishes the signal itself beats both.
`[web.pages.<key>]` sets one page's `title` and `description`, which fall back
to the site's, and `index`, which defaults to true. A page with `index = false`
carries `<meta name="robots" content="noindex">` and is left out of the
sitemap; it keeps its canonical, Open Graph and `hreflang` metadata.

`[web.ssr]` is what the app allows a render to reach when its pages are
rendered per request. It is the app's policy, so a build writes it into
`lumen.site.json` and a server built on `lumen-ssr` applies it; where the
server listens and how many processes it runs are the server's settings.
Only a build with `render = "ssr"` writes that file, so `lumenc web` warns
when `[web.ssr]` is set and the pages are rendered any other way.

| Key | Type | Default | Effect |
|-----|------|---------|--------|
| `allow_hosts` | array of strings | empty | Hosts a render may ask for data, by name, without scheme or port. A render reaches no host that is not listed, which is what keeps a visitor's request from making the server fetch an address of the visitor's choosing. Write an IPv6 address without brackets. An entry carrying a scheme, a port, a path or user information is a parse error, because it would match no request. |
| `max_requests` | integer | the renderer's default | How many requests one render may make. |
| `headers` | array of strings | empty | Request headers the app may read beyond the ones every render allows, such as `authorization` or `cookie`. A name that is not an HTTP header name is a parse error. |

```toml
[web.ssr]
allow_hosts = ["api.example.com"]
headers = ["authorization"]
```

See [the web guide](../guides/web.md) and
[rendering on a server](../guides/server-rendering.md).

## [dependencies]

The runtime capabilities the app declares, brought in at startup. A name is
answered by a module the binary was built with, or by a library beside the
app; one table covers both runtime kinds, and the kind is detected at load
from the symbols the file exports, never declared:

- A [runtime module](../contributing/plugins.md#runtime-modules): an
  engine-locked Rust dylib with full ECS reach. Its entries carry the name
  the table key gives it, so a module found under another name is not
  loaded.
- A [portable plugin](../contributing/plugins.md#portable-plugins)
  (`lumen_plugin_v1`): a C-ABI library offering script functions, language
  preludes, and events.
- A candela script library: `.cdl` sources the app's own scripts import. It
  is not a library the engine opens; it compiles into the app.
A module may also have a [web half](web-addons.md): a `web/` directory under
its root holding a `lumen-addon.toml` and the JavaScript module it describes.
A web build takes the web half in place of the library, since a browser
cannot open one: a site loads it beside the runtime. The descriptor is the
module's script surface on every target, so every compile, `lumenc check` and
the desktop builds included, declares its functions to the app's scripts
under its namespace; its `[[element]]` entries say what HTML each of the
module's tags becomes in a page. A desktop run binds those functions to the
ones the loaded library registers. A module's root is the directory a `path`
source names, the package a `version` source resolved to, or the toolchain's
copy of a `bundled` one.

A module without a web half has no `lumen-addon.toml`, so a desktop compile
(`lumenc check`, `lumenc build`, `lumenc package`) installs it the way
`lumenc run` does, with no window, and declares the functions it registers.
While the program compiles each of them answers the zero of its return type,
so the check's run of `main` does none of the module's work. Of the
first-party modules that is `lumen-audio`. `lumenc web` refuses such a
module, so an app that declares one for its web build is checked for the
desktop only.

One table entry per module; the key is its name.

```toml
[dependencies]
lumen-audio = { bundled = true }
lumen-canvas = { bundled = true }
lumen-storage = { bundled = true }
markdown-widgets = "1.2"
shape-tools = { path = "modules/shape-tools", config = { units = "mm" } }
```

The first-party modules ship with the toolchain, so `bundled = true` is all
they need; see [runtime modules](../getting-started/install.md#runtime-modules)
for getting them onto a machine:

| Module | What it adds | Config |
|--------|--------------|--------|
| `lumen-audio` | The whole audio surface, from the `audio_*` script functions to the playback backend behind them. | |
| `lumen-browser` | The [`browser` namespace](scripting-candela.md#browser): popups and their messages, sharing, downloads, the leave-page prompt, media queries, a file picker, fullscreen. Browser only: on the desktop each call raises. | |
| `lumen-canvas` | The [`<canvas>`](tags.md#canvas) element and the [`canvas` namespace](scripting-candela.md#canvas) that draws on it, with the app's renderer on the desktop and Canvas 2D in a page. | `region_cap`, `buffer_pixel_cap`, `buffer_count_cap` |
| `lumen-commands` | The [`<commands>`, `<command>` and `<command-palette>`](tags.md#commands-command-and-command-palette) elements, `<menuitem command>`, and the [`commands` namespace](scripting-candela.md#commands): named actions with keyboard shortcuts, menu items that run them, a command palette, and key bindings the user changes. In a page, the same in JavaScript, with the bindings in local storage. | `persist` (`"auto"`, the default, keeps the user's key bindings in `keymap.json` in the app's data directory; `"none"` keeps them for one run) |
| `lumen-cookie` | The [`cookie` namespace](scripting-candela.md#cookies): the page's cookies in a web build, and on the desktop a cookie jar that `http()` and `fetch()` requests carry and fill. | |
| `lumen-dock` | The [`<dock>` and `<dock-panel>`](tags.md#dock-and-its-panels) elements and the [`dock` namespace](scripting-candela.md#docks-and-windows): tab stacks in resizable splits, panels popped out into windows of their own and docked back, dialog windows, and the arrangement kept between runs. In a page, the default layout with tabs that switch. | `persist` (`"none"` or `"auto"`: keep the arrangement in the app's data directory), `layout-version` (an integer; a kept arrangement saved under another one is set aside), `window-close` (`"dock"` or `"hide"`: what closing a window of panels does with them), `keys` (`false`, or a table rebinding `next-stack`, `prev-stack`, `next-window`, `prev-window`, `next-tab`, `prev-tab`, `maximize`, `restore`, `close-tab` to chords such as `"Ctrl+F6"`, written as a [`<command>`'s `keys`](tags.md#commands-command-and-command-palette) are; `""` turns one off) |
| `lumen-js` | The [`js` namespace](scripting-candela.md#javascript): the page's own JavaScript, modules loaded at run time, DOM events. Browser only: on the desktop each call raises. | `allow` |
| `lumen-keyring` | The [`keyring` namespace](scripting-candela.md#keyring): secrets kept in the operating system's credential store, named by account. Desktop only: in a page each call raises. | `service` (the service the secrets are kept under; defaults to the app's id) |
| `lumen-qrcode` | The [`<qr-code>`](tags.md#qr-code) element: a QR code of its `value`, drawn as vector shapes and coloured by CSS, on the desktop and in a page. | |
| `lumen-speech` | The [`speech` namespace](scripting-candela.md#speech): text read aloud through the system's voices, with start and end events. The browser's SpeechSynthesis in a page. | |
| `lumen-storage` | The [`storage` namespace](scripting-candela.md#storage): text under text keys that lasts across runs, and a set that lasts one run. Local and session storage in a page, a file in the app's data directory on the desktop. | |
| `lumen-surface` | The [`<surface>`](tags.md#surface) element and the [`surface` namespace](scripting-candela.md#surfaces): frames another renderer draws on the GPU, shown in place with no copy, and input sent back to it. Needs the GPU renderer; a placeholder in a page. | `pacing` (`"paced"` or `"free"`), `stall_timeout` (milliseconds): what an element that does not say gets |
| `lumen-svg` | The `<svg-view>` element and the [`svg` namespace](scripting-candela.md#svg) that draws SVG markup into it. Browser only: on the desktop the element shows its fallback content and each call raises. | |
| `lumen-video` | The [`<video>`](tags.md#video) element and the [`video` namespace](scripting-candela.md#video): video files played with HTML's attributes, script functions and events, drawn in place with themeable controls. Decodes with the system's GStreamer on Linux; in a page it is the browser's own `<video>`. | `audio` (`false` keeps every video silent) |
| `lumen-websocket` | The [`ws` namespace](scripting-candela.md#websockets): WebSocket connections named by key, text frames, events for open, message, close and error. | |

Files, child processes, downloads and archives are not modules: a candela
script imports them from candela's standard library (see
[the standard library](scripting-candela.md#the-candela-standard-library)).

A module with a web half ships it with the toolchain too, so `bundled = true`
serves a web build the same way.

A build that compiles a declared module in answers the name from that copy
and opens nothing. A name it neither compiles in nor can open beside a shared
engine is skipped with a notice.

Each entry declares exactly one source:

| Key | Type | Effect |
|-----|------|--------|
| `bundled` | `true` | The library ships with the toolchain; the runtime looks beside the running engine (the executable's directory, then `LUMEN_LIB_DIR`, then a `modules/` directory beside either). |
| `version` | string | A requirement on a [registry package](#registry-packages), in cargo semantics (`"1.2"` means `^1.2`). Every compile path resolves it and downloads what it resolves to; the runtime never fetches or resolves one itself, it only loads what was resolved or already staged in a `modules/` directory, and fails with a banner otherwise. A bare string value (`name = "1.2"`) is shorthand for this key. |
| `path` | string | A built library, relative to the app directory unless absolute. Without an extension the platform spellings are probed (`lib<m>.so`, `lib<m>.dylib`, `<m>.dll` - the Windows spelling matters for portable plugins, the kind that loads there - plus the underscored variants cargo produces for a hyphenated name). When the path is a directory, that directory is the module's root; otherwise the root is the directory the library is in. The root holds the module's `lumen-module.toml`, and its web half, when it has one, is the `web/` directory under it. |
| `config` | table | Handed to the library verbatim at install. A web half's JavaScript module receives it as an object, the second argument of its `install`. |

Declaring a module is all an app writes: the markup tags it brings come with
it. Every module ships a `lumen-module.toml` at its root that lists them, and
every compile reads it before it parses the markup, without loading the
module: `lumenc run`, `build`, `check`, `package`, `web`, and a hot reload
alike. A bundled module's file ships with the toolchain, beside its web half.
A declared module whose `lumen-module.toml` cannot be found stops the build
with an error naming the module. There is no `tags` key on an entry; one left
in `lumen.toml` is an error saying to remove it. The file's format is in
[module descriptors](../contributing/plugins.md#module-descriptor).

The table is unordered, so entries load in sorted-name order; where an entry
sits in the file carries no meaning.

Each kind carries its own handshake, verified at load. A runtime module read
off disk is version-locked to the exact engine build it was compiled against
and opens only on Linux and macOS, into a dynamically linked engine; a module
compiled into the executable has nothing to verify and answers on every
platform. Windows only has the second shape. `lumenc package --static`
produces it, compiling in the declared modules that ship with the toolchain
(`bundled = true`), so a Windows package of an app declaring one is that one;
a runtime module from a `path` or `version` entry stops the package with an
error there, because neither shape can carry it. A portable plugin is checked
against the plugin ABI version and the script wire version, and loads on every
desktop platform, static builds included, so every package carries one from
any source. `lumenc package` tells the two apart by the library's export
table: a library exporting `lumen_plugin_v1` is a portable plugin. Any failure - a missing file, a failed handshake, a
library exporting neither entry symbol (the banner names both; a compiler
plugin is pointed at [`[[plugins]]`](#plugins)) - is an unmissable stderr
banner naming the entry and the reason, and the app starts without it. One
case is quieter: a runtime module a statically linked build neither compiled
in nor can open is skipped with a single stderr line rather than the banner,
because that is a property of how the binary was put together; the line
points at `lumenc package --static`, which compiles the declared modules in.
The modules Lumen ships are not in that case: `lumenc run` carries them, so
an app declaring one runs with it during development on every platform.
`lumenc bundle --static` says the same thing at build time, naming the
declared modules. `lumenc web` refuses an app whose web build depends on a
module with no web half, because a browser cannot load its library; declare
such a module under
[`[target.desktop.dependencies]`](#targetweb-and-targetdesktop) to keep it
out of the site. A candela package is script source, so it travels to the web
like the app's own scripts.

A desktop build reads only a web half's descriptor, for the functions and
elements it declares; the library is what runs. A module that has a web half
and no library is for pages alone: declared for the desktop, the app compiles
against its descriptor, then the module fails to load with a banner that says
so, and the script's calls into it have nothing to bind to.
Declare it under `[target.web.dependencies]`. The first-party modules that
reach only what a browser has (`lumen-js`, `lumen-browser`, `lumen-svg`) ship
a desktop library whose functions raise
`<namespace>::<function> runs only in a browser` in the script that calls
one, so a script using them compiles and runs on every target. The other way
round, `lumen-keyring` reaches what only the desktop has, and in a page its
functions raise `keyring::<function> runs only on the desktop`.

A declared library is native code loaded into the app's process, the same
trust model as [`[[hooks]]`](#hooks). A `permissions` key is reserved and
rejected; capability declarations are not supported yet. `git`, `rev`, and
`registry` sources are reserved and rejected the same way.

## [target.web] and [target.desktop]

What a build for one target adds. Each may carry a `dependencies` table of
the same shape as [`[dependencies]`](#dependencies), laid over it for that
target's builds: an entry of the same name replaces the shared one whole, and
the rest of both tables apply.

```toml
[dependencies]
lumen-storage = { bundled = true }

[target.web.dependencies]
echo = { path = "modules/echo" }

[target.desktop.dependencies]
shape-tools = { path = "modules/shape-tools" }
```

`lumenc web` builds for `web`. `lumenc run`, `build`, `bundle`, `package` and a
compiled app's runtime build for `desktop`. `lumenc check` accepts the markup
of both and compiles the scripts once for each, and `lumenc fetch`, `update`
and `add` resolve the registry packages of both.

Use it to keep a module with only a web half out of a desktop build and one
with only a library out of a site. A script that calls a module declared for
the web alone does not compile for the desktop, since the desktop build has no
such function; put the call behind `@cfg(web)` so only the web build compiles
it. See
[code for one target](scripting-candela.md#code-for-one-target).

`web` and `desktop` are the targets there are; any other name under
`[target]` is a parse error.

## Registry packages

A `version` source in `[dependencies]` or [`[[plugins]]`](#plugins) names a
package published to the registry at `reg.lumenfx.dev`. `lpm` is the client
that resolves those requirements and downloads what they resolve to; every
compile path runs it before it compiles, so nothing has to be fetched by
hand. See the [CLI reference](cli.md#add) for `add`, `remove`, `fetch`, and
`update`.

A package declares the platform it is for, and the table that named it says
what the app wants it for:

| Platform | Table | What it is |
|----------|-------|------------|
| `lumen` | `[dependencies]` | A runtime module or a portable plugin, told apart at load by the symbols it exports. A web build reads its web half from the package's `web/` directory; a package with a web half and no library is for pages alone. |
| `lumen` | `[[plugins]]` | A compiler plugin, opened while the app compiles. |
| `candela` | `[dependencies]` | A script library. Its `.cdl` sources become an import root under the declared name, so `import "shapes";` in the app's script reads the package and its functions are called as `shapes::area(...)`. |

A package for any other platform is an error naming both the package and the
platform.

A package can require a version of what runs it. A `lumen` package's
requirement is checked against this `lumenc`'s Lumen version, and a `candela`
package's against the candela `lumenc` compiles scripts with, so a package
that needs a newer one fails to resolve with a message naming the version it
needs.

Windows is the one gap: an engine-locked runtime module from the registry
does not load there, because there is no shared engine for one to load into.
Portable plugins, compiler plugins, and candela packages work everywhere.

### lumen.lock

`lpm` writes `lumen.lock` beside `lumen.toml`, recording the exact version
every requirement resolved to. It is format version 2, and `lumenc` never
reads or writes it: the file belongs to `lpm`.

Commit it. A build from a fresh clone then resolves to the versions the lock
names rather than to whatever is newest, which is what makes two machines
build the same app. `lumenc update` is how a pin moves; editing the lock by
hand is not.

## [[hooks]]

Build and setup commands the app declares for itself. Each `[[hooks]]` entry
is one command.

| Key | Type | Required | Effect |
|-----|------|----------|--------|
| `when` | `"prebuild"`, `"prerun"` | yes | Trigger point. |
| `run` | string | yes | The command line. Must not be empty or whitespace-only. |
| `os` | `"linux"`, `"macos"`, `"windows"` | no | Restricts the hook to one platform. Absent runs everywhere. |
| `inputs` | array of strings | no | Files the command reads. Used only for the staleness check. |
| `outputs` | array of strings | no | Files the command produces. Used only for the staleness check. |

```toml
[[hooks]]
when    = "prebuild"
os      = "linux"
run     = "mkdir -p lib && cc -shared -fPIC -O2 -o lib/libmargin_md.so margin_md.c"
inputs  = ["margin_md.c"]
outputs = ["lib/libmargin_md.so"]
```

The output lands in `lib/`, the directory a script's `dylib` import loads
shared libraries from (see
[the project layout](../getting-started/project-layout.md)).

`prebuild` hooks fire for `lumenc run`, `build`, and `bundle`. `prerun` hooks
fire for `lumenc run` only, after every `prebuild` hook. `lumenc check` never
runs hooks.

Matching hooks run in declaration order with the app directory as the working
directory, through `sh -c` on Linux and macOS and `cmd /C` on Windows. A hook
that exits non-zero aborts the command; later hooks do not run.

A hook is skipped when both `inputs` and `outputs` are non-empty, every listed
file exists, and every output is at least as new as the newest input. A hook
missing either list, or one whose listed files are not all on disk, always
runs.

Hooks run shell commands read from a file in the app directory, the same trust
model as a Cargo build script. `lumenc run --no-hooks` skips them.

An unknown `when` or `os` value, or an empty `run`, is a parse error naming
the offending value.

## [[plugins]]

Compiler plugins the app declares. Each entry is one plugin; entries run in
declaration order on every compile path (`run`, `build`, `check`, `package`,
`web`). See [authoring compiler plugins](../contributing/plugins.md#compiler-plugins)
for what a plugin can do.

| Key | Type | Required | Effect |
|-----|------|----------|--------|
| `name` | string | yes | Plugin name; the loaded library must report the same one. |
| `version` | string | one source | A requirement on a [registry package](#registry-packages), in cargo semantics (`"1.2"` means `^1.2`). Fetched before the compile and pinned in `lumen.lock`. |
| `path` | string | one source | A built cdylib, relative to the app directory (absolute paths work too). Without an extension the platform spellings are probed (`lib<p>.so`, `lib<p>.dylib`, `<p>.dll`, plus the underscored variants cargo produces for a hyphenated name). |
| `config` | table | no | Handed to the plugin verbatim; a key the plugin does not read produces no diagnostic. |

```toml
[[plugins]]
name    = "markdown"
version = "1.2"
config  = { flavor = "gfm" }

[[plugins]]
name = "local-dev"
path = "plugins/local-dev"
```

Declare exactly one source per entry. `git`, `rev`, and `registry` sources
are not supported yet and error saying so, and a `permissions` key is
rejected the same way: a plugin is native code running in the compiler's
process, the same trust model as a build script.

A `version` source resolves to a prebuilt, per-platform cdylib the registry
publishes, downloaded before the compile that needs it and pinned in
[`lumen.lock`](#lumenlock). `lumenc add markdown --plugin` writes the entry
and resolves it in one step. The C library resolves nothing in the registry.
An app it loads from source (`lumen_app_new`, which is how a C++ or Python
app starts) looks for a `version` plugin in each directory listed in
`LUMEN_PLUGIN_DIR`, then in the `plugins/` folder `lumenc package` stages
beside the executable, and refuses one found in neither, naming it. Run a
Python app from source with `lumenc run`, which resolves its registry plugins
through `lpm` and sets `LUMEN_PLUGIN_DIR` to where `lpm` keeps them. `lumenc
run` builds a C++ app without starting it, so a C++ program you launch
yourself needs `LUMEN_PLUGIN_DIR` set or a `path` source. A packaged app
needs neither; see [Apps written against an
SDK](../guides/packaging.md#apps-written-against-an-sdk).

Unlike `[[hooks]]`, plugins also run under `lumenc check`, so the tree being
validated is the tree a build produces; emit outputs are discarded there,
though a `version` source may still write `lumen.lock`. A plugin is native
code loaded into the compiler's process, the same trust model as a Cargo
build script.

## [signals]

An optional typed schema for the app's signals, read by
`lumenc lint --signals`. Nothing else consumes it, and a missing entry is not
an error; it downgrades the lint severity.

Each key maps a signal name to a type: `i64` (also `int`, `integer`), `f64`
(also `float`, `number`), `bool` (also `boolean`), `string` (also `str`,
`text`), `color`, `vec2`, `array`, or `object` (also `map`). An unknown type
is a parse error.

A value can also be a table. An inline table with no `type` key is an object
whose entries are its field types. An explicit `type = "array"` or
`type = "object"` with a `fields` table types the record at the leaf.

There is no `signal_set_string`; `signal_set` is already the typed write for
a `string`-declared signal, so the lint's `untyped-write` finding does not
fire on it.

```toml
[signals]
count = "i64"
theme = "string"
user = { name = "string", email = "string" }

[signals.users]
type = "array"
fields = { id = "i64", name = "string", email = "string" }
```
