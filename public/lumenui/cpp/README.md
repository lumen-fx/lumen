# Lumen C++ SDK

[![ci](https://github.com/lumen-fx/lumen/actions/workflows/ci.yml/badge.svg)](https://github.com/lumen-fx/lumen/actions/workflows/ci.yml)
![C++17](https://img.shields.io/badge/C%2B%2B-17-blue)
[![docs](https://img.shields.io/badge/docs-guides%2Fcpp-blue)](https://docs.lumenfx.dev/guides/cpp/)
[![license](https://img.shields.io/badge/license-MPL--2.0-blue)](https://github.com/lumen-fx/lumen/blob/main/LICENSE)

Write the code of a [Lumen](https://lumenfx.dev) app in C++17, the way a page
script drives a page: the UI stays in markup and CSS, and your program finds
elements, handles events, and reads and writes signals.

## Install

[Install the Lumen toolchain](https://docs.lumenfx.dev/getting-started/install/),
which carries the runtime library. The SDK is header-only, with no
third-party dependencies; this directory is a CMake project that provides
the `lumen::cpp` target:

```cmake
add_subdirectory(path/to/lumen/public/lumenui/cpp lumen_cpp)
target_link_libraries(myapp PRIVATE lumen::cpp)
```

Set `LUMEN_LIB_DIR` to the directory holding the runtime library, or install
`lumen.pc` for pkg-config. After `cmake --install`, `find_package(lumen-cpp
CONFIG REQUIRED)` provides the same target.

## Quickstart

Beside the app's `lumen.toml` and `src/main.lmn`, put a `main.cpp`:

```cpp
#include <lumen.hpp>

#include <cstdint>
#include <string>

int main() {
    lumen::App app;
    auto count = lumen::signal("count", 0);

    app.ready([count] {
        lumen::document::get_by_id("bump").value().on("click", [count](lumen::Event&) {
            count.update([](std::int64_t n) { return n + 1; });
        }).detach();
        auto label = lumen::document::get_by_id("label").value();
        count.watch([label](std::int64_t n) { label.set_text(std::to_string(n) + " clicks"); }).detach();
    });

    app.run();
}
```

`lumenc run <app-dir>` configures and builds the CMake project into `build/`;
then run the program from there. The [`examples/`](examples/) directory
holds a counter, a todo list and an exposed-function example.

## Documentation

The [C++ guide](https://docs.lumenfx.dev/guides/cpp/) covers the element
tree, events, signals, timers, calling scripts, packaging, and testing. The
[C ABI reference](https://docs.lumenfx.dev/reference/c-abi/) describes the
library underneath.
