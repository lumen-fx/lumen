// counter: a signal, a button that bumps it, and a label that watches it.
//
// Run headless (LUMEN_HEADLESS=1 LUMEN_HEADLESS_TICKS=30), no click
// arrives, so the program bumps the count itself, checks that the label
// followed, and quits.

#include <lumen.hpp>

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <string>

int main() {
    bool checked = false;
    try {
        lumen::App app;
        auto count = lumen::signal("count", 0);

        app.ready([&checked, count] {
            auto bump = lumen::document::get_by_id("bump").value();
            bump.on("click", [count](lumen::Event&) {
                count.update([](std::int64_t n) { return n + 1; });
            }).detach();

            auto label = lumen::document::query("#label").value();
            count.watch([label](std::int64_t n) {
                label.set_text(std::to_string(n) + (n == 1 ? " click" : " clicks"));
            }).detach();

            if (!std::getenv("LUMEN_HEADLESS")) return;
            // What a click does, then a look at the label a few ticks later.
            count.update([](std::int64_t n) { return n + 1; });
            int ticks = 0;
            lumen::window::set_interval(0, [&checked, label, ticks]() mutable {
                if (++ticks != 4) return;
                std::printf("counter: label reads \"%s\"\n", label.text().c_str());
                checked = label.text() == "1 click";
                lumen::App::quit();
            });
        });

        app.run();
    } catch (const lumen::Error& e) {
        std::fprintf(stderr, "counter: %s\n", e.what());
        return 1;
    }
    if (std::getenv("LUMEN_HEADLESS")) {
        std::puts(checked ? "counter: self-check passed" : "counter: self-check FAILED");
        return checked ? 0 : 1;
    }
    return 0;
}
