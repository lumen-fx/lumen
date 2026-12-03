# Lumen Python SDK

[![ci](https://github.com/lumen-fx/lumen/actions/workflows/ci.yml/badge.svg)](https://github.com/lumen-fx/lumen/actions/workflows/ci.yml)
![python](https://img.shields.io/badge/python-3.10%2B-blue)
[![docs](https://img.shields.io/badge/docs-guides%2Fpython-blue)](https://docs.lumenfx.dev/guides/python/)
[![license](https://img.shields.io/badge/license-MPL--2.0-blue)](https://github.com/lumen-fx/lumen/blob/main/LICENSE)

Write the code of a [Lumen](https://lumenfx.dev) app in Python, the way a page
script drives a page: the UI stays in markup and CSS, and Python finds
elements, handles events, and reads and writes signals.

## Install

[Install the Lumen toolchain](https://docs.lumenfx.dev/getting-started/install/),
which carries the runtime library, then the SDK:

```sh
pip install lumenui
```

The package is pure Python with no dependencies and needs Python 3.10 or
later. Install the release that matches your toolchain's version.

## Quickstart

Beside the app's `lumen.toml` and `src/main.lmn`, put a `main.py`:

```python
from lumen import App, document, signal

app = App()
count = signal("count", 0)


@app.ready
def start():
    document.get_by_id("bump").on("click", lambda ev: count.update(lambda n: n + 1))
    label = document.get_by_id("label")
    count.watch(lambda n: label.set_text(f"{n} clicks"))


app.run()
```

Run it with `lumenc run <app-dir>`. The `examples/` directory holds a counter
and a todo list.

## Documentation

The [Python guide](https://docs.lumenfx.dev/guides/python/) covers the
element tree, events, signals, timers, calling scripts, packaging, and
testing.
