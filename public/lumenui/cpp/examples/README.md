# Lumen C++ SDK examples

Small Lumen apps written with the C++ SDK. Each directory is both a Lumen app
and its own CMake project.

| Example | Shows |
| --- | --- |
| `counter` | A signal, a click listener that bumps it, and a watcher that updates a label. |
| `todo` | Rows created from C++, a listener per row, and an interval that sweeps the done rows. |
| `expose` | C++ functions a candela script calls through `native::`, and `lumen::call` going the other way. |

## Build and run

```sh
cmake -S counter -B counter/build -DLUMEN_LIB_DIR=<directory holding liblumen>
cmake --build counter/build
./counter/build/counter
```

`lumenc run counter` does the configure and build steps against the library
that ships with `lumenc`. Run with `LUMEN_HEADLESS=1 LUMEN_HEADLESS_TICKS=30`,
an example renders offscreen, checks its own result, and exits non-zero on a
failure.

The [C++ guide](https://docs.lumenfx.dev/guides/cpp/) explains the API they
use.
