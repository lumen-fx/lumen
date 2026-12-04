// expose: C++ functions the app's candela script calls.
//
// src/main.cdl declares `host "native" { fn greet(...) -> any; }` and calls
// `native::greet("Lumen")` from on_start; the result lands in the
// `greeting` signal the label binds to. Each parameter of an exposed
// function is a lumen::Value, and their count is the arity scripts see.
//
// Run headless (LUMEN_HEADLESS=1 LUMEN_HEADLESS_TICKS=30), the program
// checks that the greeting reached the signal and the label bound to it,
// calls `native::add` itself through lumen::call, then quits.

#include <lumen.hpp>

#include <cstdio>
#include <cstdlib>
#include <string>

int main() {
    bool checked = false;
    try {
        lumen::App app;

        app.expose("greet", [](const lumen::Value& name) {
            return lumen::Value::string("Hello, " + name.as_string() + "!");
        });
        app.expose("add", [](const lumen::Value& a, const lumen::Value& b) {
            return lumen::Value::integer(a.as_int() + b.as_int());
        });

        app.ready([&checked] {
            if (!std::getenv("LUMEN_HEADLESS")) return;
            int ticks = 0;
            lumen::window::set_interval(0, [&checked, ticks]() mutable {
                if (++ticks != 3) return;
                std::string greeting = lumen::signal<std::string>("greeting").get();
                std::string label = lumen::document::get_by_id("greeting").value().text();
                std::int64_t sum =
                    lumen::call("native", "add", {lumen::Value::integer(20), lumen::Value::integer(22)}).as_int();
                std::printf("expose: greeting is \"%s\", the label reads \"%s\", native::add(20, 22) is %lld\n",
                            greeting.c_str(), label.c_str(), static_cast<long long>(sum));
                checked = greeting == "Hello, Lumen!" && label == greeting && sum == 42;
                lumen::App::quit();
            });
        });

        app.run();
    } catch (const lumen::Error& e) {
        std::fprintf(stderr, "expose: %s\n", e.what());
        return 1;
    }
    if (std::getenv("LUMEN_HEADLESS")) {
        std::puts(checked ? "expose: self-check passed" : "expose: self-check FAILED");
        return checked ? 0 : 1;
    }
    return 0;
}
