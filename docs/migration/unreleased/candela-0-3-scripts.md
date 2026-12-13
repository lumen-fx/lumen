# candela scripts follow candela 0.3, and the file, process, download and archive modules move into candela's standard library

This affects every app with candela scripts, in `.cdl` files or inline
`<script>` blocks, and every app that declares `lumen-fs`, `lumen-process`,
`lumen-download` or `lumen-archive`.

Lumen now links candela 0.3. A script written for the candela Lumen linked
before fails to compile where it uses a spelling 0.3 changed, and the error's
help names the replacement. The changes app scripts meet most:

| Before | After |
| --- | --- |
| `host "native" { any now_ms(...); }` | `host "native" { fn now_ms(...) -> any; }` |
| `dylib "md" { string md_class(string); }` | `dylib "md" { fn md_class(src: string) -> string; }` |
| `for k in m { print(m[k]); }` over a map | `for (k, v) in m { print(v); }` |
| `x.unwrap_or(0)` | `x else 0` |
| `import "m" { * };` | name the items, or `import "m";` and `m::item` |
| `let text = fs::read(path);` | `let text = fs::read(path)?;` or `fs::read(path) else ""`: `fs` and `json::parse` answer a `Result` |
| `math::sqrt(x)`, `math::round(x)` | `x.sqrt()`, `x.round()` |
| `range(n)` | `0..n` |

The [candela 0.3 migration guide](https://docs.lumenfx.dev/candela/migration/v0.3.0/)
lists every change.

The `lumen-fs`, `lumen-process`, `lumen-download` and `lumen-archive` modules
are removed. Their work is candela's standard library, which a script imports
with no `[dependencies]` entry. Delete the four lines from `lumen.toml` and
import the module instead:

| Before | After |
| --- | --- |
| `lumen-fs`: `files::read`, `files::write`, `files::list`, ... | `import "std/fs";` then `fs::read`, `fs::write`, `fs::list`, ... |
| `files::digest(path, algo)` | `import "std/hash";` then `hash::file(path, algo)` |
| `files::data_dir()` | `lumen::data_dir()`, a builtin with no import |
| `lumen-download`: `download::to_file(...)` and `on_download_*` | `import "std/http";` then `http::download(url, path) fn(e) { ... }`, whose closure hears `Received`, `Saved` and `Failed` |
| `lumen-process`: `process::start(...)` and `on_process_*` | `import "std/process";` then `process::start(cmd, args) fn(e) { ... }`, whose closure hears `Stdout`, `Stderr`, `Exit` and `Failed` |
| `lumen-archive`: `archive::extract(...)` and `on_archive_*` | `import "std/archive";` then `archive::extract(src, dest) fn(e) { ... }`, whose closure hears `Done` and `Failed` |

A call's result arrives in the closure you pass it, on the app's tick, instead
of in a global `on_*` handler named by a tag, and options are named arguments.
A relative path still resolves against the app directory.

`std/http`, `std/process` and `std/archive` call native libraries, which
`lumenc` downloads from the matching candela release the first time an app
imports one, so the first `run`, `check`, `build` or `package` of such an app
needs a network connection. To work offline, set `CANDELA_LIB_PATH` to a
candela `libs/` directory that holds them. A package now carries only the
native libraries its scripts import; one that imports none ships none.

Until a page provides `std/http` (lumen-fx/lumen#659), `lumenc check` warns
about it rather than failing, and `lumenc web` fails on an app that imports it.

Before:

```rust
import "lumen.cdl";

fn on_start() {
    files::write(files::data_dir() + "/last.txt", "started");
    archive::extract("themes.zip", "themes", "themes", archive::ExtractOptions::default());
}

fn on_archive_done(tag: string, dest: string, count: int) {
    signal<string>("status").set("unpacked " + string(count));
}
```

After:

```rust
import "lumen.cdl";
import "std/archive";
import "std/fs";

fn on_start() {
    let _ = fs::write(lumen::data_dir() + "/last.txt", "started");
    archive::extract("themes.zip", "themes") fn(e) {
        match e {
            Done(_, count) => signal<string>("status").set("unpacked " + string(count)),
            Failed(why) => signal<string>("status").set(why),
        }
    };
}

fn main() {}
```

Rhai and Lua scripts lose these functions with no replacement; port a script
that needs them to candela. Every host gains `data_dir()`, the directory the
app saves data in, and `app_dir()`, the directory it was loaded from.

candela 0.3 also writes its bytecode in a new format, version 19 where it was
17, so a `.lmna` built by an earlier `lumenc` does not load. Rebuild it with
`lumenc build`, the same as for this release's other change to the artifact
format, and run `lumenc package` again for an app you ship.
