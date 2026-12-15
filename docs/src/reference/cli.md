# lumenc command reference

`lumenc` is the Lumen command line tool: it runs apps, checks them, compiles
them ahead of time, scaffolds new ones, and drives a running app for
automation.

```
lumenc <command> [arguments]
lumenc --help
lumenc --version
```

## Exit codes

| Code | Meaning |
|------|---------|
| 0 | Success. |
| 1 | The command ran and failed (parse error, I/O error, lint findings, no match). |
| 2 | Usage error: unknown command, missing argument, bad flag value. |

`lumenc --help`, `-h`, and `help` print usage and exit 0. `lumenc --version`
and `-V` print `lumenc <version>` and exit 0. An unknown command prints usage
on stderr and exits 2.

Every subcommand answers `--help` and `-h` with its own usage block and exits 0,
for example `lumenc run --help`. A bare `help` is not a subcommand flag, so
`lumenc new help` still scaffolds a directory named `help`.

## run

```
lumenc run <dir> [--profile chrome|tracy|stderr]
                 [--headless [--size WxH] [--dpr N] [--ticks N]
                             [--monitors LIST] [--positioning=on|off]
                             [--toplevel-drag]]
                 [--artifact <file>] [--assets <file.lpak>] [--no-hooks]
                 [--offline]
```

Runs the app in `<dir>`. The directory must contain `src/main.lmn` unless
`--artifact` is given; `src/main.css` is optional.

