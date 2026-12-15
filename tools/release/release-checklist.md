# Release checklist

How to cut a Lumen release. A release is one click: running
`.github/workflows/release.yml` by hand checks `main`, updates the license
report, and tags the release, and the tag starts the run that builds the
assets with `.github/workflows/build-toolchain.yml`, publishes them, starts
every channel that follows, and moves `main` to the next version. No step is
done by hand and no target has a manual upload step. Asset names are
load-bearing, because `tools/release/install.sh` looks them up verbatim, so
the workflow generates them rather than anyone typing them.

| Asset                          | Built by                              |
| ------------------------------- | -------------------------------------- |
| `lumen-linux-x86_64.tar.gz`    | GitHub Actions, `ubuntu-24.04`, in `debian:12` |
| `lumen-linux-aarch64.tar.gz`   | GitHub Actions, `ubuntu-24.04-arm`, in `debian:12` |
| `lumen-macos-aarch64.tar.gz`   | GitHub Actions, `macos-latest`         |
| `lumen-macos-x86_64.tar.gz`    | GitHub Actions, `macos-26-intel`       |
| `lumen-modules-<target>.tar.gz` | the same Unix legs, one each           |
| `lumen-linkkit-<target>.tar.gz` | every leg, one each                    |
| `lumen-enginekit-<target>.tar.gz` | every leg, one each                  |
| `lumenui-engine-<target>.tar.zst` | `lumenui-engine.yml`, every target   |
| `lumenui-engine-<target>.json` | `lumenui-engine.yml`, every target     |
| `lumen-windows-x86_64.msi`     | GitHub Actions, `windows-latest`       |
| `lumen-windows-x86_64.zip`     | GitHub Actions, `windows-latest`       |
| `lumen-windows-aarch64.msi`    | GitHub Actions, `windows-11-arm`       |
| `lumen-windows-aarch64.zip`    | GitHub Actions, `windows-11-arm`       |
| `sha256sums.txt`               | GitHub Actions, the publish job        |

`lumen-modules-<target>.tar.gz` carries the bundled runtime modules (every
module under `std/`, as `.github/scripts/first-party-modules.sh` lists them),
built by the same cargo invocation as the engine so their build ids match it, in the same `bin/` layout as the toolchain archive.
`install.sh` unpacks it over the same prefix. Windows has no modules archive:
no engine dylib exists there, so a module's plugin is compiled into the app
instead of loaded.

`lumen-linkkit-<target>.tar.gz` carries the link kit: the recorded link line
of the static launcher, every file that link read, and a `manifest.json`
describing how to replay it. It is what `lumenc package --static` replays to
put an app's declared modules inside one executable on a machine with no Rust
toolchain, so unlike the modules archive it is published on every platform.
The files are LLVM bitcode, and the kit carries the toolchain's `rust-lld`,
which runs link-time optimization over them when an app is packaged.
`install.sh` never fetches it; `lumenc` downloads it when that command needs
it, the way it downloads the browser runtime.
`docs/src/contributing/building-lumen.md` says what the kit holds and why it
is the size it is.

`lumen-enginekit-<target>.tar.gz` carries the engine kit: the recorded link of
the engine's shared library (`liblumen_engine` on Linux and macOS, `lumen.dll`
on Windows) and every file that link read. `lumenc package` replays it to give
each app an engine carrying only the capabilities the app uses. Like the link
kit it is published on every platform, `install.sh` never fetches it, and
`lumenc` downloads it the first time a package needs it.

`lumenui-engine-<target>.tar.zst` carries the prebuilt engine the published
`lumenui` crate links: the compiled crates of `lumenui-engine`
(public/lumenui/rust/engine) for that target, the runtime modules the
`lumenui-<name>` crates re-export (`lumen-canvas`, `lumen-commands`, `lumen-dock`, `lumen-surface`), the
proc-macro libraries they use, and any native library they link without carrying, collected by
`tools/release/lumenui-engine.py`. `lumenui-engine-<target>.json` is its
manifest (the rustc that built it, the target, the Lumen version, every file
with its checksum), published on its own so an app's build checks the compiler
before downloading the archive. `lumenui`'s build script fetches both from the
release tagged with its own version; `install.sh` never does. Each set is
proven before it uploads: an app depending on `lumenui` alone is built from it,
with a check that no engine crate compiled, and run headless, and so is each
module's smoke app, on `lumenui` and that module's generated crate (the canvas
one renders a pixel buffer and checks the frame).

The `.msi` is the Windows install channel and the `.zip` is the portable
alternative, so the Windows leg publishes both. `install.sh` never fetches
either one: on Windows it prints the `.msi` URL and stops.

`sha256sums.txt` is `sha256sum` output covering every other asset in the
table, one `<hex>  <filename>` line each. The publish job generates it from
the artifacts it is about to upload, so a partial release (one build leg
failed) gets a checksum file listing exactly what it published.

Every leg builds natively for its own target; none of this is cross-compiled.
`linux-aarch64` and `macos-x86_64` have no equivalent leg in `ci.yml`, whose
matrix is `ubuntu-latest`, `macos-latest`, and `windows-latest` only, so a
regression specific to either one only shows up when a release is cut, not on
every pull request.

