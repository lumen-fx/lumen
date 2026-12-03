# Install Lumen

Installing Lumen gives you `lumenc`, the command you use to create, run, and
package apps, the Lumen runtime library it loads, the launcher a packaged app
is built from, the [runtime modules](#runtime-modules) an app can declare, the
candela standard library scripts import, and the app
[templates](templates.md) `lumenc new` writes. You do not need a Rust toolchain
to build apps, or to package one for someone else.

Every release install also carries `lumen-server`, the server that runs a
[server-rendered site](../guides/server-rendering.md#running-in-production) in
production and the one `lumenc web --serve` starts. It is published as a
container image too, `ghcr.io/lumen-fx/lumen-server`, for Linux on x86_64 and
aarch64. It also carries `lumen-lsp`, the
[language server](../reference/tooling.md#language-server) the editor
integrations start; they find it beside `lumenc`. And it carries
`lumen-crash`, the [crash helper](../guides/packaging.md#when-the-app-crashes)
that `lumenc package` copies beside every app it packages.

## Linux and macOS

```sh
curl -fsSL https://lumenfx.dev/install.sh | sh
```

The installer resolves the current release, downloads the archive for your
platform, and unpacks it under `~/.lumen`. It prints what it is about to do and
asks before writing anything.

Every release publishes a `sha256sums.txt` covering its assets. The installer
downloads that file first and checks the archive against the line for it;
anything that does not match is not installed.

Builds are published for Linux and macOS on x86_64 and aarch64. The Linux
builds need glibc 2.36 or newer: Debian 12, Ubuntu 24.04, Fedora 37, or a
later release. Ubuntu 22.04 and RHEL 9 ship an older glibc and are not
supported. The installer needs `curl` or `wget`, and `sha256sum` or `shasum`.

Afterwards, `lumenc` lives in `~/.lumen/bin`. If that directory is not on your
`PATH`, the installer offers to add a line to your shell's startup file, and
tells you the line to add if you decline. Open a new shell and check:

```sh
lumenc --version
```

The install also carries a shell completion script for bash, zsh, and fish
under `~/.lumen/share`, and prints the one line your shell needs to load it.
See [shell completions](../reference/cli.md#completions).

### Runtime modules

Some capabilities live outside the engine, in libraries the runtime loads at
startup: audio, canvas, docks and windows, commands, stored values, cookies,
WebSockets, and the browser-only ones a web build uses (the page's JavaScript, the browser around it, SVG drawings). An
app asks for one by name under [`[dependencies]`](../reference/lumen-toml.md#dependencies)
in `lumen.toml`, which lists the modules and their config keys;
[scripting](../guides/scripting.md) covers the calls each one adds.

The script hosts are modules too: candela's compiler, which `lumenc run`,
`check` and `build` compile scripts with, and the bytecode host a packaged app
runs its scripts on, plus the deprecated Rhai and Lua hosts. An app never
declares them; Lumen loads the one each script needs.

The installer downloads them with the toolchain, from the module archive
published with the same release, and unpacks them into the same tree, so the
libraries sit in `~/.lumen/bin` beside the engine, which is where the runtime
looks for them. `--no-modules` installs the toolchain without them, and such a
toolchain runs and builds no script. Each module's `lumen-module.toml`, which
lists the markup tags it brings, the web halves of the modules, which
`lumenc web` puts into a site, and the descriptors that say which module runs
which script language, come with the toolchain itself under
`~/.lumen/bin/modules`, so a build does not need the module archive to read
them. On
Windows there is no module archive: the script hosts are compiled into
`lumenc.exe` and `lumen.dll`. The
setup-lumen action installs them the same way on Linux and macOS runners; see
[Continuous integration](#continuous-integration).

`LICENSE`, `NOTICE` and `THIRD-PARTY-LICENSES` land at the root of the prefix,
carrying the license text of the toolchain and of everything it is built from.
`lumenc package` copies them into each app you package.

An app whose modules are missing prints one line per module,
`lumen-runtime: MODULE LOAD FAILED: <name>`, with the paths it probed under
it, then keeps running with every call into that module's namespace failing.
To put the modules in place, run the installer again with `--force`; a plain
rerun at the same version stops at "Already up to date" and changes nothing:

```sh
curl -fsSL https://lumenfx.dev/install.sh | sh -s -- --force
```

### Installer options

| Option | Effect |
| --- | --- |
| `--prefix DIR` | Install root. Default `~/.lumen`. |
| `--version VERSION` | Install a specific release and pin to it. |
| `--no-confirm` | Accept the defaults without prompting. |
| `--no-modify-path` | Never write to a shell startup file. |
| `--no-modules` | Skip the bundled runtime modules, script hosts included, and install the toolchain alone. |
| `--no-lpm` | Skip `lpm`, the package-registry client. |
| `--force` | Reinstall even when already at the target version. |
| `--uninstall` | Remove every file the installer wrote. |
| `-h`, `--help` | Show the installer's own help. |

`LUMEN_PREFIX` sets the install root like `--prefix`.

To pass options through the pipe, hand them to `sh`:

```sh
curl -fsSL https://lumenfx.dev/install.sh | sh -s -- --prefix ~/tools/lumen
```

### The package registry client

`lpm` resolves the packages an app declares and downloads them. It goes to
`~/.local/bin/lpm`, outside the prefix, because one copy serves every
toolchain on the machine and `lumenc` looks for it there. You do not have to
put that directory on your `PATH`; add it if you want to run `lpm` yourself.

`--no-lpm` skips it, and `lumenc` installs it the first time an app names a
registry package.

### Uninstall

```sh
curl -fsSL https://lumenfx.dev/install.sh | sh -s -- --uninstall
```

The installer records every path it writes, so an uninstall removes exactly
those files and nothing else. A `PATH` line added to a shell startup file stays
behind; delete it by hand, and so does `lpm`, which sits outside the prefix.

### Homebrew

```sh
brew tap lumen-fx/lumen
brew install lumen
```

The formula unpacks the same release archive the script installs, so `lumenc`,
the runtime library, the launcher, `lumen-server`, `lumen-lsp`, `lumen-crash`, the candela standard
library, the app templates, and the web halves of the first-party
[modules](../reference/lumen-toml.md#dependencies) all come with it. `brew upgrade lumen` moves you
to a newer release.

A Homebrew install carries no [runtime modules](#runtime-modules) and no shell
completions, and it never checks for updates on its own, because Homebrew owns
when the version moves. Use the script installer if you want any of those.

## Windows

Download and run the per-user installer for your machine:

```
https://github.com/lumen-fx/lumen/releases/latest/download/lumen-windows-x86_64.msi
https://github.com/lumen-fx/lumen/releases/latest/download/lumen-windows-aarch64.msi
```

It installs under your user profile, so it needs no administrator rights, and
it adds `lumenc`, `lumen-server`, and `lumen-lsp` to your user `PATH`. Open a new terminal
afterwards. Remove it from Settings > Installed apps, which also removes the
`PATH` entry.

Each release also publishes `lumen-windows-x86_64.zip` and
`lumen-windows-aarch64.zip`, portable archives you can unpack anywhere. A
portable copy never checks for updates; you replace it by unpacking a newer
zip.

A Windows install carries no runtime modules, so an app that declares
[`[dependencies]`](../reference/lumen-toml.md#dependencies) starts without
them and says so in one line on stderr.
[`lumenc package --static`](../guides/packaging.md#one-self-contained-executable)
compiles them into the executable instead.

### Scoop

```
scoop bucket add lumen https://github.com/lumen-fx/lumen
scoop install lumen
```

The Lumen repository is the bucket, so adding it clones the repository. The
earlier `lumen-fx/scoop-lumen` bucket no longer receives releases; if you added
it, run `scoop bucket rm lumen` first, then the two commands above.

Scoop installs the portable zip rather than the MSI, so the two never end up
side by side. It puts `lumenc`, `lumen-server`, and `lumen-lsp` on your `PATH`.
`scoop update lumen` moves versions and `scoop uninstall lumen` removes it.
Like the zip, it carries no [runtime modules](#runtime-modules) and does not
check for updates on its own.

## Platforms with no build

Releases cover Linux, macOS, and Windows, each on x86_64 and aarch64. On
anything else install from source:

```sh
cargo install lumenc --locked
```

`--locked` builds with the dependency versions the release was tested with;
without it cargo picks the newest compatible ones, and a newer release of a
dependency can break the build.

This needs a Rust toolchain and a C compiler. It builds `lumenc` with the
engine compiled in, so `lumenc check`, `build`, and `run` work, and puts the
candela standard library (`libs/`) beside the installed binary. Expect it to
take a while: it is compiling the engine.

It does not build the runtime library, the launcher, or the `lumen-crash`
helper that `lumenc package` assembles an app folder from. Build them from a
Lumen checkout of the same version with `cargo build --release -p lumen -p
lumen-launcher -p lumen-crash`, and point `LUMEN_LIB_DIR` (or `lumenc package
--lib-dir`) at `target/release`. The files `lumenc web` and
`lumenc package --target` download come from the release matching the
installed `lumenc` version.

A source install does not carry the app templates, because cargo keeps only the
binary it installed. `lumenc new` wants a release install, or a clone of the
[template repository](templates.md) you were going to scaffold from. The same
goes for the data files of the first-party
[modules](../reference/lumen-toml.md#dependencies): a build of an app
declaring one wants a release install, or `--lib-dir` naming a directory whose
`modules/<name>/` holds the module's `lumen-module.toml` and, for a
`lumenc web` build, its `web/`.

It does not build the [runtime modules](#runtime-modules) either, so the
capabilities behind [`[dependencies]`](../reference/lumen-toml.md#dependencies)
need a release install.

Nor does it build `lumen-server`, which `lumenc web --serve` runs. Build it
from a Lumen checkout of the same version with `cargo build --release -p
lumen-server`, and point `LUMEN_SERVER` at the binary. The language server is
the same: build it with `cargo build --release -p lumen-lsp` and put it beside
`lumenc` or on your `PATH`.

## Nightly builds

A build of `main` goes up every night as a prerelease, on one tag:

```
https://github.com/lumen-fx/lumen/releases/tag/nightly
```

Take one to try a fix or a feature before it is released. It carries the same
archives a release does, and the notes on it name the commit it was built from.
The same run pushes the server image as `ghcr.io/lumen-fx/lumen-server:nightly`.

On Linux and macOS, install one by naming the tag:

```sh
curl -fsSL https://lumenfx.dev/install.sh | sh -s -- --version nightly --force
```

The installer unpacks it under the prefix with its runtime modules, the same
as a release, and pins the install to `nightly`, so `lumenc` never offers to
replace it with a release. Every night is published under the same tag, so
`--force` is what replaces the nightly you already have with the latest one.
Run the installer again without `--version` to go back to the current release
and lift the pin. On Windows, download `lumen-windows-x86_64.zip` and unpack it
yourself.

Nothing reaches for a nightly on its own. A plain `install.sh`, the
setup-lumen action, and `lumenc`'s own update check all resolve the current
release, and a prerelease is not one, so a nightly arrives only on a machine
that asked for it.

Three things to expect from a nightly:

- There is no Windows installer, only the portable zip. An installer would
  share product identity with a released install and take it over.
- `lumenc --version` reports the version `main` carries, which no release is
  behind. It does not say which night you have; the commit in the notes does.
- `lumenc web`, `lumenc package --target`, and `lumenc package --static`
  download their extra files (the browser runtime, other platforms' launchers,
  the link kits) from the nightly prerelease, so they pair with the nightly
  compiler, whether you installed the nightly or unpacked its zip. They are
  cached until you reinstall or unpack a newer zip. A link kit only matches the
  nightly it was published with, so after a new night has gone up, reinstall
  with `--force` before packaging, or point `LUMEN_LINK_KIT_DIR` at a kit you
  recorded from your build.

Every night's assets replace the last, so a link keeps working and the build
before it is gone. Keep a copy if you need one to stay around.

## Staying up to date

An installed `lumenc` looks for a newer release at most once a day and prints a
single line when it finds one:

```
lumenc 0.2.0 is available (you have 0.1.0). Update: curl -fsSL https://lumenfx.dev/install.sh | sh
```

In a terminal it then offers to update for you. On Linux and macOS that reruns
the installer. On Windows it downloads the new installer and runs it once the
current command exits, because Windows cannot replace a running `lumenc.exe`.

The check is deliberately quiet:

- Only the commands you type by hand are checked: `run`, `check`, `build`,
  `bundle`, `new`, `fmt`, and `i18n`. Automation subcommands stay silent.
- Only an installed copy checks. A copy built from source, or unpacked from the
  portable Windows zip, never reaches the network.
- Anything with `--headless`, a non-terminal stderr, or a `CI` environment
  variable turns it off.
- `LUMEN_NO_UPDATE_CHECK` set to any non-empty value turns it off everywhere.

### Pinning a version

Install with `--version` to hold a project on a known release:

```sh
curl -fsSL https://lumenfx.dev/install.sh | sh -s -- --version 0.1.0
```

A pinned install is never offered a newer release, and the files it downloads
later stay on the pinned version: `lumenc package --target` and `lumenc web`
fetch from the release the pin names. Run the installer again without
`--version` to lift the pin.

Releases from before `sha256sums.txt` was published cannot be installed this
way; the installer has nothing to verify them against and stops.

## Continuous integration

A GitHub Actions workflow installs the toolchain with the setup-lumen action
instead of the script above, which prompts and writes to a shell startup file:

```yaml
steps:
  - uses: actions/checkout@v4
  - uses: lumen-fx/lumen/tools/setup-lumen@main
  - run: lumenc check .
```

It runs on Linux, macOS, and Windows runners, downloads the release built for
the runner, checks it against the release's `sha256sums.txt`, and puts `lumenc`
on `PATH`. Pass `version` to hold a workflow on a release:

```yaml
  - uses: lumen-fx/lumen/tools/setup-lumen@main
    with:
      version: "0.1.0"
```

On a Linux or macOS runner it also installs the
[runtime modules](#runtime-modules), so a job can run an app that declares them
under `[dependencies]`. A Windows runner gets none, for the same reason a
Windows install does. Pass `modules: false` to leave them out of a job that
only checks or formats an app:

```yaml
  - uses: lumen-fx/lumen/tools/setup-lumen@main
    with:
      modules: false
```

The unpacked toolchain is kept in the workflow cache, keyed on the release, the
runner's platform, and whether the modules came with it, so later runs skip the
download.

Two things behave differently in a workflow than on a workstation. The update
check never runs: a `CI` environment variable turns it off, and an unpacked
archive has no install receipt to check against in the first place. And
`lumenc run` loads the runtime library, which on Linux links GTK, ALSA, X11,
and Wayland; a job that runs an app installs those first, while `check`, `new`,
and `fmt` need none of them.

The action's own inputs and outputs are documented with it, in
[tools/setup-lumen](https://github.com/lumen-fx/lumen/tree/main/tools/setup-lumen).

## Next

- [Write your first app](first-app.md).
- [Every `lumenc` subcommand and flag](../reference/cli.md).
- [Build Lumen from source](../contributing/building-lumen.md) if you want to
  work on the framework itself.