| Flag | Value | Default | Effect |
|------|-------|---------|--------|
| `--profile` | `chrome`, `tracy`, `stderr` | `[profile] mode`, else off | Installs the tracing profiler. `chrome` writes `lumen-trace.json` in the current directory; `tracy` connects to a running `tracy-profiler`; `stderr` prints per-system spans live. |
| `--headless` | - | off | Runs the whole pipeline (layout, rendering on the app's `[render] backend`, scripting, MCP, screenshots) with no window. Subsystems that only make sense for a person at a window stay idle; the audio module, for one, opens no output device. |
| `--size` | `WxH` | `[window] size`, else `960x720` | Logical viewport size. Requires `--headless`. Zero dimensions are rejected. A size saved by `[window] remember_state` never applies to a headless run. |
| `--dpr` | positive number | `1.0` | Scales the offscreen render target; screenshot pixels are logical size times dpr. Requires `--headless`. |
| `--ticks` | integer | unbounded | Runs exactly N ticks, then exits through the graceful-close path. Requires `--headless`. |
| `--monitors` | comma-separated `WxH[@SCALE]` | one 1920x1080 monitor at `--dpr` | The virtual desktop the app's windows open on, monitors laid out left to right; `@SCALE` defaults to 1. A window takes the scale of the monitor it lands on, and the primary window opens on the first, so `--dpr` is ignored. Requires `--headless`. |
| `--positioning` | `on`, `off` | `on` | `off` ignores the positions windows ask for, places every window itself, and does not report where a window is, the way Wayland does. A window dragged across windows (a dock tab torn off) then does not follow the pointer and opens where the drop lands. Requires `--headless`. |
| `--toplevel-drag` | - | off | With `--positioning=off`, lets a dragged window follow the pointer, as a Wayland compositor with the toplevel-drag protocol (KWin, mutter) does. Requires `--headless`. |
| `--artifact` | path | none | Loads a precompiled `.lmna` artifact instead of parsing source. Disables hot reload. |
| `--assets` | path to a `.lpak` | none | Reads images, icons, sounds, and the font files `@font-face` names from a `lumenc bundle` archive, keyed by the path relative to `<dir>`. A path the archive does not carry falls back to disk. An unreadable archive exits 1. |
| `--no-hooks` | - | off | Skips the `prebuild` and `prerun` hooks. |
| `--offline` | - | off | Resolves the app's registry packages from what is already downloaded and never reaches the network. A package that has not been downloaded exits 1. |

Both `--flag value` and `--flag=value` are accepted for `--profile`,
`--size`, `--dpr`, `--ticks`, `--monitors`, `--artifact`, and `--assets`.

Without `--headless`, passing `--size`, `--dpr`, `--ticks`, `--monitors`,
`--positioning`, or `--toplevel-drag` is a usage error.

`run` executes the app's `[[hooks]]` entries: every `prebuild` hook, then
every `prerun` hook. See [lumen.toml](lumen-toml.md#hooks).

`run` resolves the app's [registry packages](lumen-toml.md#registry-packages)
before the app builds, and a requirement that does not resolve fails the run.
A module that resolves and then fails to load is a startup banner, and the
app runs without it. An
installed `lumenc` on Linux or macOS loads modules directly; one built from
source without the `dynamic-engine` cargo feature skips engine-locked
modules with a single stderr line (its capabilities are compiled in) and
still loads portable plugins.

If the directory is a Rust, C++, or Python SDK app (detected from its
contents, or declared with `[app] kind`), `run` hands off to `cargo`,
`cmake`, or the Python interpreter. A Rust or Python app takes `--headless`,
`--size`, `--dpr`, and `--ticks`: lumenc sets `LUMEN_HEADLESS` and the
matching `LUMEN_HEADLESS_SIZE`, `LUMEN_HEADLESS_DPR`, and
`LUMEN_HEADLESS_TICKS` on the process it starts, and the SDK's `App::run` /
`app.run()` runs headless with them (see
[Rust apps](../guides/rust.md#running-headless) and
[Python apps](../guides/python.md#testing)). Combining any handoff with
`--artifact` or `--assets`, or a C++ one with the headless flags, is a usage
error. For a C++ app, `run` configures and builds the CMake project into
`build/` and does not launch the program. For a C++ or Python app, lumenc
sets `LUMEN_LIB_DIR` to its own directory when the runtime library sits
there and the variable is unset. When a Python app declares a registry
[compiler plugin](lumen-toml.md#plugins), lumenc resolves it through `lpm`
first, the way `package` does, and sets `LUMEN_PLUGIN_DIR` to the
directories `lpm` keeps the plugins in, unless the variable is set already.

`--profile` needs a `lumenc` built with the `profiling` cargo feature, and
`--profile tracy` additionally needs `profiling-tracy`. A default build
reports this and exits 1.

Under `--headless`, SIGINT and SIGTERM (Ctrl+C, Ctrl+Break, or console close
on Windows) exit 0 through the graceful-close path.

## check

```
lumenc check <dir> [--offline]
```

Parses and validates the app without opening a window and without running
hooks. Declared compiler plugins do run, in check-only mode: the tree being
validated is the tree a build produces, and emit outputs are discarded. The
app's [registry packages](lumen-toml.md#registry-packages) resolve first,
which may write `lumen.lock`; a requirement that does not resolve exits 1.
`--offline` resolves from what is already downloaded.
Prints `<dir>: ok (N elements, script: yes|none)` and exits 0, or
prints the parse error and exits 1. A missing `<dir>` exits 2. An error names
the file and line it is on: for markup, the `.lmn` file, an `<include>`d one
included; for CSS, the sheet, an `@import`ed one included; for a script, the
script file, or the markup file for an inline `<script>` block.

The check covers the markup, the stylesheet, and every script, including the
`lmn!` markup blocks a candela script writes: a block with no single root, a
component element the script declares no function for, or a prop naming a
parameter that function does not have all fail here. So does markup naming a
component it cannot instantiate: a name no candela function declares, a name a
`<template>` already claims, or a component that reaches itself.

In a candela script the check reaches every function body `main` reaches, plus
the body of every function in the app's own script file that annotates all of
its parameters. A handler is the second kind, so a body error in one fails the
check instead of waiting for the event that runs it. See
[handler annotations](scripting-candela.md#event-handlers) for what a bare
parameter costs.

A candela script is checked once for each target, `web` and `desktop`, against
that target's dependencies and with that target's
[`@cfg` flag](scripting-candela.md#code-for-one-target) on. An error only one
target's build hits ends in `(in the web build)` or `(in the desktop build)`.
Both targets compile against the functions each module's
[web half](web-addons.md) declares. The desktop check also compiles against
what each module without a web half registers, and the web check is skipped
for an app that declares such a module for its web build, since
[`lumenc web`](#web) refuses it; [`[dependencies]`](lumen-toml.md#dependencies)
describes both.

A page does not yet provide the functions candela's own standard library calls
in a browser, such as the ones behind `std/http`
([#659](https://github.com/lumen-fx/lumen/issues/659)). Where those are the web
check's only failure, the check prints a warning naming them and the issue
instead of failing, so a desktop app that imports `std/http` passes.
[`lumenc web`](#web) still fails on such an app.

The desktop check compiles the scripts in full, so it needs the
[native libraries](scripting-candela.md#native-libraries) the scripts import,
and downloads them the way `run` does.

Where the app's own script loads a native library with a `dylib "name" { ... }`
block, the calls are checked against the signatures the block declares and the
library is not opened. So an app whose library a
[build hook](../guides/packaging.md#build-steps-your-app-needs) produces checks
before that hook has ever run. Four forms still need the built library at check
time:

- a block in a file the script imports rather than in the app's own script,
  including a file a [registry package](lumen-toml.md#registry-packages) brings
  in;
- a block that names its library by path rather than by bare name;
- a block whose library name is a namespace the app already declares, such as
  the runtime's own `lumen`;
- a block declaring an argument or return type other than `int`, `float`,
  `bool`, `string`, or `null`.

Build the library first, or run `lumenc build`, which runs hooks.

In a block read this way, every declared function answers the zero of its
declared type (`0`, `0.0`, `false`, the empty string, null) for the duration of
the check. A check runs the script's `main` once, so a verdict can turn on one
of those zeros: `100 / md_count()` fails a check on a division by zero that a
run never hits. Call sites are still checked against the types the block
declares.

Every command that compiles markup from source (`check`, `run`, `build`,
`package`) prints the parse-time findings to stderr as
`<severity> <file>:<line>:<col> [<kind>] <message>`, with a `hint:` line when
a fix is machine-applicable. Kinds: `unknown-attribute`, `boolean-attribute`,
`bare-interpolation`. They are advisory and never change the exit code; run
[`lumenc lint --signals`](#lint) for the stream a build can gate on.

Those commands also warn on stderr when a
[`[pages] include`](lumen-toml.md#pages) entry names a file that is not there:
the page is skipped and the exit code is unchanged.

## build

```
lumenc build <app_dir> <out.lmna> [--ui] [--no-hooks] [--offline]
```

Compiles the app ahead of time into a `.lmna` artifact: parses the entry
`.lmn` file and `src/main.css` once, runs the cascade, resolves asset and include
paths, bakes the script source, and records which engine runs each part of it.
A candela script is also compiled to bytecode and stored beside its source.
Prints the element count, the output path, and the artifact size.

The artifact carries every fragment the app declares, both the `<template>`
blocks in its markup and the `lmn!` blocks in its candela scripts, so the
compiled app instantiates them with no parser present.

Runs the app's `prebuild` hooks first unless `--no-hooks` is given. Declared
compiler plugins run as part of the compile; their emit outputs land under
`.lumen/generated/<plugin>/` in the app directory.

A multi-page app compiles whole: every page goes into the artifact behind the
gate that mounts it, together with the page set navigation resolves against.

An `<app_dir>` that is not a directory, a missing output path, or an extra
positional argument exits 2. For an SDK app the output path is ignored and the
native build tool runs instead, unless `--ui` is given.

`--ui` compiles the UI of an app of any kind to `<out.lmna>`, whatever
language its code is in, with image paths relative to the app directory so
the artifact travels with the executable. It accepts the elements a Rust app
brings in its own code: the modules its `Cargo.toml` links and the tags of
the `#[derive(Widget)]` widgets under its `src/`. A Rust app's build script
runs it (`lumenui_build::compile`).

Run the result with `lumenc run <dir> --artifact <out.lmna>`. See
[Packaging](../guides/packaging.md).

## add

```
lumenc add <name>[@<req>] [<dir>] [--plugin] [--config <k>=<v>]...
```

Declares a [registry package](lumen-toml.md#registry-packages) in
`<dir>/lumen.toml` and resolves it, so the app is ready to run. `<dir>`
defaults to the current directory. Comments, spacing, and key order in the
file are preserved.

| Flag | Value | Default | Effect |
|------|-------|---------|--------|
| `--plugin` | - | off | Declares a compiler plugin under `[[plugins]]` instead of a runtime dependency under `[dependencies]`. |
| `--config` | `<key>=<value>` | none | A key in the package's own `config` table. The value is read as TOML, so `7` and `true` keep their types and anything else is a string. Repeatable. |

With no `<req>`, the newest version the registry publishes is resolved and
written as the requirement. Adding a name the app already declares re-pins it
rather than declaring it twice; declaring one name in both tables exits 2.

```sh
lumenc add shape-tools
lumenc add markdown@1.2 --plugin --config flavor=gfm
```

## remove

```
lumenc remove <name> [<dir>]
```

Deletes the package's `[dependencies]` entry or its `[[plugins]]` entry and
re-resolves what is left. A name neither table declares exits 1.

## fetch

```
lumenc fetch [<dir>] [--locked] [--target <target>] [--offline]
```

Resolves every `version` source the app declares and downloads what they
resolve to, writing `lumen.lock`. Every compile path does this on its own;
run it alone when the download should be its own step, as in a CI job that
caches it.

| Flag | Value | Default | Effect |
|------|-------|---------|--------|
| `--locked` | - | off | Fails rather than changing `lumen.lock`. A lock that would move exits 1 and names `lumenc update`. |
| `--target` | a platform name | this machine's | Resolves for another platform, which is what `lumenc package --target` needs. An unknown name exits 2. |
| `--offline` | - | off | Uses what is already downloaded and never reaches the network. |

An app that declares no registry package says so and exits 0.

## update

```
lumenc update [<name>...] [--dir <dir>]
```

Re-resolves the app's registry packages against what the registry publishes
now and rewrites `lumen.lock`. With no names every declared package moves as
far as its requirement allows; with names, only those do. A name the app does
not declare exits 2.

## web

```
lumenc web <app_dir> [--out <dir>] [--base <path>] [--locale <tag>]...
                     [--render static|csr|ssr] [--prerender seeds|run|none]
                     [--runtime|--no-runtime]
                     [--no-hooks] [--lib-dir <dir>] [--strict] [--offline]
                     [--serve] [--port <n>] [--host <addr>]
                     [--allow-host <name>]...
```

Emits the app as a site. Compiles it exactly as `build` does, then writes the
stylesheet, every file the markup points at, and one HTML document per page
with the markup already in it. Prints how many pages it wrote and where.

A script that calls a function no page provides fails the build here rather
than in the browser: each script is checked against the functions the web
build declares before it compiles.

`--render` says where a document comes from:

- `static` writes the pages, the stylesheet and the assets. No compiled app,
  no manifest, no runtime, and no boot script in the documents.
- `csr`, the default, writes those and the compiled app, the compiled candela
  program where there is one, the manifest the browser runtime reads, and the
  runtime itself. The documents load them, and the runtime adopts the markup
  each page arrived with.
- `ssr` writes what a render needs and no documents: the stylesheet, the
  compiled app, the assets, the runtime files the documents load, and
  `lumen.site.json`, which names all of them and carries the page titles, the
  locales, the image sizes, the `[web.seed]` values and the `[web.ssr]`
  policy. A page is produced when it is asked for, by running the app for
  that request. `--serve` renders them on this machine; without it the
  directory is for [`lumen-server`](#lumen-server), or for a server you build on
  [`lumen-ssr`](../guides/server-rendering.md).

Every mode writes the whole markup tree, so a reader and a crawler get the
same document whichever one is set.

`--runtime` and `--no-runtime` say whether the documents carry the browser
runtime, which is a separate question from where they come from. `static`
already means `--no-runtime` and `csr` already means `--runtime`, so
contradicting either is refused and the message names the mode that means it.
`ssr` is the one that leaves it open: `--render ssr --no-runtime` produces a
page for the request that asks and puts no wasm and no boot script in it, so
the visitor reads it and nothing takes it over. The compiled app is still
written, because that is what the server renders from.

Runs the app's `prebuild` hooks first unless `--no-hooks` is given.

The entry page is written as `index.html` whatever it is keyed as, and a site
whose documents a build writes also gets a `404.html` holding the app with no
page selected, which is what a static host serves for a path that has no
document of its own.

| Flag | Effect |
|------|--------|
| `--out <dir>` | Where the site is written. Default: `[web] out_dir`, else `<app_dir>/dist/web`. |
| `--base <path>` | URL prefix the site is served under. Default: `[web] base_path`, else `/`. |
| `--locale <tag>` | Emit the site in this locale; repeat for more. The first is served from the site root and the rest from `/<tag>/`. Under `--render static` and `--render csr` each is a document tree; under `--render ssr` each is a tree a render answers in. Default: `[web] locales`. |
| `--render static\|csr\|ssr` | Where a page's document comes from: `static` and `csr` write it at build time, and `ssr` produces it for the request that asks. Default: `[web] render`. |
| `--runtime` / `--no-runtime` | Whether the documents carry the browser runtime. Refused against a `--render` mode that already says the opposite. Default: `[web] runtime`, else what `--render` implies. |
| `--prerender seeds\|run\|none` | Where the state the pages are rendered with comes from: `seeds` uses `[web.seed]` and the defaults the markup declares, `run` starts from those and then runs the app here, writing each page with the state it settles into, `none` renders the markup alone. `run` with `--render ssr` is refused, because a rendered page settles its own state per request. Default: `[web] prerender`. |
| `--no-hooks` | Skip the app's `prebuild` hooks. |
| `--lib-dir <dir>` | Directory holding `lumen-web.wasm` and `lumen-web.js`, instead of the published runtime. The web half of a `bundled` module is looked for under `modules/<name>/web/` here first. |
| `--strict` | Exit non-zero if the build printed any warning. |
| `--serve` | Serve the emitted site with `lumen-server --dev` on 127.0.0.1, which prints the address. Ctrl-C stops it. Under `--render ssr` every page comes from a render. |
| `--port <n>` | Port to serve on. Default 8787; `0` takes any free port and prints which. |
| `--host <addr>` | Address to listen on. Default 127.0.0.1. Any other address makes the site reachable from other machines, and the command says so. |
| `--allow-host <name>` | Let a render ask this host for data, on top of `[web.ssr] allow_hosts`; repeat for more. A render reaches nothing that is not named. Applies to `--render ssr --serve`, where it becomes `lumen-server --allow-host`; a build that renders nothing says so and ignores it. |

### Serving

`--serve` is for development. `lumenc` builds the site, then runs
[`lumen-server`](#lumen-server) on it with `--dev`, and waits for it: the
server's output is what you see, Ctrl-C stops the server, and `lumenc` exits
with the server's exit status. `--host`, `--port` and `--allow-host` become
the server's `--bind`, `--port` and `--allow-host`, and a site built without
`--render ssr` is served under its `--base` with `--base-path`. Run a site
anyone else uses with `lumen-server` without `--dev`, behind a reverse proxy.

`lumenc` looks for `lumen-server` in the directory holding the running
`lumenc`, where every release install puts it, then at the path in `$LUMEN_SERVER`,
then on `PATH`. When none has it, `--serve` fails, says where the site was
built, and names the three places.

Under `--render static` and `--render csr` it hands out the documents the
build wrote, the way a plain file server does. Under `--render ssr` the pages
come from a render and everything else comes from the directory, so the
stylesheet, the compiled app, the assets and the browser runtime are served
straight from disk while a page is being rendered. Every address a link in the
site produces reaches the page it names: `/settings.html` is the `settings`
page, and a path with no file behind it reaches the render too, so `/user/42`
is answered by the `user` page with `/42` on `route.segment`.

A process renders one request at a time, and requests for pages queue.
Serving more at once means more processes, which is what
`lumen-server --workers` runs; the reason is in
[Rendering on a server](../guides/server-rendering.md). A site emitted in
several locales is rendered in whichever of them the request asks for, by a
`/<tag>/` prefix on the path or by `Accept-Language`.

The browser runtime is looked up in this order: `--lib-dir`, the directory
holding the running `lumenc`, `$LUMEN_LIB_DIR`, then the download cache. When
none of them has both files, `lumen-web.tar.gz` is downloaded from
[the release this toolchain uses](#which-release-toolchain-files-come-from),
checked against the `sha256sums.txt` published with it, and unpacked into the
cache. It is one pair of files for every platform, so the cache holds it under
the release alone. A `--lib-dir` missing either file is answered rather than
fetched, since it already said which copy to use. A runtime that reads a
different compiled-app format than this `lumenc` writes exits 1 before anything
is written; see
[Which release toolchain files come from](#which-release-toolchain-files-come-from).

A warning does not stop the build. The build warns when an asset lives outside
the app directory, when a link names no page, when a script is in a language
the browser cannot run, when the skin would otherwise be chosen by whichever
machine built the site, and when the browser runtime cannot be found. It warns
when `--allow-host` names a host and nothing here renders a page, and when
`[web] host` names a rewrite file a rendered site has no use for. Under
`--prerender run` it also warns when an app is still changing when its budget
runs out, when it asks for an address the build will not fetch, when it calls
a module's [web half](web-addons.md), which runs only in a browser, when
the same page settles differently on a second run, and when the app changed the shape
of the tree while it ran, which leaves what it wrote onto its nodes out of
the document.

Everything the site says about itself - its address, description, social
image, host, locales - is `lumen.toml`'s `[web]` section. See
[the web guide](../guides/web.md) and
[`[web]`](lumen-toml.md#web).

A missing `<app_dir>`, an unknown flag, or a mode neither `--render` nor
`--prerender` has exits 2. `--render ssr` together with `--prerender run`
fails the build: a page is written with the state a run settled into here, or
with the state the app settles into for the request, and not both. So does a
runtime setting that contradicts the `--render` mode. Only a markup app can be
emitted as a site, and not one whose web build depends on a module with no
[web half](web-addons.md), whose library a browser cannot load: its
[`[dependencies]`](lumen-toml.md#dependencies) with
[`[target.web.dependencies]`](lumen-toml.md#targetweb-and-targetdesktop) laid
over them. A candela package is script source and compiles into the app, so an
app that depends on one emits as a site like any other, and each module's web
half is copied into the site under `addons/<name>.<hash>/`. The web half of a
`bundled` module is looked for under `modules/<name>/web/` in `--lib-dir`, the
directory holding `lumenc`, then `$LUMEN_LIB_DIR`. A web half whose descriptor
is refused fails the build, naming the module.

## package

```
lumenc package <app_dir> [<out_dir>] [--name <name>] [--target <target>]
                         [--lib-dir <dir>] [--static] [--zip] [--no-hooks]
                         [--offline]
```

Assembles a folder that runs on a machine with no Lumen installation: the app
executable, the Lumen runtime library, `lumen.toml`, and every other file from
`<app_dir>` at the same relative path. Dotfiles, the output directory, `<app_dir>/dist/`, and the app's build inputs
and build tree are skipped; compiler-plugin outputs under `.lumen/generated`
are the one dot-prefixed tree that ships. Prints one line naming the executable it wrote and
how many app files travelled with it.

For a markup app the executable is the launcher with the compiled app inside
it, and the markup, stylesheet, and scripts are compiled in rather than copied,
so `src/` does not travel. A multi-page app packages whole, routing included.

For an SDK app the app's own toolchain builds it first, exactly as `lumenc
build` would, and the folder is assembled around what that produced:

| Kind | Executable | Detected from |
|------|-----------|---------------|
| Rust | the binary `cargo build --release` reports | `Cargo.toml` depending on `lumenui` |
| C++ | the executable in the CMake build tree | `CMakeLists.txt` |
| Python | the one `pyinstaller --onefile` writes | a `.py` importing `lumen` |

`[app] kind` in `lumen.toml` overrides detection. An SDK app's markup,
stylesheet, and scripts are read at run time rather than compiled in, so those
files travel with it. A C++ build that produced several executables packages
the most recent and names the rest.

| Flag | Value | Default | Effect |
|------|-------|---------|--------|
| `<out_dir>` | path | `<app_dir>/dist/<name>` | Where the folder is written. Created if missing; existing files are overwritten. |
| `--name` | string | the app directory's name | Names the executable, and the default output directory. |
| `--target` | see below | this machine's platform | Packages for another platform. |
| `--lib-dir` | path | none | Directory holding the launcher stub and the runtime library to use, instead of looking them up. |
| `--static` | - | off | Links one executable holding the engine and the app's declared runtime modules, instead of assembling a folder of shared libraries. |
| `--zip` | - | off | Also writes `<out_dir>.zip`, holding the folder itself. |
| `--no-hooks` | - | off | Skips the `prebuild` hooks. |

Targets are `linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`,
and `windows-x86_64`. An unrecognised name exits 2 and lists the ones that
exist. Any host can package a markup app for any of them, because that is file
assembly rather than compilation. For an SDK app the target triple goes to that
app's own toolchain: a Rust app on the published `lumenui` builds only for
the machine it is built on, because its prebuilt engine carries proc-macro
libraries for that machine, so its build stops with that message and the app
is packaged on a machine of the target platform instead; a C++ app needs `CMAKE_TOOLCHAIN_FILE` pointing at a
toolchain file for that platform and exits 1 without one, and a Python app is
frozen against the interpreter doing the freezing and exits 2 for any target
but this machine's.

A Rust app has the engine linked into its executable on every platform, from
the release's prebuilt engine, so no runtime library travels beside it. For
the same reason it cannot carry a runtime module, which loads only into a
shared engine: a Rust app that declares one exits 2 naming it. A portable
plugin travels in `modules/` as for any other kind. The build is the
release's pinned compiler, the one the app's `rust-toolchain.toml` names.

On Linux and macOS every other kind carries the shared runtime: the
runtime library there links `liblumen_engine`, so the engine and the Rust
standard library from the toolchain travel beside it. A toolchain without
them (an older release, a static build behind `--lib-dir`) still packages -
its runtime library needs nothing beside it - unless the app declares a
runtime module, which exits 1 naming the gap, because runtime modules need
the shared engine. Candela packages and portable plugins need nothing from it.

The engine a markup, C++ or Python package carries is linked for the app:
`liblumen_engine` on Linux and macOS, `lumen.dll` on Windows, replayed from
the engine kit published for the target with only the capabilities the app
uses and, on Linux and macOS, only the exports the files beside it resolve.
A capability is in when `[capabilities]` says so, or when the table leaves it
out and its own rule picks it from the app's sources; a C++ or Python app's
program cannot be scanned, so for those every capability a program could call
is in unless the table says otherwise. The summary line names the
capabilities linked and the ones left out. The kit is downloaded from
[the release this toolchain uses](#which-release-toolchain-files-come-from)
and cached, or taken from `$LUMEN_ENGINE_KIT_DIR`, and only a `lumenc` that
is that release's build fetches one. The replay needs the linker `--static`
needs, plus on Linux the development files of the system libraries the
engine links (GTK 3). A system library only a left-out capability calls into
is dropped from the linked engine, so the app does not need it installed to
start. When there is no kit, the kit is not the toolchain's
engine, the package is for another platform, or the link fails, the full
engine travels and one line on stderr says why; a `[capabilities]` entry
turning anything off then exits 1, since that engine leaves nothing out. A
`[capabilities]` key that names no capability exits 1 either way. A
capability left out while the sources call into it gets a warning, here and
on the app's first call to it at run time. A Rust app's engine is the one
linked into its executable, and `[capabilities]` does not change it.

The candela standard library travels in a `libs/` subfolder of the package,
whatever the kind and whatever links the engine: scripts read it off disk as
they compile, so a package without it fails every `import "std/..."` at
startup. It comes from wherever that package's engine came
from. A Rust app takes the copy its own cargo build staged beside the
executable when there is one, and the toolchain's otherwise. Every other kind
takes the toolchain's, from the
directory beside `lumenc`, from `--lib-dir`, or from the release archive the
runtime library came from. A source holding no `libs/` warns and packages without it, since an
app importing nothing from the library needs none of it.

The `lumen-crash` helper goes beside the executable for every kind of app,
`--static` included, from the same places: a Rust app's own build directory
first, then beside `lumenc`, `--lib-dir`, or the release archive the runtime
library came from. A source without it warns and packages without it; the app then
writes its own short crash report, with no minidump.

`--static` writes the same folder with one executable in it: no runtime
library, no shared engine, and no `libstd`, because all of that is inside the
file. `libs/` still travels, and so does any portable plugin the app declares,
in `modules/`, since a portable plugin loads into a static executable too. It
links the app from the
[link kit published for the target](#which-release-toolchain-files-come-from),
and runs link-time optimization over the engine, the declared modules and the
capabilities the app keeps, through the linker the kit ships. The generated
code is cached under `lto/` in Lumen's cache directory, which a repeat package
of the same app reuses. The link also needs a C toolchain on this machine - a
C compiler on Linux, the Xcode Command Line Tools on macOS, the Visual Studio
Build Tools and Windows SDK on Windows - and says which one is missing when
the link cannot start. Exits 2
for a request it cannot answer: an SDK app (those bring their own executable),
a `--target` other than this machine's platform (the link runs through the
tools installed here), or a runtime module from a `path` or `version` source
(only the toolchain's own `bundled` modules are in the kit; on Linux and macOS,
package without `--static` and it is staged beside the executable). A candela
package or a portable plugin from either source packages. A link kit whose
manifest records a different compiled-app format than this `lumenc` writes, or
none, exits 1 before anything is written. A module the kit does not carry exits 1
naming what it does carry, and so does a `[capabilities]` key the kit does
not carry. The executable holds the optional subsystems the app's sources
show it uses plus whatever `[capabilities]` asks for, and none of the rest;
the summary line names them.

Declared `[dependencies]` stage into a `modules/` subfolder of the package,
each under the file name the runtime probes for. A library that exports
`lumen_plugin_v1` is a portable plugin and any other is a runtime module;
`lumenc` reads the export table rather than opening the file, so the answer
holds for another platform's build too. `path` sources copy the
declared library, `bundled` sources copy the toolchain's, and `version`
sources come from the registry; a module that cannot be found or resolved
exits 1. A candela package stages nothing: its scripts compiled into the
app's executable along with the app's own.

A `--target` for another platform resolves for that platform, so a `version`
module ships the target's build. `bundled` modules come from the
`lumen-modules-<target>` archive published with the same release the
toolchain files come from, fetched, verified, and cached the same way; a
release that ships no modules archive, or one whose archive does not carry a
declared module, exits 1 naming it. A `path` source cannot cross-package - a
local library is built for one platform - and exits 2.

A Windows package carries candela packages and portable plugins like any
other. A runtime module is what it cannot load from a file: there is no
shared engine for one to load into. A `bundled` module in a Windows folder
exits 2; for a markup app the message points at `--static` on a Windows
machine, which compiles the module in, and an SDK app has no Windows package
for it. A runtime module from a `path` or `version` source exits 2 in either
shape, since `--static` refuses it too.

The launcher stub and the runtime library are looked up in this order:
`--lib-dir`, then, for this machine's own platform, the directory holding the
running `lumenc` and then `$LUMEN_LIB_DIR`, then the download cache. When none
of them has both files, for this machine's platform as for another one, the
archive for that platform is downloaded from
[the release this toolchain uses](#which-release-toolchain-files-come-from),
checked against the `sha256sums.txt` published with it, and unpacked into the
cache; a release that publishes no checksum for the archive, or no launcher in
it, exits 1 rather than installing anything. When nothing can be found and
nothing can be fetched, the error names every directory it looked in and why
the download could not happen. A runtime library for another platform, or one
downloaded for this platform, that reads a different compiled-app format than
this `lumenc` writes exits 1 before anything is written, wherever it was found.
A `bundled` module no directory holds comes from the release's module archive
for the platform the same way.

Windows and Linux packages carry the compiled app appended to the executable. A
macOS package built on macOS links it in as a Mach-O section, which needs `cc`
from the Xcode Command Line Tools; a macOS package built anywhere else ships it
as `<name>.lmna` beside the executable instead.

Runs the app's `prebuild` hooks first unless `--no-hooks` is given. An
`<app_dir>` that is not a directory, an extra positional argument, or an output
directory that is the app directory itself, exits 2. A failed build, or a build
that produced no executable, exits 1.

A packaged app accepts `--headless [--ticks N]`, which runs it window-free for
N ticks and exits; every other argument is left to the app.

## bundle

```
lumenc bundle <app_dir> <out.lpak> [--no-hooks]
lumenc bundle --static <app_dir> <out_dir> [--no-hooks]
```

Without `--static`, packs every regular file under `<app_dir>` into a single
`.lpak` archive, skipping dotfiles, `target/`, and the app's `src/`, and prints
the file count. An archive holds assets; the code is compiled rather than
looked up by name. Entries are keyed by their path relative to `<app_dir>`. Run
against the archive with `lumenc run <app_dir> --assets <out.lpak>`.

With `--static`, resolves the app's capability set from `[capabilities]` plus
a source scan, maps it to a cargo feature list, builds the trimmed runtime
library with only those subsystems, and copies the result into `<out_dir>`.
It prints each resolved capability and the feature list. This needs the Lumen
source tree; set `LUMEN_WORKSPACE_DIR` to point at it. An app that declares
`[dependencies]` gets a warning naming the declared modules: a static build
compiles the engine into the binary, and engine-locked modules load only
against the dynamically linked engine, so the bundled app runs without them.

Runs the app's `prebuild` hooks first unless `--no-hooks` is given. A missing
argument or an extra positional argument exits 2.

## new

```
lumenc new <name> [template]
lumenc new --list
```

Scaffolds a directory `<name>` from a template. The template argument is
optional and defaults to `blank`. Every template writes `lumen.toml` and a
README at the app root and the app's code under `src/`, starting with
`src/main.lmn`.

| Template | Contents |
|----------|----------|
| `blank` | A bare `<root>` and a `lumen.toml`. |
| `hello` | One label and a script. |
| `counter` | Buttons, `bind-text`, per-id click routing. Scripted in candela. |
| `form` | Input, toggle, slider, live status line. |
| `todo` | List, input, `<for>` loop, array signals. |
| `dashboard` | Stat tiles, progress bars, activity feed driven by a timer. |
| `settings` | Checkbox, radio, dropdown, and slider groups with `derive()`. |
| `hotkeys` | Global hotkeys, tray icon, OS notifications. |
| `rust` | The counter as a Rust program on the `lumenui` SDK, with a test that renders it. |

The scripted templates use candela, except `dashboard`, which is Lua, and
`hotkeys`, which is Rhai. `blank` and `rust` ship no script.

A template that is a Rust SDK app (one with a `Cargo.toml`) is made the new
app's: the package is named after `<name>`, the `lumenui` dependency asks for
this release's version, and a `rust-toolchain.toml` names the compiler this
release's prebuilt engine was built with, unless the template brings its own.
See [Rust apps](../guides/rust.md#setting-up-a-project) for why the compiler
is pinned.

`--list` (or `-l`) prints the gallery with one-line descriptions and exits 0.
An existing `<name>` exits 1 without writing anything. An unknown template
exits 2 and names the available set.

The gallery is part of `lumenc`, so `--list` answers on any copy. The files are
installed beside it, so scaffolding wants an installed toolchain: a copy
without them writes nothing, exits 1, and names the directories it looked in.
See [Templates](../getting-started/templates.md).

## fmt

```
lumenc fmt <file> [--check]
```

Reformats a `.lmn` file in place and prints `lumenc fmt: rewrote <file>` when
the bytes changed. With `--check` nothing is written; the command exits 1 when
the file is not formatted and 0 when it is. A missing file argument or an
unknown flag exits 2.

## i18n extract

```
lumenc i18n extract <app_dir> [--lang <tag>]
```

Scans `.lmn`, `.rhai`, `.lua`, and `.cdl` files under `<app_dir>` for
translation keys and writes `<app_dir>/locale/<tag>.ftl`. `--lang` defaults to
the app's `[app] fallback_locale`, else `en-US`, and also accepts
`--lang=<tag>`.

Recognised call shapes: `t("key")` and `tr("key")` (including candela's
`lumen::t("key")`), `t!(i18n, "key", ...)` and `tr!(i18n, "key", ...)`, and
the `translatable="key"` markup attribute. A marked element also yields
`key.placeholder` and `key.alt` when it writes those attributes, and yields
the bare `key` for its own text. Keys built at runtime are invisible to the
scan.

A key containing a dot names a Fluent attribute: everything before the first
dot is the message, everything after is the attribute, and the extractor
writes it as an indented `.attr = ` line under that message. This holds for a
key a script passes to `t()` as much as for one the markup derives.

The extractor is idempotent: existing entries are preserved verbatim, a
message the file lacks is appended whole, and a message it has gains only the
attribute lines it is missing. `target`, `node_modules`, `.git`, and `locale`
directories are skipped. The command prints the total and new key counts.

`lumenc i18n` with no subcommand, or any subcommand other than `extract`,
exits 2.

## completions

```
lumenc completions bash|zsh|fish
```

Prints that shell's completion script on stdout. The scripts complete
subcommand names, each subcommand's flags, the fixed value sets (`--profile`
modes, `--target` platforms, `new` templates, `--button` names), and app
directories or files where a subcommand takes one.

A missing shell argument, an unknown shell, or an extra argument exits 2.

Redirect the output to where your shell looks for completions:

```sh
lumenc completions bash > ~/.local/share/bash-completion/completions/lumenc
lumenc completions zsh > ~/.zsh/completions/_lumenc
lumenc completions fish > ~/.config/fish/completions/lumenc.fish
```

The zsh directory has to be on `$fpath`, above `compinit`:

```sh
fpath=(~/.zsh/completions $fpath)
```

A release archive ships the same three scripts, so an install from
[install.sh](../getting-started/install.md) already has them on disk under the
prefix:

| Shell | Path under the install prefix | Setup |
| --- | --- | --- |
| bash | `share/bash-completion/completions/lumenc` | `source` it from your bash rc file. |
| zsh | `share/zsh/site-functions/_lumenc` | Put the directory on `$fpath`. |
| fish | `share/fish/vendor_completions.d/lumenc.fish` | Link it into `~/.config/fish/completions/`. |

The installer prints the line for your shell after it runs. The Windows
installer and the portable zip carry no completion scripts; write them out
with `lumenc completions` there.

## Automation commands

These drive an already-running app over its JSON-RPC TCP server. Each opens a
connection, sends one request, prints the reply, and exits. Start the app
first, in another shell or in the background. See
[Testing](../guides/testing.md) for a worked example.

Every command in this group accepts `--port <n>` and `--app <dir>`.

### Port resolution

In order, first match wins:

1. `--port <n>`
2. `LUMEN_MCP_PORT`
3. `[mcp] port` in `<dir>/lumen.toml`, when `--app <dir>` is given
4. `7878`

The connect timeout is one second and the read timeout five seconds. A
connection failure exits 1 with a hint that the app may not be running.

### snapshot

```
lumenc snapshot [--text|--json] [--max-lines N] [--cursor C]
                [--include-invisible] [--port P] [--app <dir>]
```

Prints an accessibility-tree-style text dump of the live UI. `--text` is the
default; `--json` prints the raw result. `--max-lines` truncates and prints a
cursor to resume from; pass it back with `--cursor`. `--include-invisible`
(also spelled `--no-omit-invisible`) keeps entities that are not visible,
including those hidden by a `Visible(false)` on an ancestor, such as the
devtools panel before F12. Exits 0 on any successful call.

### find

```
lumenc find [--text S] [--role R] [--id N] [--limit N] [--json]
            [--port P] [--app <dir>]
```

Searches the live snapshot. Prints one row per hit: id, role, label, position,
size, state. Elements the app is not painting because they or an ancestor are
hidden are not searched. Exits 1 with `no matches` when nothing matches.

### element-at

```
lumenc element-at <x> <y> [--json] [--port P] [--app <dir>]
```

Prints the topmost painted entity at the logical-pixel point; a hidden element
over the point does not count. Exits 1 on a miss.

### click

```
lumenc click <x> <y> [--button primary|secondary|middle] [--wait-for R]
             [--json] [--port P] [--app <dir>]
```

Injects a click at the point, in the CSS pixels `lumenc tree` reports
element boxes in. Under a root [`zoom`](css.md#zoom) that is a screenshot
pixel divided by the dpr times the zoom. `--wait-for` names a message ring
to wait on before returning, for example `ClickEvent`. Requires
`[mcp] simulate = true`; without it the command exits 1 and prints the hint.

### type

```
lumenc type <text> [--wait-for R] [--json] [--port P] [--app <dir>]
```

Types a string into the focused entity.

### key

```
lumenc key <name> [--shift] [--ctrl] [--alt] [--super] [--wait-for R]
           [--json] [--port P] [--app <dir>]
```

Injects one key press, for example `Enter`, `Tab`, `Escape`, or `a`. `--cmd`
is an alias for `--super`.

### scroll

```
lumenc scroll <x> <y> <dx> <dy> [--wait-for R] [--json]
              [--port P] [--app <dir>]
```

Injects a wheel event of `(dx, dy)` pixels at the logical-pixel point.
Positive `dy` scrolls down and positive `dx` scrolls right, as in a DOM wheel
event. The
pointer moves to the point first, so the wheel scrolls the container there and
reaches its `wheel` handlers.

### lint

```
lumenc lint [--json] [--port P] [--app <dir>]
lumenc lint --css-cascade [<dir>] [--json]
lumenc lint --signals [<app-dir>] [--json] [--strict]
```

Plain `lumenc lint` queries the running app and prints one finding per line as
`<severity> <entity> <category>: <hint>`. Hidden elements are not linted. It
exits 1 when any finding has error severity.

`--css-cascade` is offline: it parses `<dir>/src/main.css` and reports every
rule whose resolved value differs between first-wins and last-wins cascade
ordering. It exits 1 when it finds any divergence, and 0 when the app has no
stylesheet.

`--signals` is offline: it reads every page the app loads (the same set
`lumenc run` finds, `[pages] include` honoured), the shared `layout.lmn`, the
markup those files `<include>`, the app script (`src/main.cdl`,
`src/main.rhai`, or `src/main.lua`), every script a `<script src>` in that
markup names, and the optional `[signals]` schema. A signal bound in one file
and written in another counts as both bound and written.
Findings are printed as `<severity> <file>:<line>:<col> [<kind>] <signal>:
<message>` with an optional hint line. Kinds: `untyped-write`,
`schema-mismatch`, `bare-interpolation`, `untracked-signal`, `orphan-write`.
`--strict` upgrades warnings to errors. Exits 1 when any finding is an error.

Both offline modes take the directory either positionally right after the flag
or via `--app`, and default to `.`.

### diff

```
lumenc diff [tick] [--json] [--port P] [--app <dir>]
```

Prints entity ids added, removed, and changed since `tick`, or since the
previous tick when omitted.

### screenshot

```
lumenc screenshot [out.png] [--highlight id1,id2,...] [--lint]
                  [--bounds map.json] [--window W] [--port P] [--app <dir>]
```

Captures one of the app's windows to a PNG, defaulting to
`lumen-screenshot.png`. `--window` picks the window: `primary` (the default),
its position in the MCP `lumen_windows` list, its name, or its id from that
list.
`--highlight` outlines the listed entity ids; `--lint` outlines every lint
finding. `--bounds` also writes the entity bounds map as JSON. Prints the
output path and pixel size. A non-integer in `--highlight` exits 2; an
unavailable capture exits 1.

## Update check

An installed `lumenc` looks for a newer release at most once a day and prints
one line on stderr when it finds one. On a terminal it then offers to install
it: the shell installer on Linux and macOS, the `.msi` on Windows.

The check runs only for `run`, `check`, `build`, `bundle`, `new`, `fmt`, and
`i18n`. It is skipped when any of these hold:

- The command line contains `--headless`.
- `LUMEN_NO_UPDATE_CHECK` is set to a non-empty value.
- `CI` is set.
- stderr is not a terminal.
- The copy is not an installed one (a build from source has no install
  receipt, and neither does the portable Windows zip or an install from
  Homebrew or Scoop).
- The install is pinned, which `install.sh --version` records. An MSI install
  is never pinned.

The check never changes the command's exit code.

## Which release toolchain files come from

`package`, `package --target`, `package --static`, and `web` download files
that were published with a release: the launcher stub and runtime library
(another platform's, or this one's when nothing beside `lumenc` has them), a platform's engine kit (`lumen-enginekit-<target>.tar.gz`)
and link kit (`lumen-linkkit-<target>.tar.gz`), and the browser runtime. Which release they come from is read from the releases page,
never from the version `lumenc --version` prints. A version number on its own says
what a copy of `lumenc` is, and a copy can be newer than anything published.

Four things answer, in this order:

1. An installed toolchain uses the release it was installed from, which its
   install receipt records. That is also what holds an `install.sh --version`
   pin in place: a pinned toolchain keeps downloading the files published with
   the version it was pinned to.
2. A `lumenc` from a published archive, such as an unpacked portable zip, uses
   the release it was built for. The release recorded this in the binary, so a
   nightly zip uses the `nightly` prerelease, never a numbered release that
   later carries the same version.
3. Any other copy, such as a build from source or `cargo install lumenc`, asks
   whether the release matching its own version is published (a request for
   that release's `sha256sums.txt`) and uses it when it is.
4. Otherwise the copy uses the newest published release.
   `<repo>/releases/latest` redirects to it.

The answers to 3 and 4 are remembered for a day under the user cache directory,
so repeated builds make no new request and a machine that goes offline keeps
building. When a copy resolves to a release it is not, the build says which
release the files come from.

Before writing anything, `web`, `package --target <other>`, `package` with a
downloaded runtime library, and `package --static` check that the runtime they
found reads the compiled-app
format this `lumenc` writes. Every runtime records the format it reads: the
browser runtime and the runtime library in their own files, a link kit in its
manifest. A runtime that reads another format, or records none because it
predates the check, stops the build with an error that names both formats.
This applies to files from `--lib-dir` and `LUMEN_LIB_DIR` as much as to
downloads. To fix it, pass `--lib-dir` at a directory holding the runtime
built with this `lumenc`, set `LUMEN_LIB_DIR` to one (or `LUMEN_LINK_KIT_DIR`
for a link kit), or install a toolchain whose `lumenc` and runtime come from
one release with `install.sh --version <version>`. A build from source ahead of
the newest release hits this whenever the format changed since that release;
build the runtime from the same tree and pass `--lib-dir`.

Downloads are cached per release and per component under the platform cache
directory (`~/.cache/lumen/toolchain/<release>/<component>` on Linux), so
resolving a different release downloads into a different directory and never
reuses files from another one. The component is the target name for a
platform's toolchain files, `enginekit-<target>` for its engine kit,
`linkkit-<target>` for its link kit, and `web` for the browser runtime. Old directories are left in place; they are a
cache and can be deleted at any time.

Every Lumen cache (these downloads, the update check's answers, the Rust
SDK's engine downloads and the font metadata cache) lives in one `lumen`
directory under the platform cache directory: `$XDG_CACHE_HOME` on Linux,
or `~/.cache` when that variable is unset, empty or a relative path;
`~/Library/Caches` on macOS; `%LOCALAPPDATA%` on Windows.

A repository that has published no releases and a releases page that cannot be
reached both fail the lookup, and the error says which of the two happened.
Neither one guesses a download address. Set `LUMEN_GH_REPO` to read releases
from a different repository; it changes both the release these downloads come
from and the one the update check compares against.

## lumen-server

`lumen-server` is a separate binary, installed beside `lumenc`, that serves a
site built with `lumenc web --render ssr` in production. `lumenc web --serve`
runs it too, with `--dev`. The guide is
[Running in production](../guides/server-rendering.md#running-in-production).

```
lumen-server [options] <site_dir>
lumen-server probe [options]
lumen-server --help
lumen-server --version
```

`<site_dir>` is the directory `lumenc web` wrote. When it holds
`lumen.site.json`, from `--render ssr`, the server reads that file and nothing
else about the app, and renders every page per request. Any other directory
is served as the files it holds, the way a static host serves it. Every
option can be set in the environment with the variable beside it, and a flag
wins over its variable. A duration is a number with a unit, `500ms`, `10s`,
`2m` or `1h`, and a bare number is seconds.

| Flag | Variable | Effect |
|------|----------|--------|
| `<site_dir>` | `LUMEN_SITE` | The built site. |
| `--dev` | `LUMEN_DEV` | Development mode, for one developer on one machine; see below. The variable turns it on with `1` or `true`. |
| `--bind <addr>` | `LUMEN_BIND` | Address to listen on. Default 127.0.0.1; `0.0.0.0` listens on every interface. |
| `--port <n>` | `LUMEN_PORT` | Port to listen on. Default 8080; `0` takes any free port and prints which. |
| `--base-path <path>` | `LUMEN_BASE_PATH` | URL prefix a site without `lumen.site.json` is served under. Default `/`. A rendered site is served under the base path it was built with, and a different one here is refused. |
| `--workers <n>` | `LUMEN_WORKERS` | Worker processes sharing the port, each rendering one page at a time. Default 1. Above 1 is refused on Windows and with `--dev`. |
| `--max-connections <n>` | `LUMEN_MAX_CONNECTIONS` | Connections a worker serves at once; more wait in the listen backlog. Default 256. |
| `--queue-depth <n>` | `LUMEN_QUEUE_DEPTH` | Page requests a worker lets wait for a render. Past it a page is answered 503 with `Retry-After`. Default 2; no bound under `--dev`. |
| `--header-timeout <dur>` | `LUMEN_HEADER_TIMEOUT` | Time a client has to send a request's line and headers. Past it the request is answered 408 and the connection closed. Default 10s. |
| `--body-timeout <dur>` | `LUMEN_BODY_TIMEOUT` | Time a client has to send a request's body. Default 30s. |
| `--write-timeout <dur>` | `LUMEN_WRITE_TIMEOUT` | Time a client has to take a response. Default 30s. |
| `--keep-alive <dur>` | `LUMEN_KEEP_ALIVE` | How long an idle connection waits for its next request. `0` closes every connection after one response. Default 5s. |
| `--render-timeout <dur>` | `LUMEN_RENDER_TIMEOUT` | Time a render gets once it starts. Past it the page is answered 504 and the worker is replaced. Default 30s; no limit under `--dev`. |
| `--max-renders <n>` | `LUMEN_MAX_RENDERS` | Replace a worker after about this many renders. `0` never does. Default 0. |
| `--shutdown-grace <dur>` | `LUMEN_SHUTDOWN_GRACE` | Time a stopping server gives the requests it is answering. Default 30s. |
| `--log-format text\|json` | `LUMEN_LOG_FORMAT` | How access lines and messages are written. Default `text`. |
| `--health-path <prefix>` | `LUMEN_HEALTH_PATH` | Where `<prefix>/healthz` and `<prefix>/readyz` answer. Default `/_lumen`. |
| `--trusted-proxy <cidr>` | `LUMEN_TRUSTED_PROXIES` | An address or block whose `X-Forwarded-For` and `X-Forwarded-Proto` are believed; repeat for more. The variable takes a comma-separated list, and the flag replaces it rather than adding to it. Default: none; under `--dev` on a loopback address, this machine. |
| `--allow-host <name>` | `LUMEN_ALLOW_HOSTS` | Under `--dev`, let a render ask this host for data too, on top of the site's `[web.ssr] allow_hosts`; repeat for more. The variable takes a comma-separated list, and the flag replaces it. Refused without `--dev`: list the host in `lumen.toml` for a site facing the public. |

`--dev` is what `lumenc web --serve` runs. It serves from one process with no
workers, puts the reason a render failed in the error page rather than only
in the log, gives a render as long as it takes, lets page requests queue
without a bound, and believes forwarding headers from this machine when it
listens on a loopback address. It warns when `--bind` makes the site reachable
from other machines. Every one of those defaults gives way to a flag that
names the setting. A server `lumenc web --serve` started stops once lumenc
exits; one started from a shell keeps running after the shell is gone.

`/_lumen/healthz` answers 200 while the process runs. `/_lumen/readyz` answers
200, or 503 while the server is stopping or its render queue is full.

`lumen-server probe` reads the same `--bind`, `--port` and `--health-path` (or
their variables), asks that server's liveness endpoint, and exits 0 when it
answers 200 and 1 otherwise.

`lumen-server` exits 0 after a stop, 1 when the site will not load or the port
cannot be taken, and 2 for a flag it cannot read. A worker whose render ran
past `--render-timeout` exits 70, and the supervisor starts another. A server
running as one process, on Windows or under `--dev`, exits 70 the same way
with nothing to start another, and says so when it starts; run it under a
service manager that restarts it.

## Environment variables

These are `lumenc`'s. The variables `lumen-server` reads are listed with its
flags [above](#lumen-server).

| Variable | Effect |
|----------|--------|
| `LUMEN_MCP_PORT` | Port the automation commands connect to, below `--port` and above `lumen.toml`. |
| `LUMEN_NO_UPDATE_CHECK` | Any non-empty value turns the update check off. |
| `CI` | Turns the update check off. |
| `LUMEN_THREADS` | Worker-thread budget for the app's systems; the CPU renderer's rasterizing threads are separate. Overrides `[runtime] threads`. |
| `LUMEN_DEVTOOLS_OPEN` | Any non-empty value other than `0` opens the devtools overlay at startup instead of waiting for F12. |
| `LUMEN_HOT_RELOAD_POLL` | Forces the hot-reload watcher onto mtime polling instead of filesystem events. |
| `LUMEN_FONT_CACHE` | `0`, `off`, `false`, or `no` disables the persistent font-metadata cache and rescans system fonts every launch. |
| `LUMEN_BOOT_TRACE` | Prints a phase-by-phase startup breakdown on stderr. |
| `RUST_LOG` | With `--profile`, which tracing spans are recorded, as a `tracing` filter. Defaults to `bevy_ecs=trace,lumen=trace,lumenc=trace`. GPU adapter and device bring-up report under the `lumen::render::gpu_init` target, so `RUST_LOG=lumen::render::gpu_init=trace` with `--profile stderr` shows each bring-up stage as it finishes. |
| `LUMEN_GPU_INIT_DEADLINE_MS` | GPU init deadline in milliseconds; defaults to 5000. Exceeding it prints a diagnostic on stderr naming the likely cause. |
| `LUMEN_TRACE_FRAME_DIRTY` | Logs which source marked each frame dirty. |
| `LUMEN_WORKSPACE_DIR` | Lumen source tree that `bundle --static` builds the trimmed runtime from. |
| `LUMEN_TEMPLATES_DIR` | Directory holding the `lumenc new` templates, used instead of the copy beside `lumenc`. |
| `LUMEN_LIB_DIR` | Directory searched for the shared Lumen library and the launcher stub, after the directory holding `lumenc`. |
| `CANDELA_LIB_PATH` | candela `libs/` directory scripts read the standard library and its [native libraries](scripting-candela.md#native-libraries) from, instead of the one beside `lumenc`. With it set, nothing is downloaded. |
| `LUMEN_PLUGIN_DIR` | Directories a C++ or Python app's runtime loads its registry [compiler plugins](lumen-toml.md#plugins) from, before the `plugins/` folder a package carries. A list in the platform's `PATH` syntax (`:` apart, `;` on Windows). `lumenc run` sets it for a Python app. |
| `LUMEN_LINK_KIT_DIR` | Link kit `package --static` replays, instead of the one published for the target. |
| `LUMEN_ENGINE_KIT_DIR` | Engine kit `package` replays to link an app's engine, instead of the one published for the target. |
| `LUMEN_GH_REPO` | Repository, as `owner/name`, whose releases toolchain downloads and the update check read. Defaults to `lumen-fx/lumen`. |
| `LPM_BIN` | The `lpm` executable to resolve registry packages with. Searched first, ahead of `PATH` and the shared install path. |
| `LPM_GH_REPO` | Repository, as `owner/name`, `lpm` is downloaded from. Defaults to `lumen-fx/registry`. |
| `LPM_ASSET_BASE` | Directory URL holding the `lpm` archives and their `checksums.txt`, instead of the newest release. For a mirror. |
