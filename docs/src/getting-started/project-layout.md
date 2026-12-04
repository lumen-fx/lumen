# Project layout

A Lumen app is a directory. The code lives in `src/` and everything else sits
at the root, the same split a Cargo package uses. Most of what is in it is
found by name, so there is little to wire up: put a file where Lumen looks for
it and it is used.

```
my-app/
  lumen.toml
  lumen.lock
  README.md
  src/
    main.lmn
    main.css
    main.cdl
  icons/
  locale/
  lib/
```

`src/`, `locale/`, and `lib/` are names Lumen looks for. The rest of the root
is yours to arrange.

## The code, in `src/`

- `src/main.lmn` - the markup. This is the only required file. `[app] entry` in
  `lumen.toml` can name a different file, still inside `src/`.
- `src/main.css` - the stylesheet. Optional, and picked up automatically when
  it is there. You never link it from the markup. Split it with
  `@import "other.css";` at the top of the file.
- `src/main.cdl`, `src/main.rhai`, or `src/main.lua` - the script. Attach it
  with `<script src="main.cdl" />` in the markup; a `src=` path resolves beside
  the markup file. The extension picks the language; `.cdl` is candela, and
  `.rhai` and `.lua` are the deprecated hosts. A short script can live
  inline between `<script>` tags instead.
- Other `.lmn` files in `src/` are pages. Each one is reachable by its filename
  without the extension, `settings.lmn` is `/settings`, and `index.lmn` is the
  home page. `layout.lmn` is reserved: it contributes a shared template to
  every page rather than being a page of its own. An app with one `.lmn` file
  is a single-page app and none of this applies. See the
  [pages guide](../guides/pages.md).
- Markup fragments pulled in with `<include src="parts/header.lmn" />`, and
  stylesheets pulled in with `@import`. Both resolve relative to the file doing
  the including, and both can nest.

## The root

- `lumen.toml` - the app manifest. Window title and size, the starting locale,
  which script engine to use, build hooks, and everything else static about the
  app. Every key is listed in the
  [lumen.toml reference](../reference/lumen-toml.md).
- `lumen.lock` - the exact version every package the app depends on resolved
  to. It appears the first time you declare one, and it is written for you;
  commit it, so a build from a fresh clone gets the same versions. See
  [registry packages](../reference/lumen-toml.md#registry-packages).
- `README.md` - written by the scaffolder to explain what a template
  demonstrates. Delete it whenever you like; nothing reads it.
- Images, fonts, and audio you reference by relative path from the markup or a
  script. Paths resolve against the app directory, so `icons/tray.png` means an
  `icons` directory beside `lumen.toml`. Organise them however you like.
- `locale/` holds translation catalogues, one `.ftl` file per language tag
  (`locale/de-DE.ftl`). Every catalogue in the directory loads at startup, and
  `[app] locale` picks the one the app starts in. See the
  [i18n guide](../guides/i18n.md).
- `lib/` holds the native shared libraries a script imports with a `dylib`
  block. A `[[hooks]]` command that builds one writes it here. A name missing
  from `lib/` falls through to the system's library search, so give your
  library a name no system library uses (`margin_md`, not `md`).

## Running from anywhere

`lumenc run <dir>` takes the directory, so you can run an app from outside it:

```sh
lumenc run my-app
lumenc run .
```

While an app runs from source, edits to the markup, the stylesheet, the script,
included fragments, and the locale catalogues take effect without a restart.

## Next

- [The template gallery](templates.md).
- [Writing markup](../guides/markup.md) and [styling it](../guides/styling.md).
- [Packaging an app](../guides/packaging.md) into a single artifact.
