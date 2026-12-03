// todo: rows created from C++, a listener per row, and an interval that
// sweeps the rows marked done.
//
// Run headless (LUMEN_HEADLESS=1 LUMEN_HEADLESS_TICKS=30), no click
// arrives, so the program marks a row done itself, sweeps, checks what is
// left, and quits.

#include <lumen.hpp>

#include <cstdio>
#include <cstdlib>
#include <string>

static void sweep() {
    for (const lumen::Node& item : lumen::document::query_all(".item.done")) item.remove();
}

int main() {
    bool checked = false;
    try {
        lumen::App app;

        app.ready([&checked] {
            auto todos = lumen::document::get_by_id("todos").value();
            for (const char* title : {"milk", "eggs"}) {
                auto item = lumen::document::create("label");
                item.set_text(title);
                item.classes().add("item");
                item.on("click", [](lumen::Event& ev) { ev.target().classes().toggle("done"); }).detach();
                todos.append(item);
            }
            lumen::window::set_interval(1.0, sweep);

            if (!std::getenv("LUMEN_HEADLESS")) return;
            int ticks = 0;
            lumen::window::set_interval(0, [&checked, todos, ticks]() mutable {
                ++ticks;
                if (ticks == 3) {
                    auto items = todos.query_all(".item");
                    std::printf("todo: %zu rows after ready\n", items.size());
                    if (items.size() != 2) {
                        lumen::App::quit();
                        return;
                    }
                    items.front().classes().add("done");  // what a click on "milk" does
                } else if (ticks == 5) {
                    sweep();
                } else if (ticks == 7) {
                    auto items = todos.query_all(".item");
                    std::string left = items.size() == 1 ? items.front().text() : std::string();
                    std::printf("todo: %zu row left after the sweep: \"%s\"\n", items.size(), left.c_str());
                    checked = left == "eggs";
                    lumen::App::quit();
                }
            });
        });

        app.run();
    } catch (const lumen::Error& e) {
        std::fprintf(stderr, "todo: %s\n", e.what());
        return 1;
    }
    if (std::getenv("LUMEN_HEADLESS")) {
        std::puts(checked ? "todo: self-check passed" : "todo: self-check FAILED");
        return checked ? 0 : 1;
    }
    return 0;
}