There is one component, `lumen`, meaning `lumenc`, the `liblumen` runtime
library (the `lumen` crate, built as a shared library), `lumen-launcher`, the
stub `lumenc package` copies to make an app executable, `lumen-server`, the
production server for sites `lumenc web --render ssr` builds, `lumen-lsp`,
the language server the editor integrations start, and `lumen-crash`, the
crash helper `lumenc package` copies beside every app. Lumen's candela
scripting support is compiled into `liblumen` directly; there is no separate
candela binary and nothing here builds or ships one. The standalone candela
language toolchain is a different product with its own repository
(`lumen-fx/candela`) and its own release process, and is out of scope for this
checklist.

`lumen-server` also ships as a container image, `ghcr.io/lumen-fx/lumen-server`,
for `linux/amd64` and `linux/arm64`. It is the one thing a release publishes
outside the GitHub release, and it is not an asset: the image carries the same
binary the two Linux archives do, copied in rather than rebuilt.

## One-time setup

- Actions enabled on the repository (already on).
- `REPIN_DEPLOY_KEY`, holding the private half of the repository's write
  deploy key. The release writes to the repository four times, and each write
  goes over SSH with this key: the license commit, the version bump, and the
  Scoop bucket commit to `main`, whose ruleset requires a pull request and lets
  deploy keys past it, and the release tag itself. A push made with the
  workflow's own `GITHUB_TOKEN` would raise no workflow events, so a tag pushed
  that way would start no release and a commit pushed that way would get no
  `ci` run.
  `grammar-pins.yml` uses the same key to repin the editor grammars.
- Publishing the release needs no other secret: the release job uses the
  built-in `GITHUB_TOKEN` (`contents: write`, scoped to that job only).
- Publishing to the package managers afterwards does need credentials, one per
  channel; see the section on them below.
- Pushing the server image needs no secret either: the image job uses the
  built-in `GITHUB_TOKEN` with `packages: write`, scoped to that job. After the
  first push, open the `lumen-server` package under the `lumen-fx` organization
  and check that it is public and linked to this repository; GHCR can create a
  new package as private, and a private image cannot be pulled without a login.

## Cutting a release

Run the `release` workflow on `main` and type the version to release:

```sh
gh workflow run release -f version=X.Y.Z
```

or open the Actions tab, pick `release`, choose "Run workflow" with `main` as
the branch, and type `X.Y.Z` into the version box. That is the whole release.
Everything after it happens in CI.

