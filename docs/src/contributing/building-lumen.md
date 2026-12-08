# Building Lumen

How to get a Lumen checkout compiling, running, and passing the same gates CI
runs. For the contribution policy (issues, pull requests, the CLA, the
invariants you must not break), read `CONTRIBUTING.md` at the repository root.

## Toolchain

The repository pins its Rust toolchain in `rust-toolchain.toml`. Install
`rustup` and let it resolve the pin; `cargo` and `rustc` in a checkout then use
the pinned channel with `rustfmt` and `clippy` already attached.

The pin exists so `cargo fmt --check` produces the same answer everywhere. A
different toolchain reformats files that are already clean and turns the format
gate red. Bump the pin deliberately, on its own, never as a side effect of
another change.

The workspace targets Rust 2024 and declares a minimum supported Rust version
in `Cargo.toml` under `[workspace.package]`.

## System dependencies

On Linux the workspace links against a handful of system libraries. The
authoritative list is `.github/scripts/linux-deps.sh`, which CI runs verbatim:

- `pkg-config` to resolve the rest.
- `libgtk-3-dev` for the GTK file dialog behind `lumen-os-filedialog`.
- `libasound2-dev` for ALSA, reached through cpal under the audio backend in
  `std/audio`.
- `libxkbcommon-dev` and `libwayland-dev` for keyboard and Wayland handling
  under winit.
- `libvulkan1` for the Vulkan loader, since wgpu builds the Vulkan backend on
  Linux.
- `libvulkan-dev` for the Vulkan headers, which the `lumen-surface` tests
  compile the C reference producer against.
- `mesa-vulkan-drivers` for the lavapipe software device. Without a Vulkan
  device the renderer tests skip instead of running.
- `gstreamer1.0-plugins-base` for the GStreamer libraries and base plugins
  the `lumen-video` tests decode their Theora clip with. Nothing links them:
  the module opens them at run time, so a build needs no GStreamer
  development package.
- `xvfb` with `libxkbcommon-x11-0`, `libx11-xcb1`, `libxcursor1`,
  `libxrandr2` and `libxi6` for the test that drags a dock tab across real
  windows: it starts a private X server, and the winit backend loads these
  libraries at run time. Without `Xvfb` on the `PATH` the test skips.

macOS and Windows need no system packages beyond the Rust toolchain. The
renderer selects Metal on macOS and DX12 on Windows, both of which ship with
the OS.

Building the Windows installer additionally needs WiX; the release workflow
installs it on the runner.

## Build and run

Build everything:

```sh
cargo build --workspace
```

Run one of the example apps in `apps/` through the CLI:

```sh
cargo lumenc run apps/widget-garden
```

`cargo lumenc` is an alias for `cargo run -p lumenc --`, so the app runs
against the toolchain in the checkout rather than an installed release.

`apps/widget-garden` exercises every tag, attribute, and OS builtin, so it is
the fastest way to see whether a change broke something visible. The other
apps are narrower: `apps/notes` for basic markup and scripting, `apps/kanban`
for drag and drop, `apps/pages-demo` for multi-page navigation, `apps/music`
for audio. The small apps under `fixtures/` are the ones the test suite
drives.

The build also writes `target/<profile>/libs`, the candela standard library
that `lumen-candela-dev-host`'s build script stages out of the candela source
cargo resolved, with the C-backed modules built by the C compiler cargo already
uses for the other native dependencies. candela reads the tree from beside the
running executable, so it goes there rather than into `OUT_DIR`. The release
archive ships the same tree next to `lumenc`, a source install copies it beside
the installed binary, and `lumenc package` copies it into the folder it writes.

