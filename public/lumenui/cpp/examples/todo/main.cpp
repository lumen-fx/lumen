// todo: rows created from C++, a listener per row, and an interval that
// sweeps the rows marked done.
//
// Run headless (LUMEN_HEADLESS=1 LUMEN_HEADLESS_TICKS=30), no click
// arrives, so the program checks the rows' order and what each carries,
// marks a row done itself, sweeps, checks what is left, and quits.

#include <lumen.hpp>

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <string>

static void sweep() {
    for (const lumen::Node& item : lumen::document::query_all(".item.done")) item.remove();
}

// The rows sit in creation order, each one carrying its classes.
static bool rows_in_order(const lumen::Node& todos) {
    auto first = todos.first_child();
    auto last = todos.last_child();
    if (!first || !last) return false;
    auto comps = first->components();
    bool has_classes = std::find(comps.begin(), comps.end(), "LumenClasses") != comps.end();
    bool unknown_throws = false;
    try {
        first->component("NoSuchComponent");
    } catch (const lumen::Error&) {
        unknown_throws = true;
    }
    std::printf("todo: first \"%s\", last \"%s\", z-index %d\n", first->text().c_str(),
                last->text().c_str(), first->z_index());
    return first->text() == "milk" && last->text() == "eggs" && first->next() == last &&
           last->prev() == first && !last->next() && !first->prev() && todos.contains(*first) &&
           !first->contains(todos) && has_classes && unknown_throws;
}

int main() {
    bool checked = false;
    bool ordered = false;
    try {
        lumen::App app;

        app.ready([&checked, &ordered] {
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
            lumen::window::set_interval(0, [&checked, &ordered, todos, ticks]() mutable {
                ++ticks;
                if (ticks == 3) {
                    auto items = todos.query_all(".item");
                    std::printf("todo: %zu rows after ready\n", items.size());
                    if (items.size() != 2) {
                        lumen::App::quit();
                        return;
                    }
                    ordered = rows_in_order(todos);
                    items.front().classes().add("done");  // what a click on "milk" does
                } else if (ticks == 5) {
                    sweep();
                } else if (ticks == 7) {
                    auto items = todos.query_all(".item");
                    std::string left = items.size() == 1 ? items.front().text() : std::string();
                    std::printf("todo: %zu row left after the sweep: \"%s\"\n", items.size(), left.c_str());
                    checked = ordered && left == "eggs";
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