`X.Y.Z` is the version the workspace `Cargo.toml` on `main` already carries.
The previous release set it (see [After the release](#after-the-release)), so
it is usually the next patch. Typing it back is the confirmation: the run stops
if it differs, so a release is never cut for a version you did not expect. To
release a different version, set it first with
`tools/release/bump-version.py <version>`, land that as a pull request, and
type the new number.

Before you click, read `docs/migration/unreleased/` on `main`. Those notes are
this release's migration guide, and their headings go into the release body,
so fix a note now rather than after the tag. A breaking pull request that
merged without one needs its note added first (CONTRIBUTING.md, Breaking
changes). The run checks that every note has a heading and shows the section
it will publish on its summary page; it cannot tell whether the notes are
complete.

## What the click does

The run you start is the cut. It builds nothing; it decides what is released
and tags it, in three jobs.

1. **check what is being released.** The commit released is the one `main` was
   at when you clicked. The job refuses to go on, and says why, when:
   - the run was started on a branch other than `main`;
   - the typed version is not the one in `Cargo.toml`;
   - `vX.Y.Z` is already tagged, or is not newer than the last release;
   - `ci` on that commit already finished without passing;
   - a migration note does not start with a `# ` heading.

   Nothing has been written anywhere when this job fails.
2. **regenerate the third-party licenses.** Runs `cargo about generate
   about.hbs -o THIRD-PARTY-LICENSES` with the cargo-about version pinned in
   `release.yml`. Every archive, the MSI, and every app `lumenc package` writes
   carries this file, so a stale one ships the wrong license text. If the file
   changed, the job commits it straight to `main`, on top of the commit you
   clicked on, as `chore(license): bring THIRD-PARTY-LICENSES up to date for
   vX.Y.Z`. If the command stops on a license it does not recognise, read that
   license and add it to the `accepted` list in `about.toml` (by pull request),
   rather than dropping the crate from the report.
3. **tag the release.** Waits for the `ci` run on `main` for the commit to tag:
   the license commit if there was one, otherwise the commit you clicked on.
   It gives up after two hours. When that run passes, it pushes `vX.Y.Z` on
   that commit and then looks for the release run the tag started, and links
   it from the summary page.

Two clicks cannot race: every cut shares one concurrency group, so a second
click waits for the first and then stops on the tag the first one pushed.

A `v` tag pushed by hand starts the same release run, but skips every check
above and the license update. The click is the way to cut a release.

## What the release run does

The tag push starts `release.yml` again, this time as the release itself:

1. Checks that the tag matches the workspace version. They cannot disagree on
   a tag the click pushed; the check is there for a hand-pushed one, since the
   MSI's version, the install receipt, and `lumenc --version` all read from
   these two places.
2. Settles the `lumenc new` templates: one commit of each template repository
   under `lumen-fx` (`blank`, `hello`, `counter`, `form`, `todo`, `dashboard`,
   `settings`, `hotkeys`), read from that repository's `main` once, so every
   build leg packages the same trees. The template repositories are not tagged
   for a Lumen release; whatever is on their `main` when the release builds is
   what it ships. The commits are on the build's summary page and in the
   release body.
3. For each target:
   - checks out at the tag and builds `lumenc`, `liblumen`, the launcher
     stub, `lumen-server`, `lumen-lsp`, and `lumen-crash` in release mode
     (`cargo build --release` with `-p lumenc`, `-p lumen`,
     `-p lumen-launcher`, `-p lumen-server`, `-p lumen-lsp`, and
     `-p lumen-crash`; the
     workspace `[profile.release]` already strips symbols, so there is no
     separate strip step);
   - downloads the templates at the commits settled above with
     `tools/fetch-templates.sh`;
   - packages `bin/lumenc` (`lumenc.exe` on Windows), the liblumen shared
     library, `bin/lumen-launcher`, `bin/lumen-server`, `bin/lumen-lsp`, and
     `bin/lumen-crash` into one archive,
     all in the *same* `bin/` directory, along with the three trees `lumenc` reads from beside
     itself: the candela standard library in `bin/libs`, the templates in
     `bin/templates`, and the web halves of the first-party modules, copied
     from each `std/<module>/web`, in `bin/modules/<name>/web`. See the note on `public/lumenc/src/link/loader.rs` below;
   - on macOS, rewrites the install name of every shared library it packaged,
     and every reference to one, to `@rpath/<file name>`, then re-signs what
     it touched. `ld64` writes the path a library was built at into the
     library itself and into everything that links it, and an rpath answers
     only a name that starts with `@rpath/`, so an archive left as linked
     runs on the machine that built it and nowhere else;
   - unpacks the archives it just built into a fresh prefix, the way
     `install.sh` does on a user's machine, runs the `lumenc` inside it, and
     checks that it reports the version being built. It also reads back what
     every shipped binary asks the loader for and fails on anything outside
     the archive that the operating system does not own; launching the binary
     is not enough on its own here, because a path into the build tree still
     resolves on the machine that has the build tree;
   - on Linux, reads the glibc symbol versions every shipped ELF file needs
     and fails if any is above the 2.36 floor. A binary takes the versions of
     the glibc it was linked against, which is why the whole Linux leg runs in
     a Debian 12 container (glibc 2.36) rather than on the runner;
   - on Windows, also stages an install receipt and builds
     `lumen-windows-<arch>.msi` from `tools/release/msi/lumen.wxs`. The
     receipt is staged after the zip is closed, so only the MSI carries one: a
     receipt
     marks a copy as installed, and an installed copy is the only kind that
     checks for updates;
   - once every target has finished (or failed), hashes every archive that
     did get built into `sha256sums.txt`, creates the release for the tag if
     it does not exist, and uploads the archives and the checksum file.

   Beside the per-target archives it builds the browser runtime once, as
   `lumen-web.tar.gz`. That pair is WebAssembly, so it is the same file on
   every platform; `lumenc web` downloads it the first time a site needs it,
   from the release it resolves through the releases page. The recipe is
   `.github/scripts/build-web-runtime.sh`, the same script `ci.yml` measures
   and runs a browser against.

   A single failed target does not block the others: the publish step runs
   even if a build leg failed, and only what succeeded gets uploaded.

4. Writes the release body. When the tag's tree has migration notes in
   `docs/migration/unreleased/`, `tools/release/migration-notes.sh` puts a
   section at the top: `## Migrating from <previous release>`, a link to
   `https://docs.lumenfx.dev/migration/vX.Y.Z/`, and the heading of each note.
   A `## Templates` section follows, naming the commit of each template. Below
   both comes GitHub's generated list of merged pull requests. The body is
   written only when the release is created, so a re-run leaves an edited body
   alone.

5. Goes on to the four channels a release feeds, each in the workflow that
   owns it and each checked out at the tag: `publish.yml` for crates.io (the
   PyPI upload is a job of `release.yml` itself), `publish-packages.yml` for the OS package managers,
   `publish-extensions.yml` for the editor marketplaces, and `site-rebuild.yml`
   for the docs site. They appear as jobs of the release run rather than as
   runs of their own.

   `release.yml` calls them instead of each one waiting on the release,
   because the release is created with the built-in `GITHUB_TOKEN` and GitHub
   raises no workflow events for anything that token writes. A workflow
   triggered by `release: published` never starts here.

   The run also pushes the server image, through `server-image.yml`, once the
   release is published. It takes `lumen-server` out of the two Linux archives
   and builds `web/server/Dockerfile` for both architectures, tagged `vX.Y.Z`
   and `latest`. A tag in any other shape pushes its own tag and leaves
   `latest` alone. A failed Linux leg fails the image job; a failed macOS or
   Windows leg does not. It has no manual trigger, because the binaries it
   copies are artifacts of the release run: re-run the failed job from that run
   instead.

   Every one of the four keeps a manual trigger in the Actions tab, so a leg that
   failed is re-run on its own rather than by cutting another release, and a
   leg missing its credential verifies instead of uploading. Each of those
   files lists the credentials it wants at the top.

   `publish.yml` and `publish-extensions.yml` both ask their registry what it
   already holds and upload only what is missing, so re-running either one is
   safe. A leg that already uploaded says so and does nothing; a leg that did
   not uploads on the re-run.

   The editor clients are numbered as the tools they are, on their own
   schedule, not on the toolchain's. An extension therefore ships only when its
   own version moves, so a change to one bumps
   `tools/vscode-lumen/package.json` or `tools/jetbrains-lumen/gradle.properties`
   in the same commit. A release carrying an unchanged extension publishes
   nothing and says which registry already holds that version.

6. Moves `main` to the next version; see [After the release](#after-the-release).

When the run is done, work through [Verify](#verify) against the published
release.

## When a job fails

Every job says what stopped it. What to do depends on how far the release got,
and the tag is the line: before it, start again; after it, re-run.

**Before the tag** (the run you clicked). Nothing outward-facing has happened,
so fix the cause and click again. A second click is always safe here.

- `check what is being released` failed. Nothing was written. Its message
  names the fix: type the right version, start from `main`, fix `main` until
  `ci` passes, or fix the migration note it names.
- `regenerate the third-party licenses` failed on an unknown license. Add it to
  `about.toml` by pull request, wait for it to merge, and click again.
- The license commit could not be pushed. Either `main` moved after you
  clicked, and clicking again picks up `main` as it is now, or the deploy key
  is gone or no longer bypasses the ruleset on `main`; restore it first.
- `tag the release` failed waiting for `ci`. A license commit, if there was
  one, is already on `main`, which does no harm. Fix what failed on `main` (or
  re-run the failed `ci` jobs if it was a flake) and click again; the next cut
  finds the license file current and waits on `main`'s new head. A `ci` run
  reported as cancelled means a newer push to `main` replaced it; click again.
- `tag the release` failed after pushing the tag, because no release run
  appeared. Look in the Actions tab first; GitHub can be slow to start a run. If
  there is still none, the tag push raised no event. Delete the tag
  (`git push origin :refs/tags/vX.Y.Z`), check that `REPIN_DEPLOY_KEY` is a
  deploy key and not some other credential, and click again.

**After the tag** (the release run). The tag is public, so never delete and
re-cut it; repair the run instead.

- A build leg failed. Fix the cause on `main` if it is in the tree; if it was
  a runner or network failure, open the release run and choose "Re-run failed
  jobs". That re-runs only what failed and what depends on it, and the publish
  job uploads with `gh release upload --clobber`, which replaces same-named
  assets rather than failing on them. "Re-run all jobs" is safe too, but it
  rebuilds every target and settles the templates afresh from their `main`.
  A fix that has to change the tree cannot reach this release: the tag is
  fixed, so ship it in the next one.
- A channel failed (registries, package managers, extensions, site). Re-run
  that job from the release run, or start its own workflow from the Actions
  tab; each one publishes only what is missing.
- The server image failed. Re-run that job from the release run; it copies
  that run's binaries, so it has no trigger of its own.
- The bump failed. See [After the release](#after-the-release).

## After the release

Check that `main` moved on. The release's last job commits
`chore: set the workspace version to X.Y.Z+1` straight to `main`, so the
click is the whole release and there is nothing left to merge.

The same commit moves the migration notes the tag shipped with from
`docs/migration/unreleased/` to `docs/migration/vX.Y.Z/`, with
`tools/release/release-fragments.sh`. It moves exactly the notes in the
tag's tree, so a note merged after the tag stays in `unreleased/` for the
next release. The notes move even when the version does not because `main`
is already at the next version; then the commit is
`docs: file the vX.Y.Z migration notes under their release` and carries
only the move.

From there `main` carries a version with no release behind it, which is the
point: `main` builds identify themselves as the version they will become,
and the next click releases exactly that version.

That is safe because nothing turns a version number into a download
address. Every version-keyed lookup asks the releases page what exists:
`lumenc` resolves the release its toolchain files come from through its
install receipt, the release tag the release workflow built it with, a
question to the releases page about its own version's `sha256sums.txt`, or
`releases/latest`, in that order; the update check compares against
`releases/latest`. A number with no tag behind it finds nothing and falls
through to the newest release.

The commit is pushed over SSH with the write deploy key in
`REPIN_DEPLOY_KEY`, and `ci` runs against it on `main` like any other
commit. Pushing it with the workflow's own `GITHUB_TOKEN` instead would land
it with no run behind it at all, and the ruleset on `main` takes no pusher
but a deploy key.

The bump is always the next patch, whatever kind of release the tag was.
To go somewhere else, run `tools/release/bump-version.py 0.2.0` and land
that. The script takes the version to set and moves every place the version
is written out: the workspace package, each internal dependency pin,
`public/lumen-dylib` (outside the workspace, so it cannot inherit one),
`Cargo.lock`, and the Python SDK. It writes nothing at all if one of those
comes out unchanged, so a file that grew a version literal nobody told it
about stops the bump instead of shipping a skew.

If `main` is still on the version you released, look at the
`move main to the next version` job in the release run. It reports what it
decided and does nothing when the decision is not its to make:

- The job never ran, because the release job did not finish. Fix what
  failed and re-run the workflow; the bump follows the release, and a
  release that published only some of its archives still reaches it.
- `is not a plain vX.Y.Z tag`. Prereleases and other tag shapes keep
  their version and their migration notes stay in `unreleased/` for the
  plain release that follows. Run `tools/release/bump-version.py` yourself.
- `main is at N, at or past ...`. The bump already landed, or this is a
  re-run of an older release. The notes still move if they have not.
- `nothing to commit`. The version and the notes are already where they
  belong. Nothing to do.
- `a file that always moves did not`. A version literal changed shape, or
  one appeared somewhere new. The job names the file; teach
  `bump-version.py` about it and bump by hand this once.
- `main is dirty the moment it is checked out`. Something rewrites a tracked
  file as the runner checks it out, and the bump commit would carry it. Find
  what, because the commit goes to `main` unreviewed.
- `no REPIN_DEPLOY_KEY` or `could not be pushed to main`. The key is gone
  from the repository secrets, or it no longer bypasses the ruleset on
  `main`. The job fails rather than opening a pull request instead, so that
  a broken push is repaired now and not discovered by the next release
  failing its tag-versus-version check. The job log shows the commit it
  could not push. Restore the key, then run `tools/release/bump-version.py`
  and `tools/release/release-fragments.sh vX.Y.Z` and land the result by
  hand this once.

Re-running a release is safe: the first run leaves `main` past the version
the tag was cut for with the notes moved, and every later run of that tag,
or of an older one, reads `main`, finds both already there, and stops
without committing.

## Why liblumen goes in bin/, not lib/

`lumenc` does not link `lumen` at compile time; it `dlopen`s the shared
`liblumen` library at run time (see `public/lumenc/src/link/loader.rs`). Its search
order is: next to its own executable, then an `LUMEN_LIB_DIR` override,
then the platform loader's default search path. It does not look in a
sibling `lib/` directory. A prebuilt install that put `lumenc` in `bin/`
and `liblumen.*` in `lib/` would install a `lumenc` that cannot find its
own runtime. `lumenc package` looks for the launcher stub the same way, so it
belongs in `bin/` too. The archive therefore puts all three files there:

| Platform | Files in `bin/`                                 |
| -------- | ----------------------------------------------- |
| Linux    | `lumenc`, `liblumen.so`, `lumen-launcher`       |
| macOS    | `lumenc`, `liblumen.dylib`, `lumen-launcher`    |
| Windows  | `lumenc.exe`, `lumen.dll`, `lumen-launcher.exe` |

`lumen-server` and `lumen-lsp` sit in the same `bin/` on every platform. They
load nothing from beside themselves; they are there because `bin/` is the
directory on `PATH`, and the editor integrations look for `lumen-lsp` beside
`lumenc`. `lumen-crash`, the crash helper, sits there too because
`lumenc package` copies it from beside `lumenc` into every package.

## Publishing to the install channel

`curl -fsSL https://lumenfx.dev/install.sh | sh` is how people get the
toolchain. The installer lives here, at `tools/release/install.sh`; the site
repo (`lumen-fx/site`) fetches it fresh from this repo at build time and serves
it from the Lumen landing page. It reads the release itself, with no API
call: the latest tag comes from the redirect
`https://github.com/lumen-fx/lumen/releases/latest` sends, a `--version` pin
is turned into a tag directly, and everything after that is a plain download
from `releases/download/<tag>/<asset>`. It fetches `sha256sums.txt` first and
verifies each download against the line for it, installing nothing it cannot
verify. There is no manifest and no separate download host: publishing a
release means attaching the assets to the GitHub release for the tag, which
`release.yml` does automatically.

A release with no `sha256sums.txt` cannot be installed by the script at all.
That is what `--version` pointing at a release from before this file existed
runs into, and the error says so.

One thing the installer puts on the machine comes from another repository:
`lpm`, the package-registry client, published by `lumen-fx/registry` as
`lpm_<version>_<os>_<arch>.tar.gz` with `checksums.txt` beside it. It is
read the same way, through that repository's own `releases/latest` redirect,
and verified the same way. It goes to `~/.local/bin/lpm` rather than under
the prefix, so it is not in the receipt and `--uninstall` leaves it, and it
is not a Lumen release asset: a Lumen release publishes nothing for it and
the release checks below do not cover it. `--no-lpm` skips it.

Asset naming is the contract `install.sh` relies on to find a build. It
computes `<target>` from `uname -s` and `uname -m` and looks for
`lumen-<target>.tar.gz` verbatim among the release assets; nothing else
about an asset is used to identify it.

`<target>` is `linux-x86_64`, `linux-aarch64`, `macos-x86_64`, or
`macos-aarch64`. Windows installs from the `.msi`, which the script never
downloads; it prints the link and stops. The asset name carries no version:
the release tag is the version, and GitHub scopes assets to the release they
were uploaded to.

`lumen-web.tar.gz` is named the same way and is not a target. The installer
skips it, and `lumenc` fetches it by that exact name
(`public/lumenc/src/package/cli.rs`) from the release
`public/lumenc/src/package/release.rs` resolves, verifying it against the same
`sha256sums.txt`.

`lumenc` follows the same split when it offers an update. On Unix it re-runs
`install.sh`; on Windows it downloads
`releases/latest/download/lumen-windows-<arch>.msi` for the architecture it was
built for and hands it to `msiexec` after the current command exits, because
Windows will not replace a running `lumenc.exe`. Those URLs are fixed, so
nothing here has to publish a per-release link.

## Publishing to the package registries

The toolchain install channel above is one way to get Lumen; the language
registries are the other. `.github/workflows/publish.yml` covers crates.io.
`release.yml` calls it once the release is published, and it can also be
started by hand from the Actions tab, where it defaults to a dry run. The PyPI
upload is a job in `release.yml` itself; the section on PyPI below says why.

| Package   | Registry  | What it is                   |
| --------- | --------- | ---------------------------- |
| `lumenui` | PyPI      | the Python SDK               |
| `lumenui` | crates.io | the Rust SDK                 |
| `lumenui-canvas` | crates.io | the Rust SDK's canvas module |
| `lumenc`  | crates.io | the CLI, for `cargo install` |
| `lumenc-plugin` | crates.io | the SDK for compiler plugins |
| `lumen-plugin` | crates.io | the SDK for portable runtime plugins |

The Python distribution is pure Python and ships no binary, so one wheel covers
every platform; it finds `liblumen` from an installed toolchain or a checkout
at run time (`public/lumenui/python/README.md` documents the search order).

That table is the whole list. Every crate in the workspace is
`publish = false`, because the engine's crates do not go to crates.io one by
one: the Rust SDK links the release's prebuilt engine, and the three bundled
crates carry the engine source they use inside their own packages.

### The Rust SDK

`lumenui` (public/lumenui/rust) names no engine crate. Its build script
downloads, for its own version and the build's target, the release's
`lumenui-engine-<target>` assets, so it sits outside the workspace and depends
on nothing in it. `lumenui-canvas`, and every other `lumenui-<name>` module
crate, is not in the tree: `tools/release/lumenui-engine.py wrappers --out DIR`
generates one per entry in its `MODULES`, at the version of
`public/lumenui/rust`, depending on `lumenui` alone.
`tools/release/bump-version.py` moves that version with the workspace's, so
every SDK crate publishes at the release's version, and `lumenc new` writes the
same version into a Rust app's `lumenui` requirement.

The `lumenui on crates.io` job in `publish.yml` publishes them, `lumenui`
first, then each module crate. It runs after the release upload, because a
crate whose engine set is not on the release cannot build for anyone. The
script refuses to start when the release `v<version>` or its `sha256sums.txt`
is missing, or when the release carries no engine set at all; a release
missing some targets' sets still publishes, with one warning per missing
asset on the run. Re-running that target's build leg and the release upload
fills the gap for the version already on crates.io, since the crates are the
same for every target.

Verifying a crate builds it, and building `lumenui` downloads the engine set,
so the job verifies only a released version. A `workflow_dispatch` run on
`main`, whose version is not released yet, refuses at the plan step. The
check for an unreleased version is in `lumenui-engine.yml`: its Linux x86_64
leg runs the same dry run against the set it has just built. On a checkout:

```sh
LUMEN_ENGINE_ARTIFACTS=<unpacked set> tools/release/publish-crates.py --sdk --dry-run
```

A module crate's dry run builds against the checkout's `lumenui` while that
version is not on the registry.

### The bundled crates

`lumenc`, `lumenc-plugin` and `lumen-plugin` are workspace crates built on
engine crates that are not published. `tools/release/bundle-crate.py` writes
each one out as a single package: every Lumen crate it uses becomes a module
under `src/vendor/`, with its paths re-rooted and its features fixed at what
the crate's default build enables, and the crates.io crates those use become
the package's dependencies. A derive from a Lumen proc-macro crate is expanded
in place; any other Lumen proc-macro crate travels under `macros/` and the
package's build script compiles it. The package's build script also runs the
build scripts of the crates it carries. To look at one:

```sh
tools/release/bundle-crate.py lumenc --out /tmp/lumenc-bundle
cargo publish --manifest-path /tmp/lumenc-bundle/Cargo.toml --dry-run
```

The `lumenc and the plugin SDKs on crates.io` job publishes the three. It runs
after the SDK job whatever that job's result, so a red bundled job leaves the
SDK published. Verifying `lumenc` compiles the whole engine as one crate, which
is most of the job's time. A bundling step that meets something it cannot
carry (a build script that needs another Lumen crate, a file read from outside
the repository) stops the plan with the reason on the run summary.

### The publish script

The script computes publish order from the crates' manifests, reports what
state each crate is in, and publishes them one at a time:

```sh
tools/release/publish-crates.py --sdk --plan      # the Rust SDK set
tools/release/publish-crates.py --sdk --dry-run
tools/release/publish-crates.py --sdk --execute   # needs CARGO_REGISTRY_TOKEN
tools/release/publish-crates.py --plan            # the bundled crates
tools/release/publish-crates.py --dry-run
tools/release/publish-crates.py --execute         # needs CARGO_REGISTRY_TOKEN
```

It skips versions already on the registry, so a run interrupted halfway is
resumed by running it again. crates.io meters publishing (a burst of new
crates, then a slower drip), and the script waits out those intervals rather
than failing on them, which is why a first publish of a large set takes hours
while a later release takes minutes.

What it refuses to start on, all worth knowing before a release:

- A crate that does not bundle; the section above lists what stops one.
- A crate whose version is not the workspace version.
- A crate name on crates.io that belongs to another project. The script
  compares the `repository` field of an existing crate against this one.
- A dependency taken from git with no version. crates.io accepts no such
  dependency, so the crate carrying it, and everything above it, cannot be
  published.
- For the SDK set, a release that is not published, or carries no engine set.

Each of those exits 2 and takes its job red with it. A publish that starts and
then fails partway exits 1, and the crates before the failure are already on
the registry.

The crates.io jobs need a `CRATES_IO_TOKEN` secret, listed at the top of
`.github/workflows/publish.yml`. Without it they verify and upload nothing,
which is not a failure.

### PyPI

The `lumenui on PyPI` job in `release.yml` builds the wheel and the sdist and
uploads them through PyPI's trusted publishing, so no API token is stored. It
needs a trusted publisher on pypi.org for project `lumenui` (owner `lumen-fx`,
repository `lumen`, workflow `release.yml`, environment `pypi`) and the
repository variable `PYPI_PUBLISH_ENABLED` set to `true`; without the variable
it builds and checks the artifacts and uploads nothing.

The job sits in `release.yml` and not in `publish.yml` because PyPI cannot
accept an upload from a called workflow: it matches the publisher on the file
that defines the job, while the upload's attestation names the workflow that
started the run. With the job in a called file those are two different names,
and PyPI refuses the upload whichever one is registered.

A failed upload is re-run from the release run's page. A version already on
PyPI ends the job without failing it.

## Publishing to the package managers

Lumen is also published to Homebrew, the AUR, scoop, and winget. The manifests
live in this directory, one per manager, except Scoop's, which is
`bucket/lumen.json` at the repository root because this repository is the
Scoop bucket. `.github/workflows/publish-packages.yml`, which `release.yml`
calls with the tag it just published, takes each one to where it is served:
the AUR over SSH, the tap (`lumen-fx/homebrew-lumen`) over a push, the bucket
as a commit to `main` pushed with the `REPIN_DEPLOY_KEY` deploy key, and winget
as a pull request against `microsoft/winget-pkgs` raised by `wingetcreate`.

The bucket commit lands on `main` at about the same time as the version bump.
Both jobs read `main` again before every push attempt, so the one that pushes
second is refused once and lands on top; neither needs anything from you. A
re-run for a release older than the one `main`'s bucket carries leaves it
alone.

The version and checksums in the manifests come from the release's
`sha256sums.txt`. `tools/release/update-package-manifests.sh <version>` does
that rewrite and checks the result; run it by hand to see what a release would
publish, or to repair a manifest that drifted.

Each publishing job checks its secret and its target repository first and stops
with a notice when either is missing, so the workflow is harmless before the
accounts exist. The workflow's header comment lists the secrets and the
repositories to create. Prereleases, drafts, and releases with no
`sha256sums.txt` are skipped.

Two of the four channels need something once, by hand:

- **winget.** Submit this directory's `tools/release/winget` manifests as
  `manifests/l/LumenFX/Lumen/<version>/` in a pull request against
  `microsoft/winget-pkgs`. `wingetcreate` updates an existing package but
  cannot create one, so every release after the first is automatic.
- **The tap.** Create `lumen-fx/homebrew-lumen`. It can be empty; the
  workflow writes `Formula/lumen.rb` into it. The Scoop bucket needs nothing:
  it is this repository.

The AUR needs no manual first step: the first push to
`ssh://aur@aur.archlinux.org/lumen-bin.git` creates the package.

Only the winget package installs the `.msi`. Homebrew, the AUR, and scoop all
install from the archives, which carry no receipt, so `lumenc` never offers to
update itself out from under a package manager that owns the version.

## Verify

- The release page (`https://github.com/lumen-fx/lumen/releases/tag/vX.Y.Z`)
  lists every asset from the table above that a build leg produced.
- `sha256sums.txt` is among them and covers every one of the others:

  ```sh
  base=https://github.com/lumen-fx/lumen/releases/download/vX.Y.Z
  curl -fsSLO "$base/sha256sums.txt"
  curl -fsSLO "$base/lumen-linux-x86_64.tar.gz"
  sha256sum --ignore-missing -c sha256sums.txt
  ```

  An asset with no line in that file cannot be verified, and `install.sh`
  refuses to install it.

- The installer runs end to end against the real release, into a throwaway
  prefix:

  ```sh
  curl -fsSL https://lumenfx.dev/install.sh |
    sh -s -- --prefix /tmp/lumen-check --no-confirm
  /tmp/lumen-check/bin/lumenc --version
  test -x /tmp/lumen-check/bin/lumen-server
  test -x /tmp/lumen-check/bin/lumen-lsp
  test -x /tmp/lumen-check/bin/lumen-crash
  curl -fsSL https://lumenfx.dev/install.sh | sh -s -- --prefix /tmp/lumen-check --uninstall --no-confirm
  ```

  A checksum mismatch here means the uploaded asset does not match the line
  for it in `sha256sums.txt`: re-run the release workflow for that target,
  which regenerates both.

- The server image is on GHCR for both architectures, and it serves a site:

  ```sh
  docker buildx imagetools inspect ghcr.io/lumen-fx/lumen-server:vX.Y.Z
  lumenc new site-check counter
  lumenc web site-check --render ssr --out /tmp/site-check
  docker run -d --name server-check -p 8080:8080 \
    -v /tmp/site-check:/site:ro ghcr.io/lumen-fx/lumen-server:vX.Y.Z
  curl -fsS http://127.0.0.1:8080/_lumen/healthz
  curl -fsS http://127.0.0.1:8080/ | head
  docker inspect --format '{{.State.Health.Status}}' server-check
  docker rm -f server-check
  ```

  The inspect lists `linux/amd64` and `linux/arm64`, and `:latest` resolves to
  the same digest. The health status reads `healthy` once the first check has
  run, about half a minute after the start.

- An already-installed `lumenc` finds out about this release from the tag
  alone, and so does `install.sh` when no `--version` is given: both follow
  `releases/latest` and read the last path segment of the redirect. That
  works while tags are `vX.Y.Z`; a tag in any other shape leaves every
  installed copy quiet about the release. Confirm the redirect points at the
  new tag:

  ```sh
  curl -fsSI https://github.com/lumen-fx/lumen/releases/latest |
    grep -i '^location'
  ```

- The `msi-smoke` workflow is green. It installs the package on a Windows
  runner, checks the file layout, the receipt contents (including that no
  install is pinned), and the user PATH entry, runs the installed `lumenc`,
  upgrades to a second version and confirms Windows records one product
  rather than two, then uninstalls and confirms nothing is left behind. It
  runs on every pull request that touches `tools/release/msi/`,
  `msi-smoke.yml`, or `build-toolchain.yml`, and it can be started by hand
  from the Actions tab.

## Windows checks that need a person

Two things about the MSI cannot be automated, so do them once per release on a
real desktop.

- **The SmartScreen path.** The package is unsigned, so a fresh download shows
  "Windows protected your PC". Walk it: "More info", then "Run anyway", and
  confirm the install completes. The docs describe this dialog, and the
  wording changes between Windows releases.
- **Updating while `lumenc` is running.** Start `lumenc run` on some app from a
  terminal, answer `y` to the update prompt, exit, and confirm the install
  finishes on its own and a new terminal picks up the new version. Windows
  will not replace a running executable, so this path defers the install until
  the process exits and is the one most likely to break silently.

The same two checks cover the winget package, which installs this `.msi`.

## Nightly builds

`.github/workflows/nightly.yml` runs every night and publishes a build of
`main`. It calls the same `build-toolchain.yml` a release does, so a green
nightly is evidence the next release will build, and a nightly that breaks on a
day nobody pushed anything points at a runner image, a system dependency, or an
upstream crate rather than at the workspace.

It publishes onto one rolling tag, `nightly`, force-moved to the commit it
built, with the assets clobbered onto the prerelease already sitting there.
Download links never change and only the newest build is reachable. A run where
one build leg failed publishes the rest and drops the leftover asset for the
target that failed, because `sha256sums.txt` covers that run alone and
`install.sh` refuses anything it cannot verify. A run where every leg failed
publishes nothing and leaves the tag where it was.

Two properties keep the nightly out of the release channel, and both are worth
checking if you edit either workflow:

- The tag is `nightly`, with no `v`. `release.yml` fires on `push: tags: v*`,
  and its last job walks the version on `main` forward, so a `v`-prefixed
  nightly tag would cut a release and bump the version every night.
- The release is a prerelease, and the flag is set on every run rather than
  only when the release is created. Every version-keyed lookup in the product
  resolves through the `releases/latest` redirect, which skips prereleases, so a
  nightly that ever lands as an ordinary release becomes the version
  `install.sh` installs and the update check offers.

The nightly publishes no Windows installer. The MSI's product GUIDs and version
are what Windows identifies an installation by, and a nightly stamped with a
version a release also carries would upgrade, replace, or block a real install
through those same GUIDs. Giving the nightly its own product identity means new
fixed GUIDs, a second entry in Installed apps, and two products appending to
`PATH`; that is a packaging decision, not something the nightly needs. The
portable zip carries no receipt, so a nightly unpacked from it never claims to
be installed and never checks for updates. Its `lumenc` is built with the
`nightly` release tag, so it still downloads runtime files from the nightly
prerelease rather than from a numbered release.

The nightly also pushes the server image, tagged `nightly` and nothing else.
It never moves `latest` and never pushes a `v` tag, for the same reason the
release is a prerelease.

Start a nightly by hand from the Actions tab when you want one outside the
schedule.

None of the publishing workflows starts on its own. `release.yml` calls all
four, only from the run a `v`-prefixed tag starts, so a
nightly reaches none of them: not crates.io or PyPI, not the package managers,
not the editor marketplaces, not the docs site. Running one by hand from the
Actions tab is the only way to point it at a nightly, and
`publish-packages.yml` refuses even that, because it reads the release it was
given and stops on a prerelease. Anything new that publishes on a release
belongs in that list of calls rather than on a trigger of its own.

## Current limitations

- `linux-aarch64` (`ubuntu-24.04-arm`), `macos-x86_64` (`macos-26-intel`)
  and `windows-aarch64` (`windows-11-arm`) are not covered by `ci.yml`'s own
  matrix, so a portability regression on any of them is only caught by the
  nightly or a release, not on every pull request.
- The MSI is unsigned. Every download trips SmartScreen until there is a
  code-signing certificate to sign it with. The community repository takes an
  unsigned package, so this does not hold winget up, but a winget install runs
  the same installer and shows the same dialog.
- Releases published before `sha256sums.txt` was part of the workflow have no
  checksum file, so `install.sh --version` cannot install them.
- `tools/release/release-assets.sh` targets a Gitea instance's API and is
  unrelated to this workflow; it is not part of the GitHub release path.