The apps `lumenc new` scaffolds are maintained outside this repository, one per
template under [lumen-fx](https://github.com/lumen-fx). The tree on each
template repository's `main` branch is the template, and a Lumen release ships
a copy of each beside the toolchain. Download them for a local run with:

```sh
tools/fetch-templates.sh
```

They land at the root of cargo's target directory, where `lumenc` finds them
the way an installed copy finds the ones next to it. Each is the repository's
`main` as it is now. To fetch particular commits instead, set
`LUMEN_TEMPLATE_REVS` to `name=<sha>` words, one per template
(`tools/fetch-templates.sh --resolve` prints that list for the current `main`
of each); a release build settles the list once so every target packages the
same trees. Until the templates are there, `lumenc new` says so and every test
that scaffolds an app skips itself with a printed reason; CI fetches them
before it tests.

## Developing without a window

Add `--headless` to run the whole pipeline (layout, shaping, GPU render, MCP
server) with no window at all, and `--ticks N` to run a fixed number of ticks
and exit:

```sh
cargo run -p lumenc -- run apps/widget-garden --headless --ticks 5
```

Headless is the mode to use for automation, for CI, and on machines with no
display. `--size` and `--dpr` set the offscreen surface geometry and only apply
together with `--headless`.

`lumenc check <dir>` parses markup and CSS and reports diagnostics without
running anything, which is the quickest gate while editing an app.

The same mode is what app authors use for automated testing; see
[Testing](../guides/testing.md).

## Building for the browser

`web/runtime` builds the wasm module a Lumen page loads. It needs the
`wasm32-unknown-unknown` target, which `rust-toolchain.toml` lists, so `rustup`
installs it with the rest of the toolchain.

A page cannot open a library, so the module installs the candela host it runs
scripts with itself (`lumen_candela::CandelaPlugin`, the bytecode host, never
the compiler). The prerender and server-render paths name no host: a run loads
the module the artifact names through the module loader, the way an app run
does. `lumen-ssr` compiles `lumen-candela` in for every server built on it, and
`lumenc` compiles it in or opens it beside its shared engine. candela is the
only language a page runs: rhai and lua are not wired up for this target.
An app names its engine in the manifest, so a module with no host for that
engine refuses to boot the app and says which engine it was asked for.

Two more tools, neither a cargo dependency:

- `wasm-bindgen-cli`, which turns the raw module into one a browser can import
  and generates the JavaScript glue beside it. Its version must match the
  `wasm-bindgen` version the workspace pins, or it refuses the module:
  `cargo install wasm-bindgen-cli --version <the pinned version>`.
- `wasm-opt`, from a [binaryen](https://github.com/WebAssembly/binaryen)
  release. Optional locally; CI runs it, and the size gate measures its output.

Build the module, generate the bindings, and shrink it:

```sh
cargo build -p lumen-web-runtime --target wasm32-unknown-unknown --profile wasm-release
wasm-bindgen --target web --no-typescript --out-dir web-dist \
  target/wasm32-unknown-unknown/wasm-release/lumen_web_runtime.wasm
wasm-opt -Oz --enable-bulk-memory --enable-bulk-memory-opt \
  --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals \
  --enable-reference-types --enable-multivalue \
  web-dist/lumen_web_runtime_bg.wasm -o web-dist/lumen_web_runtime_bg.wasm
```

`wasm-opt` validates against the features it is told about, and the ones rustc
emits for this target are not all on by default, which is what the long flag
list is for.

The `wasm-release` profile is where the size settings live. A page downloads
this module, so it optimises for size over speed and aborts on panic, which
wasm32 does anyway for want of an unwinder. CI records the byte size on every
run and fails when it passes the budget named in `.github/workflows/ci.yml`.

### Running the browser tests

The browser runtime's tests run in a real browser, driven over WebDriver. A DOM
shim is not an option: this target exists because the browser is the layout
engine, so a fake one would pass on things a page rejects.

Install Chrome and a `chromedriver` of the same major version, then:

```sh
cargo test -p lumen-web-runtime --target wasm32-unknown-unknown
```

`.cargo/config.toml` sets the runner that makes that work: a `.wasm` file is
not executable, so cargo hands it to `wasm-bindgen-test-runner`, which serves
it to the browser. Set `CHROMEDRIVER` to the binary if it is not on `PATH`.

The same config file carries the `getrandom` backend flag every wasm build of
the workspace needs. `getrandom` has no default for a target that names no
operating system, so it asks to be told, and the flag points it at the
browser's crypto interface.

## The link kit

A packaged app normally finds its runtime modules as shared libraries beside
it. The other shape is one executable with the engine and the modules the app
declares linked in, and producing that on a machine with no Rust toolchain is
what the link kit is for.

Every leg of `build-toolchain.yml` publishes one, `lumen-linkkit-<target>.tar.gz`.
It holds `manifest.json`, the link command that produced the static launcher,
with each argument typed so a replay knows which ones name files that travel
with the kit, and `stage/`, those files. A module is selected in by forcing its
registration symbol onto the line and left out by dropping its object, which is
why the manifest records which files and which native libraries belong to which
module.

The staged files are LLVM bitcode, and the replay is where the code is
optimized and generated: the linker runs link-time optimization over the
engine, the declared modules and the capabilities the app keeps, after
everything else has been left off the line. Only an LLD built on the LLVM
that wrote the bitcode can read it, so every kit carries the toolchain's
`rust-lld`. Linux and macOS replay through the machine's own `cc`, which
contributes the C runtime startup files and the system library paths, and
point it at the kit's `linker/` directory, where `rust-lld` sits as `ld.lld`
(`ld64.lld` on macOS) beside the LLVM library it loads. Windows has no `cc` to
borrow, so its kit carries `rust-lld` in `bin/` and the manifest names it as
the driver. The manifest's `lto` field says the inputs are bitcode, and a
replay of such a kit keeps the generated code in a cache under Lumen's cache
directory, so packaging an app again generates code only for what changed.

The command cannot be read back after the fact. Half of what a link reads is
temporary files rustc deletes as soon as the linker returns, so the leg builds
the launcher with `tools/link-recorder` in the linker's place: it copies each
input aside while the link is still running, writes the command as JSON, and
then runs the real linker. `lumenc link-kit emit` turns that recording into the
kit.

An input is not always a bare path. When the target is a library, rustc hands
the linker the list of symbols to export as a file, named inside a flag:
`--version-script` on the GNU linkers, `-exported_symbols_list` on ld64,
`/DEF:` on MSVC. Those files live in the same temporary directory as the
objects, so the recorder stages them like any other input and rewrites the flag
to the staged copy. Without that, replaying a library's link exports a
different set of symbols than the build shipped.

Three things about the recorded build are load-bearing. Every crate is
compiled with `-Clinker-plugin-lto`, which writes bitcode into the rlibs, and
cargo's own LTO is off, because it would merge every rlib into one object at
the recorded link and leave nothing per module to select. Codegen units stay
at the release profile's one, or a module's registration function and the
constructor that calls it can land in different objects and forcing the
symbol pulls in half a module. And the C code that `-sys` crates compile
stays machine code: under `-Clinker-plugin-lto` the `cc` crate switches to
clang and asks it for bitcode, which a clang of another LLVM than rustc's
writes in a form the kit's linker cannot read. The leg names the C compiler
for that reason. The recorded build links through the toolchain's own LLD on
every platform, since no system linker reads the bitcode, and on Linux its
line asks for safe identical code folding, which a replay keeps.

Raw, a kit is most of a target directory. Two levers bring it down to
something a release can carry: every staged rlib has its `lib.rmeta` member
deleted, which is the Rust metadata nothing links against, and everything
staged is stripped of debug information. Between them they take out most of
the weight, and the archive compresses what is left.

The second lever does not reach everything. A crate that reaches a DLL
through `raw-dylib` has rustc write short import entries into its rlib, and
`llvm-objcopy` reads none of them, so on Windows a handful of archives keep
their debug information and ship as they are. The step reports how many.

A module also puts native libraries on the line that nothing else asks for -
`-lasound` for the audio module - and dropping the module has to drop those
too, or the executable declares a dependency it makes no calls into.
`.github/scripts/module-native-libs.sh` works out which library belongs to
which module from the recorded build's `--message-format=json` output, and the
leg passes the answer to `link-kit emit --module-libs`.

### Building a kit to work against

`lumenc package --static` is the consumer, and it reads a kit from the release
channel. To try it against one you built, run the two steps the release leg
runs - the recorded launcher build and `lumenc link-kit emit` - and then point
`LUMEN_LINK_KIT_DIR` at the result. That variable is also what the consumer's
test suite looks for:

```sh
LUMEN_LINK_KIT_DIR=/path/to/kit cargo test -p lumenc --test package_static
```

On Linux and macOS, `link-kit emit` refuses a bitcode record without
`--linker <dir>`, the directory it copies into the kit as `linker/`. The leg
fills it from the Rust installation: `rust-lld` renamed to `ld.lld` (or
`ld64.lld`) under `bin/`, and the `libLLVM` it loads under `lib/`. Build the
record with `CC=gcc CXX=g++` on Linux so no C dependency comes out as clang
bitcode.

A published kit works too, and is the quickest way to link against what a
release leg shipped: download `lumen-linkkit-<target>.tar.gz` from
any release, including the rolling `nightly` one, unpack it, and point the
variable at the directory holding `manifest.json`.

Without it the tests that need a published kit say so and pass, because the
alternative is downloading a release kit in the middle of a test run. The
replay itself still runs: the suite builds a kit of its own, with one
`cc`-compiled object standing in for the launcher and another for a module,
and links an app out of it.

That covers the host you are on. A kit for another platform is built by the
leg that builds that platform's toolchain, and `build-toolchain.yml` runs on
its own against any branch for exactly that: run it from the Actions tab,
pick the branch, and every leg's archives come back as run artifacts with no
tag moved and nothing published. Windows, Intel macOS, and Arm Linux are
built nowhere else, so this is the only way to try a change to one of them
before it lands.

Every leg finishes by unpacking the archives it built into a fresh prefix,
running the `lumenc` inside it, and reading back what each shipped binary asks
the loader for. A binary may name a library that sits beside it in the archive
or one the operating system owns, and nothing else; a reference into the
target directory that built it passes on the runner and fails everywhere else,
which is what `.github/scripts/check-toolchain-archive.sh` exists to stop.
The Linux legs run inside a Debian 12 container, which carries glibc 2.36,
the supported floor: a binary takes the symbol versions of the glibc it was
linked against, and a C library a `-sys` crate compiles takes them from the
headers it was compiled with, so building on a newer glibc raises the floor
without any code changing. The legs also read the glibc symbol versions each
shipped binary needs and fail on any above 2.36. The kit replays and the smoke
runs happen in the same container, so the archives are also run on the oldest
glibc they support.
`tools/release/release-checklist.md` describes the rest of what a leg does.

### The engine kit

The other kit a leg publishes, `lumen-enginekit-<target>.tar.gz`, is the
recorded link of the engine's shared library: `liblumen_engine` on Linux and
macOS, `lumen.dll` on Windows. `lumenc package` replays it to give a folder
package an engine of its own. It is the same shape as the link kit, written by
`lumenc link-kit emit --artifact shared-engine`, with three differences.

- The export list is a slot. The manifest records rustc's version script,
  exported-symbols list or module-definition file as an `export_list`
  argument, and a replay puts its own list there: on Linux and macOS the names
  the files shipped beside the engine resolve against it, each also forced
  onto the line, and on Windows the recorded list less the register symbols of
  the capabilities left out. Section garbage collection, which rustc leaves
  off a library link, is added, and that is what turns a shorter export list
  into a smaller library.
- The manifest records the engine build id the staged objects carry, and a
  replay refuses a kit whose id is not the one in the toolchain's engine. The
  runtime modules beside the engine were compiled against that id.
- On Linux and macOS the record comes from the build that ships the engine:
  the dynamic-engine step runs with the recorder in the linker's place, so
  the kit's inputs are the shipped engine's own. Windows has no engine
  library; its kit is the link of `lumen.dll` out of the static launcher's
  recorded build, which links it too.

Rust's metadata object (`rmeta.o`) is left off the line along with
`symbols.o`: nothing compiles against a relinked engine.

A replay runs on the packaging machine's own `cc` and its default linker, not
the one that recorded the line, so a linker flag added to the dynamic-engine
build has to be one that linker accepts. On Linux the line carries
`-z pack-relative-relocs`, which GNU ld reads from 2.38; an older one warns and
links without it.

To try the consumer against a kit you built, build the dynamic-engine step's
command with `RUSTFLAGS` carrying `-Clinker=<path to link-recorder>` and
`LUMEN_LINK_RECORD` / `LUMEN_LINK_STAGE` / `LUMEN_REAL_LINKER` set the way the
workflow sets them, run `lumenc link-kit emit --artifact shared-engine` on the
record, and point `LUMEN_ENGINE_KIT_DIR` at the result.
`.github/scripts/engine-kit-smoke.sh <kit> <toolchain archive>...` is what the
leg runs against its own kit: it packages apps, checks which capabilities
each engine exports, and runs them headless.

## Debug info in dev builds

Dev builds keep line tables for the workspace crates, so panic backtraces
name the file and line, and compile dependencies with no debug info at all.
This keeps the target directory to a fraction of what full debug info costs
across a dependency tree this size. To step through code in a debugger with
full variable information, override the profile for that one session:

```sh
CARGO_PROFILE_DEV_DEBUG=true cargo build -p <crate>
```

## Feature flags that matter

A handful of crates carry flags you will meet while working on the tree.

**`lumenc`** builds in two shapes. The default shape statically links
`lumen-runtime` (feature `dev-run`) so `run`, `build`, `check`, and the
integration tests drive an app in process. It also compiles the runtime
modules under `std/` in, which is what lets `lumenc run` start an app that
declares one in `[dependencies]`: a static binary cannot open a module beside
it, so the module has to be part of the binary. The script hosts are among
them: the library anchors `lumen-candela`, `lumen-candela-dev`, `lumen-rhai`
and `lumen-lua`, so every in-process run (the binary, a test, an SDK app, the
Windows `lumen.dll` built from it) finds every language. A module whose
manifest sets `[package.metadata.lumen] link = "toolchain"` (candela's
compiler, and the deprecated rhai and lua hosts) is compiled into the dev
toolchain but not the static launcher or its link kit.
`public/lumenc/tests/bundled_modules.rs` checks that every module under `std/`
is anchored.
`dynamic-engine` turns the anchors off, because that shape shares one engine
with the modules it opens.
The thin shape drops the runtime and loads the shared `liblumen` over the C
ABI instead:

```sh
cargo build -p lumenc --no-default-features --features "runtime-parse,dlopen-run"
```

`runtime-parse` compiles the markup and CSS front end into the compiler; a
build without it consumes only precompiled artifacts. `bundle` adds the `.lpak`
packer. `devtools` is off by default and compiles the in-window overlay.
`profiling` and `profiling-tracy` add the `--profile` backends.

Dropping every default feature yields a compiler library with no backends at
all. That is what `lumen-lsp` links, which is why the LSP does not pull wgpu,
winit, cosmic-text, or taffy.

**`lumen-lsp`** has one flag, `lang-rhai`, off by default. It carries the Rhai
engine and builtin table the server analyses `.rhai` buffers with. Markup, CSS,
and the cross-file id features do not depend on it.

**`lumen-runtime`** defaults to every subsystem on: `mcp`, `async`,
`http-fetch`, `runtime-parse`, `modules`. It carries no script host: each
language is a runtime module (`std/candela`, `std/candela/dev`, `std/rhai`,
`std/lua`) that registers itself with the app through
`lumen_script::ScriptLanguage`, and the runtime loads the one each script
needs, picked by the `lumen-language.toml` descriptor beside the module. A
script host therefore needs the `modules` feature. Per-app trimming by feature
happens only on the static bundle path, where `lumenc` selects the exact
feature set an app needs; the development path stays full featured. `lumenc
package` trims capabilities at the link instead (see
[the engine kit](#the-engine-kit)).

candela is two crates. **`lumen-candela`** is the bytecode host a shipped app,
a page and a server render run: the builtin surface, the prelude, and
`candela-vm`, with no compiler. **`lumen-candela-dev`** adds the candela
compiler on top: source compilation, hot reload, `lumenc check`, and
`CandelaHost::compile_bytecode`, the build step that produces a `.cdlb` image.
They are separate crates rather than one crate with a feature, because the
release builds the engine, `lumenc` and every module in one cargo invocation,
where a feature would unify on and put the compiler in the bytecode host.

`http-fetch` adds the HTTP client behind the scripts' `fetch()` and `http()`
builtins, and costs about a megabyte of release text for the TLS stack. A build
without it still parses and queues both calls, and answers every request with an
error naming the missing feature; that is where an embedder supplying its own
`lumen_script::HttpClient` starts.

**`lumen-render-wgpu`** selects one wgpu backend per operating system through
target-scoped dependencies, so a build compiles the Vulkan, Metal, or DX12
backend and nothing else. The off-by-default `gl-fallback` feature adds the
OpenGL backend for GL-only virtual machines and Vulkan-less containers.

The render backends are not features. A plain build links both,
`lumen-render-wgpu` and `lumen-render-cpu`, each through its capability crate,
and the app's `[render] backend` picks one at launch; a static package links
only the ones that setting selects.

## Gates

CI runs these, and they are the same commands to run locally before opening a
pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`cargo lint` is an alias for the clippy line, so the local run and the gate
cannot drift apart. The first workspace build also points `core.hooksPath` at
`.githooks`, whose pre-commit hook runs format and clippy on any commit that
touches Rust; `git commit --no-verify` skips it once, `LUMEN_SKIP_HOOKS=1` for
a session, and `LUMEN_NO_HOOK_SETUP=1` stops the registration itself. A
`core.hooksPath` you set yourself is never overwritten.

Format and clippy run on Linux only, since neither depends on the platform.
Tests run on Linux, macOS, and Windows. That three-way matrix is also the
release parity check, so a red macOS or Windows leg is a portability gap to
fix, not a platform to drop.

A fourth Linux-only gate checks that `public/lumen-dylib` (the engine dylib,
`lumen-dylib`) resolves the same crate graph as the release build gives it.
`public/lumen-dylib` is its own Cargo workspace, and deliberately carries no
committed `Cargo.lock`: the check resolves it fresh against its own
manifests on every run instead, the same way a module author's own
from-scratch build would, and compares that against the root workspace's
committed `Cargo.lock`, which stays the pin of record for what a release
ships:

```sh
python3 tools/verify-engine-crate-graph.py
```

The job runs on a Linux runner, but the check itself resolves the graph for
every target build-toolchain.yml links a dynamic engine for
(`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`,
`aarch64-apple-darwin`, `x86_64-apple-darwin`) via `cargo tree --target`,
which needs only that target's built-in spec data, not an installed
toolchain for it. Windows carries no engine dylib at all (see the comment
at the top of `public/lumen-dylib/Cargo.toml`), so it is not in that list.

A version or feature gap here means a module built against `lumen-dylib`
resolves different code than the engine a release ships, which shows up as
an undefined symbol the first time something dlopens the mismatched pair,
not as a compile error. For a package the check names, either run `cargo
update -p <crate>` against the root `Cargo.lock` to move the release side
(when the engine side's fresher resolve is the one to trust), or edit the
feature list on the dependency in `public/lumen-dylib/Cargo.toml` when
`lumenc`'s or `lumen`'s own default features have grown past what it
requests; either way, re-run the script until it passes. There is nothing
to regenerate on the engine side: it is already fresh on every run, by
design, which is also why a stray `public/lumen-dylib/Cargo.lock` should
never be committed (`.gitignore` covers it).

The candela hosts depend on `candela-vm` and `candela-lang` as git
dependencies pinned to one `candela` tag in `std/candela/host/Cargo.toml` and
`std/candela/dev/host/Cargo.toml`, so a push to that repository changes
nothing here until the pin moves. Both sides of the check resolve that same
pin, which is what keeps them agreeing. Moving to a new `candela` release is
one edit per crate: set the `tag` and the `version` on each dependency line, then run
`cargo update -p candela-lang -p candela-vm` so the lockfile follows.

The suite also runs every app the repository ships. Each directory under
`apps/` and `fixtures/`, and each app `lumenc new` scaffolds, is run headless
for a few ticks and has to exit clean with nothing on stderr beyond the lines
a runner is expected to print. A silent failure this catches: when a script
fails to compile the runtime prints a banner and keeps going with every
handler disabled, so the process still exits zero. `apps/sysmon` is a CMake
project rather than a markup app, and the suite asserts that the markup runner
turns it away. These cases run on Linux, since the set of lines a clean run
prints is what makes the check sharp and that set is per environment; the app
sources are the same everywhere.

A template that scaffolds a Cargo project, the `rust` one, is scaffolded but
not run there: its `lumenui` dependency names this checkout's version, which
crates.io does not have yet, and the crate links a prebuilt engine the suite
does not build. `.github/workflows/lumenui-engine.yml` builds that engine on
each operating system and proves the template against it: the checkout's
`lumenc new` scaffolds it, `[patch.crates-io]` points `lumenui` at
`public/lumenui/rust`, and the app builds without compiling any engine crate,
passes its own `cargo test`, and runs headless.

Three families of test skip themselves rather than fail when the machine cannot
support them, printing the reason:

- Every case that scaffolds an app, when the templates have not been
  downloaded. `tools/fetch-templates.sh` is what they want; CI runs it before
  the suite.
- Pixel checks on a software adapter. Direct3D's WARP and Mesa's lavapipe draw
  close to a GPU but not the same pixels, so those cases want a real GPU.

The screenshot goldens in `public/lumenc/tests/golden.rs` run everywhere,
CI included. Each case renders on the CPU backend, and on the GPU backend when
wgpu finds a hardware adapter or lavapipe, and both frames are compared against
the same baseline. Text is shaped with the font file the harness carries rather
than the machine's, so every machine draws the same glyphs. Cases with a known
reason not to run are `#[ignore]`d with that reason in the attribute.

Useful targeted runs while working in one area:

```sh
cargo test -p lumenc --test golden
cargo test -p lumen-render-cpu
cargo test -p lumen-render-wgpu --test smoke
cargo test -p lumen-layout-taffy --test dirty_invariant
```

Two more gates cover the browser target. The first keeps the crates the web
runtime shares with the desktop build compiling for the web, so a native-only
API reintroduced into one of them fails on the pull request that adds it:

```sh
cargo check --target wasm32-unknown-unknown \
  -p lumen-core -p lumen-ir -p lumen-html -p lumen-script -p lumen-candela
```

The second builds the module, measures it against the size budget, and runs the
browser suite; see [Building for the browser](#building-for-the-browser).

Coverage is measured on top of the same suite, with `cargo llvm-cov`, on every
push to `main` and every pull request, and reported to Codecov. It is a report
rather than a gate: what decides a pull request is the suite itself. The
project-wide Codecov status is informational, while the patch status is a
required check that fails when too few of a change's new lines are covered
(`codecov.yml` sets the target). Nothing is excluded from the report. Doctests are outside the
measurement, since collecting coverage from them needs a nightly toolchain, and
the on-screen presentation path (`lumen-render-wgpu`'s `surface.rs`) grades at
whatever the suite reaches: it only runs against a real GPU, and the tests that
reach it skip themselves on a runner.

The browser suites run a second time for coverage, instrumented for wasm32, and
their report is uploaded beside the host one; a line either run reaches counts
as covered. To measure them locally, with the tools the browser suite needs plus
`jq`, `node` and a `clang` that targets wasm32:

```sh
CHROMEDRIVER=/path/to/chromedriver .github/scripts/wasm-coverage.sh lcov-wasm.info
```

The script names the compiler flags and the test runner it uses, and why each
is needed.

The editor integrations under `tools/`, the release scripts, and the SDKs
build in a separate workflow, `tools.yml`, gated per directory so a change to
one tool runs one job. None of it needs `liblumen`. The JetBrains Plugin
Verifier is the exception to the per-pull-request rule: it downloads a full
IDE per version it checks, so it runs weekly and on demand.

Golden images are regenerated, not hand-edited. `LUMEN_GOLDEN_UPDATE=1`
rewrites the screenshot baselines in `lumenc`, from the GPU capture where there
is a GPU and from the CPU one otherwise; look at the new images before
committing them. On a mismatch the suite writes the actual and diff images
under `tmp/lumen-golden-failures/<case>/<backend>/` inside the target
directory, and CI uploads them as the `golden-failures-<os>` artifact.

## Measuring how long an app takes to start

`lumen-portable` carries a benchmark for the sequence every host runs to start
an app: build the app, install its script host, spawn the tree, tick until the
state stops moving, read that state, drop the app. It matters wherever an app
is started more than once, such as once per rendered page.

It takes compiled apps rather than directories, because compiling is not part
of starting one:

```sh
cargo run -p lumenc --release -- build apps/tracker /tmp/tracker.lmna
cargo bench -p lumen-portable --bench boot -- /tmp/tracker.lmna
```

Each phase is reported on its own, since what a slow start costs is only
actionable if you know which phase is slow. The run is also reported in
tenths, so a cost that grows with the number of starts shows as a trend
instead of disappearing into one number. `--iterations` sets the sample count.

## Measuring a frame of a large editor

`lumenc` carries a benchmark for what one frame costs in an app at the size a
paint program reaches: a canvas drawing a stack of large pixel buffers with
blend modes, beside about two thousand elements of panels and lists. It runs
the real pipeline with no window, on either renderer, and times idle ticks, a
repaint of an unchanged frame, a pan, a brush stroke, rewriting every buffer,
and hiding and freeing one:

```sh
cargo bench -p lumenc --bench editor_frame -- gpu buffers=2,8,32
cargo bench -p lumenc --bench editor_frame -- cpu buffers=32 side=4096 frames=30
```

Each frame is split at the instants `FrameTiming` records (update, extract,
encode, submit), plus the time the GPU took to finish it. Built with
`--features profiling` and run with `LUMEN_BENCH_TRACE=1`, it also writes every
system's spans to `lumen-trace.json`.

## Comparing against other toolkits

[guibench](https://github.com/lumen-fx/guibench) implements the same four apps
in Lumen and in eight other GUI toolkits, and measures startup, scrolling,
interaction, memory, and size the same way for each. The Lumen versions live in
`benches/guibench`; guibench builds `lumenc` from a Lumen checkout and runs them
from there. A change that breaks one of those apps fixes it in the same pull
request. To run the suite against your checkout, clone guibench beside it (or
point `LUMEN_REPO` at it) and follow the guibench README.

## Language server and editor extension

The language server is a normal workspace binary:

```sh
cargo build --release -p lumen-lsp
```

That produces `lumen-lsp` in the target directory. It links the compiler
library without the runtime, so it builds quickly and starts without touching a
GPU.

The VS Code extension lives in `tools/vscode-lumen` and is TypeScript:

```sh
cd tools/vscode-lumen
npm install
npm run compile
npm run package
```

`compile` emits the extension entry point; `package` produces a `.vsix` you can
install into VS Code directly.

The extension finds its binaries by searching the workspace target directories
(honoring `CARGO_TARGET_DIR`) and then `PATH`. Point it at a specific build
with the `lumen.serverPath` and `lumen.lumencPath` settings, or turn the search
off entirely. Its live preview drives `lumenc run --headless` and the
screenshot path, so it never opens a window either.

The JetBrains plugin lives in `tools/jetbrains-lumen` and is Kotlin on Gradle.
It needs JDK 21:

```sh
cd tools/jetbrains-lumen
./gradlew buildPlugin
./gradlew verifyPlugin
```

`buildPlugin` writes an installable zip to `build/distributions/`, and
`verifyPlugin` runs the JetBrains Plugin Verifier over it. `./gradlew runIde`
starts a sandbox IDE with the plugin loaded. The build copies the TextMate
grammars out of `tools/vscode-lumen`, so a grammar fix reaches both editors.

## Documentation

The documentation site is built with Zensical from `docs/`:

```sh
cd docs
uv run zensical build --strict
```

`--strict` turns broken links and unknown navigation entries into errors. The
navigation lives in `docs/zensical.toml`.

The test suite compiles the code blocks on those pages that are complete
programs, because a reader copies them verbatim. Two rules decide which blocks
those are:

- A candela block is a whole script when it carries the prelude import line
  `import "lumen.cdl";`. Every shipped script opens with it, so a block that
  has it is offering itself as something to copy, and it is compiled with
  `lumenc check`. That includes the `fn main() {}` candela requires; a block
  without one fails the gate.
- A markup block is a whole document when it opens `<root` and its last line
  closes it. The check writes a placeholder for every file its `src` attributes
  name, so what fails is the block rather than art a page cannot ship.

Anything else is an excerpt and is left alone. To show a fragment of a script,
leave the import line out and let the prose say where the lines go.

The Rust API documentation is separate from that site and comes from the crates
themselves:

```sh
cargo doc --workspace --no-deps
```

The same build is published on every push to `main` and serves the crate docs
for the current tree at [api.lumenfx.dev](https://api.lumenfx.dev).

Every change that adds, changes, or removes something a user can observe
updates the matching page in the same commit. That includes tags, attributes,
CSS properties, `lumen.toml` keys, CLI flags, scripting builtins, defaults, and
supported platforms.

## Third-party licences

`about.toml` holds the accepted-licence allowlist for the dependency graph.
Regenerate the attribution page with `cargo about`:

```sh
cargo about generate about.hbs > third-party-licenses.html
```

A licence that is not on the allowlist shows up as an error, which is the point:
a new dependency carrying an unexpected licence gets noticed before it ships.

`THIRD-PARTY-LICENSES`, the plain-text report every archive and packaged app
carries, is regenerated by the release workflow from the same allowlist and
committed to `main` when it changed, so nobody has to remember it. To see what
the next release would write, run
`cargo about generate about.hbs -o THIRD-PARTY-LICENSES`.

## Where to go next

- [Architecture](architecture.md) for the crate map and how a frame is
  produced.
- [Writing plugins](plugins.md) for extending the runtime from Rust.
