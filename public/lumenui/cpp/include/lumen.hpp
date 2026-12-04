// Lumen C++17 SDK: a header-only binding over the Lumen C ABI (<lumen.h>).
//
//     #include <lumen.hpp>
//
//     int main() {
//         lumen::App app;                          // finds lumen.toml
//         auto count = lumen::signal("count", 0);  // lumen::signal<std::int64_t>
//         app.ready([count] {
//             auto bump = lumen::document::get_by_id("bump");
//             bump->on("click", [count](lumen::Event&) {
//                 count.update([](std::int64_t n) { return n + 1; });
//             }).detach();
//         });
//         app.run();
//     }
//
// Errors are exceptions: every failure throws lumen::Error, whose kind()
// names the cause. An absent element is not an error; lookups that can miss
// return std::optional.
//
// Callbacks (ready hooks, listeners, watchers, timers, exposed functions,
// the close hook) run on the Lumen tick thread, which is generally not the
// thread that called App::run. An exception a callback throws is caught at
// the C boundary and printed to stderr; it never unwinds into the runtime.
//
// Element reads (text, attributes, classes, children, queries) come from a
// snapshot the runtime rebuilds every tick, with the edits queued since
// replayed over it, so a read made after an edit already sees it. Computed
// style and geometry update on the next tick.

#ifndef LUMEN_SDK_HPP
#define LUMEN_SDK_HPP

#pragma once

#include <lumen.h>

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <exception>
#include <filesystem>
#include <functional>
#include <map>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string>
#include <string_view>
#include <system_error>
#include <tuple>
#include <type_traits>
#include <utility>
#include <vector>

#if defined(_WIN32)
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#elif defined(__APPLE__)
#include <mach-o/dyld.h>
#endif

namespace lumen {

// =====================================================================
// Error
// =====================================================================

/// Every failure the SDK reports. what() carries the operation and the
/// runtime's explanation; kind() names the cause.
class Error : public std::runtime_error {
public:
    enum class Kind {
        bad_path,
        bad_arg,
        runtime,
        internal,
        parse,
        css,
        asset,
        window,
        script,
        io,
        invalid_handle,
        invalid_value,
        panic,
        buffer_too_small,
        /// The loaded library speaks another ABI than this header.
        abi_mismatch,
    };

    Error(Kind kind, const std::string& message)
        : std::runtime_error(message), kind_(kind) {}

    Kind kind() const noexcept { return kind_; }

private:
    Kind kind_;
};

namespace detail {

inline Error::Kind kind_of(LumenStatus s) noexcept {
    switch (s) {
        case LUMEN_ERR_BAD_PATH: return Error::Kind::bad_path;
        case LUMEN_ERR_BAD_ARG: return Error::Kind::bad_arg;
        case LUMEN_ERR_RUNTIME: return Error::Kind::runtime;
        case LUMEN_ERR_PARSE: return Error::Kind::parse;
        case LUMEN_ERR_CSS: return Error::Kind::css;
        case LUMEN_ERR_ASSET: return Error::Kind::asset;
        case LUMEN_ERR_WINDOW: return Error::Kind::window;
        case LUMEN_ERR_SCRIPT: return Error::Kind::script;
        case LUMEN_ERR_IO: return Error::Kind::io;
        case LUMEN_ERR_INVALID_HANDLE: return Error::Kind::invalid_handle;
        case LUMEN_ERR_INVALID_VALUE: return Error::Kind::invalid_value;
        case LUMEN_ERR_PANIC: return Error::Kind::panic;
        case LUMEN_ERR_BUFFER_TOO_SMALL: return Error::Kind::buffer_too_small;
        default: return Error::Kind::internal;
    }
}

/// The error for a failed call: `op`, then the runtime's last error text,
/// or the status's description when there is none.
inline Error error_for(LumenStatus s, std::string_view op) {
    std::string msg(op);
    msg += ": ";
    const char* detail = lumen_last_error();
    if (detail && *detail) {
        msg += detail;
    } else {
        const char* desc = lumen_status_message(s);
        msg += desc ? desc : "failed";
    }
    return Error(kind_of(s), msg);
}

inline void check(LumenStatus s, std::string_view op) {
    if (s != LUMEN_OK) throw error_for(s, op);
}

/// Print what a user callback threw; the C boundary must not unwind.
inline void report(const char* where, const char* what) noexcept {
    std::fprintf(stderr, "lumen: %s threw: %s\n", where, what);
}

template <class F>
void guarded(const char* where, F&& f) noexcept {
    try {
        f();
    } catch (const std::exception& e) {
        report(where, e.what());
    } catch (...) {
        report(where, "an exception not derived from std::exception");
    }
}

/// Run a string-out call (`call(buf, buf_len, out_len)`), sizing the buffer
/// first and retrying while the value grows between the two calls.
template <class Call>
std::string read_string(Call&& call, std::string_view op) {
    std::size_t needed = 0;
    LumenStatus s = call(nullptr, 0, &needed);
    if (s == LUMEN_OK) return std::string();
    for (;;) {
        if (s != LUMEN_ERR_BUFFER_TOO_SMALL) throw error_for(s, op);
        std::string out(needed, '\0');
        s = call(out.data(), out.size(), &needed);
        if (s == LUMEN_OK) {
            out.resize(needed);
            return out;
        }
    }
}

inline std::string owned_cstr(char* p) {
    std::string out = p ? std::string(p) : std::string();
    if (p) lumen_string_free(p);
    return out;
}

using Pairs = std::vector<std::pair<std::string, std::string>>;

inline Pairs take_kvlist(LumenKVList list) {
    Pairs out;
    out.reserve(list.len);
    for (std::size_t i = 0; i < list.len; ++i) {
        out.emplace_back(list.ptr[i].key ? list.ptr[i].key : "",
                         list.ptr[i].value ? list.ptr[i].value : "");
    }
    lumen_kvlist_free(list);
    return out;
}

inline std::vector<std::string> take_strlist(LumenStrList list) {
    std::vector<std::string> out;
    out.reserve(list.len);
    for (std::size_t i = 0; i < list.len; ++i) out.emplace_back(list.ptr[i] ? list.ptr[i] : "");
    lumen_strlist_free(list);
    return out;
}

inline std::optional<std::string> lookup(const Pairs& pairs, std::string_view key) {
    for (const auto& kv : pairs) {
        if (kv.first == key) return kv.second;
    }
    return std::nullopt;
}

struct ValueAccess;

} // namespace detail

// =====================================================================
// Color
// =====================================================================

/// An RGBA color, each channel 0..=255. An aggregate, so
/// `lumen::Color{255, 128, 0}` works.
struct Color {
    std::uint8_t r = 0;
    std::uint8_t g = 0;
    std::uint8_t b = 0;
    std::uint8_t a = 255;

    friend bool operator==(const Color& x, const Color& y) noexcept {
        return x.r == y.r && x.g == y.g && x.b == y.b && x.a == y.a;
    }
    friend bool operator!=(const Color& x, const Color& y) noexcept { return !(x == y); }

    /// Parse `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa` (the `#` is
    /// optional). Throws lumen::Error (bad_arg) on anything else.
    static Color from_hex(std::string_view hex) {
        std::string s(hex);
        if (!s.empty() && s.front() == '#') s.erase(0, 1);
        if (s.size() == 3 || s.size() == 4) {
            std::string e;
            for (char c : s) {
                e.push_back(c);
                e.push_back(c);
            }
            s = e;
        }
        if (s.size() == 6) s += "ff";
        auto bad = [&](const char* why) {
            return Error(Error::Kind::bad_arg,
                         "Color::from_hex: '" + std::string(hex) + "' " + why);
        };
        if (s.size() != 8) throw bad("is not #rgb, #rgba, #rrggbb or #rrggbbaa");
        auto nibble = [](char c) -> int {
            if (c >= '0' && c <= '9') return c - '0';
            if (c >= 'a' && c <= 'f') return c - 'a' + 10;
            if (c >= 'A' && c <= 'F') return c - 'A' + 10;
            return -1;
        };
        std::uint8_t out[4];
        for (int i = 0; i < 4; ++i) {
            int hi = nibble(s[i * 2]);
            int lo = nibble(s[i * 2 + 1]);
            if (hi < 0 || lo < 0) throw bad("has a character that is not a hex digit");
            out[i] = static_cast<std::uint8_t>((hi << 4) | lo);
        }
        return Color{out[0], out[1], out[2], out[3]};
    }

    /// `#rrggbbaa`, lower case. Round-trips with from_hex.
    std::string to_hex() const {
        static constexpr char digits[] = "0123456789abcdef";
        const std::uint8_t ch[4] = {r, g, b, a};
        std::string out = "#00000000";
        for (int i = 0; i < 4; ++i) {
            out[1 + i * 2] = digits[(ch[i] >> 4) & 0xF];
            out[2 + i * 2] = digits[ch[i] & 0xF];
        }
        return out;
    }
};

// =====================================================================
// Value: the dynamic value scripts and exposed functions exchange.
// =====================================================================

class Value {
public:
    enum class Kind { nil, boolean, integer, floating, string, array, map };

    using Array = std::vector<Value>;
    using Map = std::vector<std::pair<std::string, Value>>;

    Value() noexcept = default;

    static Value nil() { return Value(); }
    static Value boolean(bool v) {
        Value r;
        r.kind_ = Kind::boolean;
        r.bool_ = v;
        return r;
    }
    static Value integer(std::int64_t v) {
        Value r;
        r.kind_ = Kind::integer;
        r.int_ = v;
        return r;
    }
    static Value floating(double v) {
        Value r;
        r.kind_ = Kind::floating;
        r.float_ = v;
        return r;
    }
    static Value string(std::string v) {
        Value r;
        r.kind_ = Kind::string;
        r.str_ = std::move(v);
        return r;
    }
    static Value array(Array v) {
        Value r;
        r.kind_ = Kind::array;
        r.array_ = std::move(v);
        return r;
    }
    static Value map(Map v) {
        Value r;
        r.kind_ = Kind::map;
        r.map_ = std::move(v);
        return r;
    }

    Kind kind() const noexcept { return kind_; }
    bool is_nil() const noexcept { return kind_ == Kind::nil; }

    /// The payload. Each throws lumen::Error (invalid_value) when the value
    /// holds another kind; as_float also reads an integer.
    bool as_bool() const {
        expect(Kind::boolean, "a bool");
        return bool_;
    }
    std::int64_t as_int() const {
        expect(Kind::integer, "an integer");
        return int_;
    }
    double as_float() const {
        if (kind_ == Kind::integer) return static_cast<double>(int_);
        expect(Kind::floating, "a number");
        return float_;
    }
    const std::string& as_string() const {
        expect(Kind::string, "a string");
        return str_;
    }
    const Array& as_array() const {
        expect(Kind::array, "an array");
        return array_;
    }
    const Map& as_map() const {
        expect(Kind::map, "a map");
        return map_;
    }

private:
    friend struct detail::ValueAccess;

    void expect(Kind k, const char* what) const {
        if (kind_ != k) {
            throw Error(Error::Kind::invalid_value,
                        std::string("lumen::Value does not hold ") + what);
        }
    }

    Kind kind_ = Kind::nil;
    bool bool_ = false;
    std::int64_t int_ = 0;
    double float_ = 0.0;
    std::string str_;
    Array array_;
    Map map_;
};

namespace detail {

/// Converts between Value and the borrowed C LumenValue tree.
struct ValueAccess {
    /// Storage the borrowed C views point into. Lives as long as the view.
    struct Arena {
        std::vector<std::vector<LumenValue>> items;
        std::vector<std::vector<LumenMapEntry>> entries;
        void clear() {
            items.clear();
            entries.clear();
        }
    };

    static LumenValue view(const Value& v, Arena& arena) {
        LumenValue out{};
        switch (v.kind_) {
            case Value::Kind::nil:
                out.kind = LUMEN_NIL;
                break;
            case Value::Kind::boolean:
                out.kind = LUMEN_BOOL;
                out.as_.boolean = v.bool_ ? 1 : 0;
                break;
            case Value::Kind::integer:
                out.kind = LUMEN_INT;
                out.as_.integer = v.int_;
                break;
            case Value::Kind::floating:
                out.kind = LUMEN_FLOAT;
                out.as_.float_ = v.float_;
                break;
            case Value::Kind::string:
                out.kind = LUMEN_STRING;
                out.as_.string = v.str_.c_str();
                break;
            case Value::Kind::array: {
                std::vector<LumenValue> items;
                items.reserve(v.array_.size());
                for (const auto& item : v.array_) items.push_back(view(item, arena));
                arena.items.push_back(std::move(items));
                out.kind = LUMEN_ARRAY;
                out.as_.array.items = arena.items.back().data();
                out.as_.array.len = arena.items.back().size();
                break;
            }
            case Value::Kind::map: {
                std::vector<LumenMapEntry> entries;
                entries.reserve(v.map_.size());
                for (const auto& kv : v.map_) {
                    LumenMapEntry e{};
                    e.key = kv.first.c_str();
                    e.value = view(kv.second, arena);
                    entries.push_back(e);
                }
                arena.entries.push_back(std::move(entries));
                out.kind = LUMEN_MAP;
                out.as_.map.entries = arena.entries.back().data();
                out.as_.map.len = arena.entries.back().size();
                break;
            }
        }
        return out;
    }

    static Value adopt(const LumenValue& src) {
        switch (src.kind) {
            case LUMEN_NIL: return Value::nil();
            case LUMEN_BOOL: return Value::boolean(src.as_.boolean != 0);
            case LUMEN_INT: return Value::integer(src.as_.integer);
            case LUMEN_FLOAT: return Value::floating(src.as_.float_);
            case LUMEN_STRING:
                return Value::string(src.as_.string ? std::string(src.as_.string) : std::string());
            case LUMEN_ARRAY: {
                Value::Array out;
                out.reserve(src.as_.array.len);
                for (std::size_t i = 0; i < src.as_.array.len; ++i) {
                    out.push_back(adopt(src.as_.array.items[i]));
                }
                return Value::array(std::move(out));
            }
            case LUMEN_MAP: {
                Value::Map out;
                out.reserve(src.as_.map.len);
                for (std::size_t i = 0; i < src.as_.map.len; ++i) {
                    const LumenMapEntry& e = src.as_.map.entries[i];
                    out.emplace_back(e.key ? std::string(e.key) : std::string(), adopt(e.value));
                }
                return Value::map(std::move(out));
            }
        }
        return Value::nil();
    }

    /// Copy a value Lumen wrote, then release Lumen's.
    static Value take(LumenValue& v) {
        Value out = adopt(v);
        lumen_value_free(&v);
        return out;
    }
};

} // namespace detail

/// Call the script function `name` in namespace `ns`: a module's
/// (`lumen::call("canvas", "fill_rect", {...})`), a runtime builtin (`ns`
/// of "" or "lumen"), or one the app exposed ("native"). Throws
/// lumen::Error for an unknown function, arguments that do not fit the
/// signature, or a failure the function reports. Callable from any thread
/// once the app runs.
inline Value call(std::string_view ns, std::string_view name, const std::vector<Value>& args = {}) {
    detail::ValueAccess::Arena arena;
    std::vector<LumenValue> argv;
    argv.reserve(args.size());
    for (const auto& a : args) argv.push_back(detail::ValueAccess::view(a, arena));
    const std::string ns_z(ns);
    const std::string name_z(name);
    LumenValue out{};
    out.kind = LUMEN_NIL;
    detail::check(lumen_call(ns_z.c_str(), name_z.c_str(), static_cast<std::uint32_t>(argv.size()),
                             argv.empty() ? nullptr : argv.data(), &out),
                  "lumen::call(" + ns_z + "::" + name_z + ")");
    return detail::ValueAccess::take(out);
}

// =====================================================================
// Elements
// =====================================================================

class Node;
class Event;
class Listener;

/// A post-layout box. x / y are relative to the parent; client_x /
/// client_y are window coordinates.
struct Rect {
    double x = 0.0;
    double y = 0.0;
    double width = 0.0;
    double height = 0.0;
    double client_x = 0.0;
    double client_y = 0.0;
};

/// Scroll offsets and how far each axis can travel.
struct Scroll {
    double x = 0.0;
    double y = 0.0;
    double max_x = 0.0;
    double max_y = 0.0;
};

namespace detail {

inline std::vector<Node> take_nodelist(LumenNodeList list);

inline std::optional<Node> node_or_none(LumenNode handle);

/// True when `ancestor` is a proper ancestor of `node`.
inline bool descends_from(LumenNode node, LumenNode ancestor) {
    LumenNode cur = node;
    for (;;) {
        LumenNode parent = 0;
        if (lumen_node_parent(cur, &parent) != LUMEN_OK || parent == 0) return false;
        if (parent == ancestor) return true;
        cur = parent;
    }
}

} // namespace detail

/// An element's attributes, read and written by name. `node.attrs()`.
class Attrs {
public:
    explicit Attrs(LumenNode node) noexcept : node_(node) {}

    /// The attribute's value, or std::nullopt when the element has none.
    std::optional<std::string> get(std::string_view name) const { return detail::lookup(list(), name); }
    bool contains(std::string_view name) const { return get(name).has_value(); }
    void set(std::string_view name, std::string_view value) const {
        const std::string n(name), v(value);
        detail::check(lumen_node_set_attr(node_, n.c_str(), v.c_str()), "Attrs::set");
    }
    void remove(std::string_view name) const {
        const std::string n(name);
        detail::check(lumen_node_remove_attr(node_, n.c_str()), "Attrs::remove");
    }
    /// Every attribute, `id`, `class` and `text` included.
    std::vector<std::pair<std::string, std::string>> list() const {
        LumenKVList kv{};
        detail::check(lumen_node_attrs(node_, &kv), "Attrs::list");
        return detail::take_kvlist(kv);
    }

private:
    LumenNode node_;
};

/// An element's class list. `node.classes()`.
class ClassList {
public:
    explicit ClassList(LumenNode node) noexcept : node_(node) {}

    void add(std::string_view cls) const { edit(lumen_node_class_add, cls, "ClassList::add"); }
    void remove(std::string_view cls) const { edit(lumen_node_class_remove, cls, "ClassList::remove"); }
    void toggle(std::string_view cls) const { edit(lumen_node_class_toggle, cls, "ClassList::toggle"); }
    bool contains(std::string_view cls) const {
        for (const auto& c : list()) {
            if (c == cls) return true;
        }
        return false;
    }
    std::vector<std::string> list() const {
        LumenStrList sl{};
        detail::check(lumen_node_classes(node_, &sl), "ClassList::list");
        return detail::take_strlist(sl);
    }

private:
    void edit(LumenStatus (*fn)(LumenNode, const char*), std::string_view cls, const char* op) const {
        const std::string c(cls);
        detail::check(fn(node_, c.c_str()), op);
    }

    LumenNode node_;
};

/// An element's inline style, the web's `element.style`. `node.style()`.
class Style {
public:
    explicit Style(LumenNode node) noexcept : node_(node) {}

    /// The inline value of `property`, or std::nullopt when none is set.
    std::optional<std::string> get(std::string_view property) const {
        return detail::lookup(list(), property);
    }
    void set(std::string_view property, std::string_view value) const {
        const std::string p(property), v(value);
        detail::check(lumen_node_set_style(node_, p.c_str(), v.c_str()), "Style::set");
    }
    void remove(std::string_view property) const {
        const std::string p(property);
        detail::check(lumen_node_remove_style(node_, p.c_str()), "Style::remove");
    }
    std::vector<std::pair<std::string, std::string>> list() const {
        LumenKVList kv{};
        detail::check(lumen_node_inline_style(node_, &kv), "Style::list");
        return detail::take_kvlist(kv);
    }

private:
    LumenNode node_;
};

/// A handle to one element. Copying it copies the handle; the element lives
/// in the app until removed.
class Node {
public:
    explicit Node(LumenNode handle) noexcept : handle_(handle) {}

    /// The C ABI handle.
    LumenNode handle() const noexcept { return handle_; }

    friend bool operator==(const Node& a, const Node& b) noexcept { return a.handle_ == b.handle_; }
    friend bool operator!=(const Node& a, const Node& b) noexcept { return a.handle_ != b.handle_; }

    /// Whether the handle names an element in the tree, one created this
    /// tick included. A removed element reads false at once.
    bool valid() const {
        int out = 0;
        detail::check(lumen_node_valid(handle_, &out), "Node::valid");
        return out != 0;
    }

    // ---- content ---------------------------------------------------

    /// The element's text, or "" when it has none.
    std::string text() const { return attrs().get("text").value_or(std::string()); }
    void set_text(std::string_view text) const {
        const std::string t(text);
        detail::check(lumen_node_set_text(handle_, t.c_str()), "Node::set_text");
    }
    Attrs attrs() const noexcept { return Attrs(handle_); }
    ClassList classes() const noexcept { return ClassList(handle_); }
    Style style() const noexcept { return Style(handle_); }

    /// Every resolved style property, as the element is drawn.
    std::vector<std::pair<std::string, std::string>> computed_style() const {
        LumenKVList kv{};
        detail::check(lumen_node_computed_style(handle_, &kv), "Node::computed_style");
        return detail::take_kvlist(kv);
    }

    /// The children serialized as markup.
    std::string inner_markup() const {
        char* p = nullptr;
        detail::check(lumen_node_inner_markup(handle_, &p), "Node::inner_markup");
        return detail::owned_cstr(p);
    }
    /// The element and its subtree serialized as markup.
    std::string outer_markup() const {
        char* p = nullptr;
        detail::check(lumen_node_outer_markup(handle_, &p), "Node::outer_markup");
        return detail::owned_cstr(p);
    }
    /// Replace the children with the subtree parsed from `markup`. Do not
    /// pass untrusted text: it becomes live markup.
    void set_inner_markup(std::string_view markup) const {
        const std::string m(markup);
        detail::check(lumen_node_set_inner_markup(handle_, m.c_str()), "Node::set_inner_markup");
    }

    // ---- tree --------------------------------------------------------

    std::optional<Node> parent() const {
        LumenNode out = 0;
        detail::check(lumen_node_parent(handle_, &out), "Node::parent");
        return detail::node_or_none(out);
    }
    std::vector<Node> children() const {
        LumenNodeList list{};
        detail::check(lumen_node_children(handle_, &list), "Node::children");
        return detail::take_nodelist(list);
    }
    /// The first child element.
    std::optional<Node> first_child() const { return read_node(lumen_node_first_child, "Node::first_child"); }
    /// The last child element.
    std::optional<Node> last_child() const { return read_node(lumen_node_last_child, "Node::last_child"); }
    /// The next sibling.
    std::optional<Node> next() const { return read_node(lumen_node_next, "Node::next"); }
    /// The previous sibling.
    std::optional<Node> prev() const { return read_node(lumen_node_prev, "Node::prev"); }
    /// Whether `other` is this element or one of its descendants.
    bool contains(const Node& other) const {
        return other.handle_ == handle_ || detail::descends_from(other.handle_, handle_);
    }
    /// The first descendant matching `selector`, in document order.
    std::optional<Node> query(std::string_view selector) const;
    /// Every descendant matching `selector`, in document order.
    std::vector<Node> query_all(std::string_view selector) const;
    /// The nearest ancestor-or-self matching `selector`.
    std::optional<Node> closest(std::string_view selector) const {
        const std::string s(selector);
        LumenNode out = 0;
        detail::check(lumen_node_closest(handle_, s.c_str(), &out), "Node::closest");
        return detail::node_or_none(out);
    }

    void append(const Node& child) const {
        detail::check(lumen_node_append(handle_, child.handle_), "Node::append");
    }
    /// Insert `child` before `reference`, one of this element's children.
    void insert_before(const Node& child, const Node& reference) const {
        detail::check(lumen_node_insert_before(handle_, child.handle_, reference.handle_),
                      "Node::insert_before");
    }
    /// Put `other` where this element is and remove this element.
    void replace_with(const Node& other) const {
        detail::check(lumen_node_replace_with(handle_, other.handle_), "Node::replace_with");
    }
    /// Detach and remove the element and its subtree.
    void remove() const { detail::check(lumen_node_remove(handle_), "Node::remove"); }
    /// A detached deep copy of the element and its subtree.
    Node clone() const {
        LumenNode out = 0;
        detail::check(lumen_node_clone(handle_, &out), "Node::clone");
        return Node(out);
    }

    // ---- layout ------------------------------------------------------

    /// The border box after layout.
    Rect rect() const { return read_rect(lumen_node_rect, "Node::rect"); }
    /// The content box: the border box less padding and border.
    Rect content_rect() const { return read_rect(lumen_node_content_rect, "Node::content_rect"); }
    Scroll scroll() const {
        LumenScroll s{};
        detail::check(lumen_node_scroll(handle_, &s), "Node::scroll");
        return Scroll{s.x, s.y, s.max_x, s.max_y};
    }
    bool visible() const {
        int out = 0;
        detail::check(lumen_node_is_visible(handle_, &out), "Node::visible");
        return out != 0;
    }
    /// The resolved stacking order.
    int z_index() const {
        int out = 0;
        detail::check(lumen_node_z_index(handle_, &out), "Node::z_index");
        return out;
    }

    // ---- introspection -----------------------------------------------

    /// The names of the inspectable components the element carries, such
    /// as `LayoutBox` and `Visuals`.
    std::vector<std::string> components() const {
        LumenStrList sl{};
        detail::check(lumen_node_components(handle_, &sl), "Node::components");
        return detail::take_strlist(sl);
    }
    /// The fields of the component `name`; empty when the element does not
    /// carry it. A name outside the inspectable set throws lumen::Error.
    std::vector<std::pair<std::string, std::string>> component(std::string_view name) const {
        const std::string n(name);
        LumenKVList kv{};
        detail::check(lumen_node_component(handle_, n.c_str(), &kv), "Node::component");
        return detail::take_kvlist(kv);
    }

    // ---- events ------------------------------------------------------

    /// Call `f(lumen::Event&)` when an event of `type` reaches this element
    /// in the bubble phase. The Listener unbinds when destroyed; call
    /// detach() on it to keep the binding for the rest of the run.
    template <class F>
    [[nodiscard]] Listener on(std::string_view type, F&& f) const;
    /// The capture-phase form of on().
    template <class F>
    [[nodiscard]] Listener on_capture(std::string_view type, F&& f) const;

    /// Send pointer `pointer_id`'s events here until its last button comes
    /// up (the web's setPointerCapture).
    void set_pointer_capture(std::uint64_t pointer_id) const {
        detail::check(lumen_node_set_pointer_capture(handle_, pointer_id), "Node::set_pointer_capture");
    }
    void release_pointer_capture(std::uint64_t pointer_id) const {
        detail::check(lumen_node_release_pointer_capture(handle_, pointer_id),
                      "Node::release_pointer_capture");
    }
    bool has_pointer_capture(std::uint64_t pointer_id) const {
        int out = 0;
        detail::check(lumen_node_has_pointer_capture(handle_, pointer_id, &out),
                      "Node::has_pointer_capture");
        return out != 0;
    }
    /// Ask for the pointer to be locked to this element. The answer arrives
    /// as a `pointerlockchange` or `pointerlockerror` event.
    void request_pointer_lock() const {
        detail::check(lumen_node_request_pointer_lock(handle_), "Node::request_pointer_lock");
    }

private:
    template <class F>
    Listener bind(std::string_view type, bool capture, F&& f) const;

    std::optional<Node> read_node(LumenStatus (*fn)(LumenNode, LumenNode*), const char* op) const {
        LumenNode out = 0;
        detail::check(fn(handle_, &out), op);
        return detail::node_or_none(out);
    }

    Rect read_rect(LumenStatus (*fn)(LumenNode, LumenRect*), const char* op) const {
        LumenRect r{};
        detail::check(fn(handle_, &r), op);
        return Rect{r.x, r.y, r.width, r.height, r.client_x, r.client_y};
    }

    LumenNode handle_;
};

namespace detail {

inline std::vector<Node> take_nodelist(LumenNodeList list) {
    std::vector<Node> out;
    out.reserve(list.len);
    for (std::size_t i = 0; i < list.len; ++i) out.emplace_back(list.ptr[i]);
    lumen_nodelist_free(list);
    return out;
}

inline std::optional<Node> node_or_none(LumenNode handle) {
    if (handle == 0) return std::nullopt;
    return Node(handle);
}

inline std::vector<Node> query_document(std::string_view selector, const char* op) {
    const std::string s(selector);
    LumenNodeList list{};
    check(lumen_query(s.c_str(), &list), op);
    return take_nodelist(list);
}

} // namespace detail

inline std::optional<Node> Node::query(std::string_view selector) const {
    for (const Node& n : detail::query_document(selector, "Node::query")) {
        if (detail::descends_from(n.handle_, handle_)) return n;
    }
    return std::nullopt;
}

inline std::vector<Node> Node::query_all(std::string_view selector) const {
    std::vector<Node> out;
    for (const Node& n : detail::query_document(selector, "Node::query_all")) {
        if (detail::descends_from(n.handle_, handle_)) out.push_back(n);
    }
    return out;
}

// =====================================================================
// Event
// =====================================================================

/// The event a listener receives. Its fields are copied when the listener
/// is called, so they stay readable afterwards. The methods that act on the
/// event in flight (propagation, drag data, detail) throw lumen::Error
/// (invalid_handle) once the listener has returned.
class Event {
public:
    enum class PointerType { mouse, pen, touch };
    enum class DeltaMode { pixel, line, page };

    std::string type() const { return type_; }
    /// The key, for keyboard events.
    std::string key() const { return key_; }
    /// Where the key sits (`KeyW`), for keyboard events.
    std::string code() const { return code_; }
    /// The element's value, for `input` and `change`.
    std::string value() const { return value_; }

    Node target() const noexcept { return Node(ev_.target); }
    /// The element whose listener is running.
    Node current_target() const noexcept { return Node(ev_.current_target); }

    /// Pointer position relative to the target.
    double local_x() const noexcept { return ev_.local_x; }
    double local_y() const noexcept { return ev_.local_y; }
    /// Pointer position in window coordinates.
    double client_x() const noexcept { return ev_.client_x; }
    double client_y() const noexcept { return ev_.client_y; }
    /// Motion since the pointer's previous move.
    double movement_x() const noexcept { return ev_.movement_x; }
    double movement_y() const noexcept { return ev_.movement_y; }
    /// Wheel travel in pixels.
    double delta_x() const noexcept { return ev_.delta_x; }
    double delta_y() const noexcept { return ev_.delta_y; }
    /// The unit the wheel reported in before conversion to pixels.
    DeltaMode delta_mode() const noexcept {
        switch (ev_.delta_mode) {
            case LUMEN_DELTA_LINE: return DeltaMode::line;
            case LUMEN_DELTA_PAGE: return DeltaMode::page;
            default: return DeltaMode::pixel;
        }
    }
    /// The web button code: 0 primary, 1 middle, 2 secondary, 3 back,
    /// 4 forward, 5 pen eraser, -1 none.
    std::int64_t button() const noexcept { return ev_.button; }
    /// Held buttons: 1 primary, 2 secondary, 4 middle, 8 back, 16 forward,
    /// 32 eraser.
    std::uint32_t buttons() const noexcept { return ev_.buttons; }
    bool shift() const noexcept { return ev_.shift != 0; }
    bool ctrl() const noexcept { return ev_.ctrl != 0; }
    bool alt() const noexcept { return ev_.alt != 0; }
    /// Super / Command.
    bool meta() const noexcept { return ev_.super_ != 0; }

    std::uint64_t pointer_id() const noexcept { return ev_.pointer_id; }
    PointerType pointer_type() const noexcept {
        switch (ev_.pointer_type) {
            case LUMEN_POINTER_PEN: return PointerType::pen;
            case LUMEN_POINTER_TOUCH: return PointerType::touch;
            default: return PointerType::mouse;
        }
    }
    bool is_primary() const noexcept { return ev_.is_primary != 0; }
    double pressure() const noexcept { return ev_.pressure; }
    double tangential_pressure() const noexcept { return ev_.tangential_pressure; }
    double tilt_x() const noexcept { return ev_.tilt_x; }
    double tilt_y() const noexcept { return ev_.tilt_y; }
    double twist() const noexcept { return ev_.twist; }
    /// Contact size in logical pixels.
    double width() const noexcept { return ev_.width; }
    double height() const noexcept { return ev_.height; }

    void stop_propagation() const {
        live("Event::stop_propagation");
        ::lumen::detail::check(lumen_event_stop_propagation(), "Event::stop_propagation");
    }
    void stop_immediate_propagation() const {
        live("Event::stop_immediate_propagation");
        ::lumen::detail::check(lumen_event_stop_immediate_propagation(), "Event::stop_immediate_propagation");
    }
    void prevent_default() const {
        live("Event::prevent_default");
        ::lumen::detail::check(lumen_event_prevent_default(), "Event::prevent_default");
    }

    /// What a module's custom event carries, as a map; an empty map for a
    /// built-in event.
    Value detail() const {
        live("Event::detail");
        LumenValue out{};
        out.kind = LUMEN_NIL;
        ::lumen::detail::check(lumen_event_detail(&out), "Event::detail");
        return ::lumen::detail::ValueAccess::take(out);
    }
    /// The MIME kinds a drag carries, in the order they were set.
    std::vector<std::string> data_types() const {
        live("Event::data_types");
        LumenStrList sl{};
        ::lumen::detail::check(lumen_event_types(&sl), "Event::data_types");
        return ::lumen::detail::take_strlist(sl);
    }
    /// What a drag carries under the MIME kind `kind`, or "".
    std::string data(std::string_view kind) const {
        live("Event::data");
        const std::string k(kind);
        return ::lumen::detail::read_string(
            [&](char* buf, std::size_t len, std::size_t* out) {
                return lumen_event_data(k.c_str(), buf, len, out);
            },
            "Event::data");
    }
    /// From a `dragstart` listener, put `value` in the drag under `kind`.
    void set_data(std::string_view kind, std::string_view value) const {
        live("Event::set_data");
        const std::string k(kind), v(value);
        ::lumen::detail::check(lumen_event_set_data(k.c_str(), v.c_str()), "Event::set_data");
    }

private:
    friend struct EventAccess;

    explicit Event(const LumenEvent& ev)
        : ev_(ev),
          type_(read(lumen_event_type, "Event::type")),
          key_(read(lumen_event_key, "Event::key")),
          code_(read(lumen_event_code, "Event::code")),
          value_(read(lumen_event_value, "Event::value")),
          alive_(std::make_shared<std::atomic<bool>>(true)) {}

    static std::string read(LumenStatus (*fn)(char*, std::size_t, std::size_t*), const char* op) {
        return ::lumen::detail::read_string(fn, op);
    }

    void live(const char* op) const {
        if (!alive_->load()) {
            throw Error(Error::Kind::invalid_handle,
                        std::string(op) + ": the listener this event was passed to has returned");
        }
    }

    LumenEvent ev_;
    std::string type_;
    std::string key_;
    std::string code_;
    std::string value_;
    std::shared_ptr<std::atomic<bool>> alive_;
};

/// Builds and retires the Event a listener sees.
struct EventAccess {
    static Event make(const LumenEvent& ev) { return Event(ev); }
    static void retire(Event& ev) noexcept { ev.alive_->store(false); }
};

// =====================================================================
// Listener
// =====================================================================

/// An event binding. Destroying it unbinds the listener; detach() keeps the
/// binding live for the rest of the run instead. Move-only.
class Listener {
public:
    Listener() noexcept = default;
    explicit Listener(LumenEventToken token) noexcept : token_(token) {}
    Listener(const Listener&) = delete;
    Listener& operator=(const Listener&) = delete;
    Listener(Listener&& other) noexcept : token_(std::exchange(other.token_, 0)) {}
    Listener& operator=(Listener&& other) noexcept {
        if (this != &other) {
            off();
            token_ = std::exchange(other.token_, 0);
        }
        return *this;
    }
    ~Listener() { off(); }

    /// Unbind now. The listener can call this on its own Listener.
    void off() noexcept {
        if (token_ != 0) lumen_off(std::exchange(token_, 0));
    }
    /// Keep the binding for the rest of the run and let go of it.
    void detach() noexcept { token_ = 0; }
    bool active() const noexcept { return token_ != 0; }

private:
    LumenEventToken token_ = 0;
};

namespace detail {

using EventFn = std::function<void(Event&)>;

inline void event_trampoline(const LumenEvent* ev, void* user) noexcept {
    guarded("an event listener", [&] {
        Event e = EventAccess::make(*ev);
        struct Retire {
            Event& e;
            ~Retire() { EventAccess::retire(e); }
        } retire{e};
        (*static_cast<EventFn*>(user))(e);
    });
}

template <class T>
void delete_as(void* p) noexcept {
    delete static_cast<T*>(p);
}

} // namespace detail

template <class F>
Listener Node::bind(std::string_view type, bool capture, F&& f) const {
    static_assert(std::is_invocable_v<F&, Event&>, "Node::on(type, f): f must be callable as f(lumen::Event&)");
    const std::string t(type);
    auto* fn = new detail::EventFn(std::forward<F>(f));
    // On failure lumen_on has already released `fn` through the free callback.
    LumenEventToken token = lumen_on(handle_, t.c_str(), capture ? 1 : 0, &detail::event_trampoline, fn,
                                     &detail::delete_as<detail::EventFn>);
    if (token == 0) throw detail::error_for(LUMEN_ERR_BAD_ARG, "Node::on(" + t + ")");
    return Listener(token);
}

template <class F>
Listener Node::on(std::string_view type, F&& f) const {
    return bind(type, false, std::forward<F>(f));
}

template <class F>
Listener Node::on_capture(std::string_view type, F&& f) const {
    return bind(type, true, std::forward<F>(f));
}

// =====================================================================
// document
// =====================================================================

namespace document {

/// The element whose id is `id`.
inline std::optional<Node> get_by_id(std::string_view id) {
    const std::string s(id);
    LumenNode out = 0;
    detail::check(lumen_get_by_id(s.c_str(), &out), "document::get_by_id");
    return detail::node_or_none(out);
}

/// The first element matching the CSS selector, in document order.
inline std::optional<Node> query(std::string_view selector) {
    auto all = detail::query_document(selector, "document::query");
    if (all.empty()) return std::nullopt;
    return all.front();
}

/// Every element matching the CSS selector, in document order.
inline std::vector<Node> query_all(std::string_view selector) {
    return detail::query_document(selector, "document::query_all");
}

/// A new detached element with markup tag `tag`. Attach it with
/// Node::append or Node::insert_before; it shows on the next tick.
inline Node create(std::string_view tag) {
    const std::string t(tag);
    LumenNode out = 0;
    detail::check(lumen_document_create(t.c_str(), &out), "document::create");
    return Node(out);
}

/// The root element, or std::nullopt before the first tick.
inline std::optional<Node> root() {
    LumenNode out = 0;
    detail::check(lumen_document(&out), "document::root");
    return detail::node_or_none(out);
}

/// The element holding the pointer lock.
inline std::optional<Node> pointer_lock_element() { return detail::node_or_none(lumen_pointer_lock_element()); }

/// Release the pointer lock, whoever holds it.
inline void exit_pointer_lock() { detail::check(lumen_exit_pointer_lock(), "document::exit_pointer_lock"); }

} // namespace document

// =====================================================================
// Signals
// =====================================================================

/// One row of an array signal: field name to text. A `<for>` block renders
/// one copy of its body per row.
using Row = std::map<std::string, std::string>;
/// The value of an array signal.
using Rows = std::vector<Row>;

/// A watch on a signal. Destroying it stops the watch; detach() keeps it
/// running for the rest of the run instead. Move-only.
class Watch {
public:
    Watch() noexcept = default;
    explicit Watch(LumenWatchToken token) noexcept : token_(token) {}
    Watch(const Watch&) = delete;
    Watch& operator=(const Watch&) = delete;
    Watch(Watch&& other) noexcept : token_(std::exchange(other.token_, 0)) {}
    Watch& operator=(Watch&& other) noexcept {
        if (this != &other) {
            off();
            token_ = std::exchange(other.token_, 0);
        }
        return *this;
    }
    ~Watch() { off(); }

    /// Stop watching now. The watcher can call this on its own Watch.
    void off() noexcept {
        if (token_ != 0) lumen_signal_unwatch(std::exchange(token_, 0));
    }
    /// Keep the watch for the rest of the run and let go of it.
    void detach() noexcept { token_ = 0; }
    bool active() const noexcept { return token_ != 0; }

private:
    LumenWatchToken token_ = 0;
};

namespace detail {

template <class T>
inline constexpr bool is_signal_type_v =
    std::is_same_v<T, std::int64_t> || std::is_same_v<T, double> || std::is_same_v<T, bool> ||
    std::is_same_v<T, std::string> || std::is_same_v<T, Color> || std::is_same_v<T, Rows>;

/// The signal type an initial value of type U makes: any integer is
/// std::int64_t, any floating point double, any text std::string.
template <class U, class = void>
struct signal_type {
    using type = U;
};
template <>
struct signal_type<bool> {
    using type = bool;
};
template <class U>
struct signal_type<U, std::enable_if_t<std::is_integral_v<U> && !std::is_same_v<U, bool>>> {
    using type = std::int64_t;
};
template <class U>
struct signal_type<U, std::enable_if_t<std::is_floating_point_v<U>>> {
    using type = double;
};
template <>
struct signal_type<const char*> {
    using type = std::string;
};
template <>
struct signal_type<char*> {
    using type = std::string;
};
template <>
struct signal_type<std::string_view> {
    using type = std::string;
};

inline std::string cell_text(const LumenValue& v) {
    switch (v.kind) {
        case LUMEN_STRING: return v.as_.string ? v.as_.string : "";
        case LUMEN_INT: return std::to_string(v.as_.integer);
        case LUMEN_FLOAT: return std::to_string(v.as_.float_);
        case LUMEN_BOOL: return v.as_.boolean ? "true" : "false";
        default: return std::string();
    }
}

inline Rows rows_from(const LumenValue& v) {
    if (v.kind != LUMEN_ARRAY) throw Error(Error::Kind::invalid_value, "the signal does not hold rows");
    Rows out;
    out.reserve(v.as_.array.len);
    for (std::size_t i = 0; i < v.as_.array.len; ++i) {
        const LumenValue& item = v.as_.array.items[i];
        Row row;
        if (item.kind == LUMEN_MAP) {
            for (std::size_t j = 0; j < item.as_.map.len; ++j) {
                const LumenMapEntry& e = item.as_.map.entries[j];
                row[e.key ? e.key : ""] = cell_text(e.value);
            }
        }
        out.push_back(std::move(row));
    }
    return out;
}

template <class T>
T signal_value_from(const LumenValue& v, const std::string& name) {
    auto mismatch = [&]() {
        return Error(Error::Kind::invalid_value, "signal \"" + name + "\" changed to a value of another type");
    };
    if constexpr (std::is_same_v<T, std::int64_t>) {
        if (v.kind == LUMEN_INT) return v.as_.integer;
        if (v.kind == LUMEN_FLOAT) return static_cast<std::int64_t>(v.as_.float_);
        throw mismatch();
    } else if constexpr (std::is_same_v<T, double>) {
        if (v.kind == LUMEN_FLOAT) return v.as_.float_;
        if (v.kind == LUMEN_INT) return static_cast<double>(v.as_.integer);
        throw mismatch();
    } else if constexpr (std::is_same_v<T, bool>) {
        if (v.kind == LUMEN_BOOL) return v.as_.boolean != 0;
        throw mismatch();
    } else if constexpr (std::is_same_v<T, std::string>) {
        if (v.kind == LUMEN_STRING) return v.as_.string ? std::string(v.as_.string) : std::string();
        throw mismatch();
    } else if constexpr (std::is_same_v<T, Color>) {
        if (v.kind != LUMEN_INT) throw mismatch();
        const auto p = static_cast<std::uint64_t>(v.as_.integer);
        return Color{static_cast<std::uint8_t>(p >> 24), static_cast<std::uint8_t>(p >> 16),
                     static_cast<std::uint8_t>(p >> 8), static_cast<std::uint8_t>(p)};
    } else {
        return rows_from(v);
    }
}

template <class T>
struct WatchState {
    std::string name;
    std::function<void(T)> fn;
};

template <class T>
void watch_trampoline(const char*, const LumenValue* value, void* user) noexcept {
    auto* st = static_cast<WatchState<T>*>(user);
    guarded("a signal watcher", [&] { st->fn(signal_value_from<T>(*value, st->name)); });
}

} // namespace detail

/// A named signal: app state that markup binds to (`bind-text`, `<for>`)
/// and scripts read and write. T is std::int64_t, double, bool,
/// std::string, lumen::Color or lumen::Rows.
///
///     auto count = lumen::signal("count", 0);          // writes 0 once
///     lumen::signal<std::string> label("label");       // binds, writes nothing
///
/// A signal object is a name; copies refer to the same signal. Every
/// method is callable from any thread.
template <class T>
class signal {
    static_assert(detail::is_signal_type_v<T>,
                  "lumen::signal<T>: T is std::int64_t, double, bool, std::string, "
                  "lumen::Color or lumen::Rows");

public:
    /// Refer to the signal `name` without writing it.
    explicit signal(std::string_view name) : name_(name) {}
    /// Refer to the signal `name` and write `initial` to it.
    signal(std::string_view name, const T& initial) : name_(name) { set(initial); }

    const std::string& name() const noexcept { return name_; }

    /// The value last written, by this program or by the app (a script, a
    /// two-way binding), as of the last finished tick. Throws lumen::Error
    /// when the signal holds no value of type T.
    T get() const {
        const char* n = name_.c_str();
        if constexpr (std::is_same_v<T, std::int64_t>) {
            std::int64_t out = 0;
            detail::check(lumen_signal_get_int64(n, &out), op("get"));
            return out;
        } else if constexpr (std::is_same_v<T, double>) {
            double out = 0.0;
            detail::check(lumen_signal_get_float64(n, &out), op("get"));
            return out;
        } else if constexpr (std::is_same_v<T, bool>) {
            bool out = false;
            detail::check(lumen_signal_get_bool(n, &out), op("get"));
            return out;
        } else if constexpr (std::is_same_v<T, std::string>) {
            return detail::read_string(
                [&](char* buf, std::size_t len, std::size_t* out) { return lumen_signal_get_str(n, buf, len, out); },
                op("get"));
        } else if constexpr (std::is_same_v<T, Color>) {
            std::uint8_t out[4] = {0, 0, 0, 0};
            detail::check(lumen_signal_get_color(n, out), op("get"));
            return Color{out[0], out[1], out[2], out[3]};
        } else {
            LumenValue out{};
            out.kind = LUMEN_NIL;
            detail::check(lumen_signal_get_array(n, &out), op("get"));
            struct Free {
                LumenValue& v;
                ~Free() { lumen_value_free(&v); }
            } free_out{out};
            return detail::rows_from(out);
        }
    }

    /// Write `value`. Markup bound to the signal shows it on the next tick;
    /// get() reads it back at once.
    void set(const T& value) const {
        const char* n = name_.c_str();
        if constexpr (std::is_same_v<T, std::int64_t>) {
            detail::check(lumen_signal_set_int64(n, value), op("set"));
        } else if constexpr (std::is_same_v<T, double>) {
            detail::check(lumen_signal_set_float64(n, value), op("set"));
        } else if constexpr (std::is_same_v<T, bool>) {
            detail::check(lumen_signal_set_bool(n, value), op("set"));
        } else if constexpr (std::is_same_v<T, std::string>) {
            detail::check(lumen_signal_set_str(n, value.c_str()), op("set"));
        } else if constexpr (std::is_same_v<T, Color>) {
            const std::uint8_t rgba[4] = {value.r, value.g, value.b, value.a};
            detail::check(lumen_signal_set_color(n, rgba), op("set"));
        } else {
            Value::Array rows;
            rows.reserve(value.size());
            for (const Row& row : value) {
                Value::Map fields;
                for (const auto& kv : row) fields.emplace_back(kv.first, Value::string(kv.second));
                rows.push_back(Value::map(std::move(fields)));
            }
            const Value v = Value::array(std::move(rows));
            detail::ValueAccess::Arena arena;
            const LumenValue lv = detail::ValueAccess::view(v, arena);
            detail::check(lumen_signal_set_array(n, &lv), op("set"));
        }
    }

    /// set(f(get())).
    template <class F>
    void update(F&& f) const {
        set(static_cast<T>(std::forward<F>(f)(get())));
    }

    /// Call `f(T)` on the tick thread each tick the value changed, and once
    /// with the current value on the first tick after the watch starts. The
    /// Watch stops it when destroyed; call detach() on it to keep it.
    template <class F>
    [[nodiscard]] Watch watch(F&& f) const {
        static_assert(std::is_invocable_v<F&, T>, "signal<T>::watch(f): f must be callable as f(T)");
        auto* st = new detail::WatchState<T>{name_, std::function<void(T)>(std::forward<F>(f))};
        // On failure lumen_signal_watch has already released `st`.
        LumenWatchToken token = lumen_signal_watch(name_.c_str(), &detail::watch_trampoline<T>, st,
                                                   &detail::delete_as<detail::WatchState<T>>);
        if (token == 0) throw detail::error_for(LUMEN_ERR_BAD_ARG, op("watch"));
        return Watch(token);
    }

private:
    std::string op(const char* what) const { return "signal(\"" + name_ + "\")." + what; }

    std::string name_;
};

template <class U>
signal(std::string_view, U) -> signal<typename detail::signal_type<U>::type>;

// =====================================================================
// window, history
// =====================================================================

/// A timer from window::set_timeout or window::set_interval. A plain
/// handle: dropping it leaves the timer running; clear() cancels it.
class Timer {
public:
    Timer() noexcept = default;
    explicit Timer(LumenTimer id) noexcept : id_(id) {}

    /// Cancel the timer. A no-op once a timeout has fired or the timer was
    /// cleared. Callable from the timer's own callback.
    void clear() {
        if (id_ != 0) detail::check(lumen_window_clear_timer(std::exchange(id_, 0)), "Timer::clear");
    }
    LumenTimer handle() const noexcept { return id_; }

private:
    LumenTimer id_ = 0;
};

namespace detail {

using TimerFn = std::function<void()>;

inline void timer_trampoline(void* user) noexcept {
    guarded("a timer", [&] { (*static_cast<TimerFn*>(user))(); });
}

template <class F>
Timer start_timer(LumenTimer (*start)(double, LumenTimerFn, void*, LumenFreeFn), double seconds, F&& f,
                  const char* op) {
    static_assert(std::is_invocable_v<F&>, "the timer callback must be callable as f()");
    auto* fn = new TimerFn(std::forward<F>(f));
    // On failure the start call has already released `fn`.
    LumenTimer id = start(seconds, &timer_trampoline, fn, &delete_as<TimerFn>);
    if (id == 0) throw error_for(LUMEN_ERR_BAD_ARG, op);
    return Timer(id);
}

} // namespace detail

/// The current window: the window of the event being handled, else the
/// primary window. Setters ask for a change the window applies after the
/// tick; getters report what the window has.
namespace window {

struct Size {
    float width = 0.0f;
    float height = 0.0f;
};

inline std::string title() {
    return detail::read_string(
        [](char* buf, std::size_t len, std::size_t* out) { return lumen_window_title(LUMEN_WINDOW_CURRENT, buf, len, out); },
        "window::title");
}
inline void set_title(std::string_view title) {
    const std::string t(title);
    detail::check(lumen_window_set_title(LUMEN_WINDOW_CURRENT, t.c_str()), "window::set_title");
}
/// The inner size in logical pixels.
inline Size size() {
    Size s;
    detail::check(lumen_window_size(LUMEN_WINDOW_CURRENT, &s.width, &s.height), "window::size");
    return s;
}
/// Ask for an inner size in logical pixels; the window manager may adjust
/// it.
inline void set_size(float width, float height) {
    detail::check(lumen_window_set_size(LUMEN_WINDOW_CURRENT, width, height), "window::set_size");
}
/// The device-pixel ratio.
inline float dpr() {
    float out = 1.0f;
    detail::check(lumen_window_dpr(LUMEN_WINDOW_CURRENT, &out), "window::dpr");
    return out;
}
/// Close the window through the same path its close button takes, so the
/// close hooks can veto it. Closing the only window ends the app.
inline void close() { detail::check(lumen_window_close(LUMEN_WINDOW_CURRENT), "window::close"); }

/// Go to a page path (`"settings"`, `"/user/7"`, `"/"`).
inline void set_href(std::string_view path) {
    const std::string p(path);
    detail::check(lumen_window_set_href(p.c_str()), "window::set_href");
}
/// Load the current page again.
inline void reload() { detail::check(lumen_window_reload(), "window::reload"); }
/// The current page path; "" before the first page mounts.
inline std::string location_path() {
    return detail::read_string(
        [](char* buf, std::size_t len, std::size_t* out) { return lumen_window_location_path(buf, len, out); },
        "window::location_path");
}

/// Call `f()` once, `seconds` from now, on the tick thread. 0 fires on the
/// next tick. Callable before the app runs.
template <class F>
Timer set_timeout(double seconds, F&& f) {
    return detail::start_timer(lumen_window_set_timeout, seconds, std::forward<F>(f), "window::set_timeout");
}
/// Call `f()` every `seconds` on the tick thread until cleared. 0 fires on
/// every tick. Callable before the app runs.
template <class F>
Timer set_interval(double seconds, F&& f) {
    return detail::start_timer(lumen_window_set_interval, seconds, std::forward<F>(f), "window::set_interval");
}

} // namespace window

namespace history {

inline void back() { detail::check(lumen_history_back(), "history::back"); }
inline void forward() { detail::check(lumen_history_forward(), "history::forward"); }
/// Step `delta` entries: negative goes back, positive forward.
inline void go(int delta) { detail::check(lumen_history_go(delta), "history::go"); }

} // namespace history

// =====================================================================
// App
// =====================================================================

namespace detail {

template <class F>
struct callable_traits : callable_traits<decltype(&F::operator())> {};
template <class R, class... A>
struct callable_traits<R (*)(A...)> {
    using result = R;
    using args = std::tuple<A...>;
};
template <class R, class... A>
struct callable_traits<R(A...)> : callable_traits<R (*)(A...)> {};
template <class C, class R, class... A>
struct callable_traits<R (C::*)(A...)> : callable_traits<R (*)(A...)> {};
template <class C, class R, class... A>
struct callable_traits<R (C::*)(A...) const> : callable_traits<R (*)(A...)> {};

using ExposedFn = std::function<Value(const std::vector<Value>&)>;

template <class F, std::size_t... I>
Value invoke_exposed(F& f, const std::vector<Value>& args, std::index_sequence<I...>) {
    using R = typename callable_traits<std::decay_t<F>>::result;
    if constexpr (std::is_void_v<R>) {
        f(args[I]...);
        return Value::nil();
    } else {
        static_assert(std::is_same_v<std::decay_t<R>, Value>,
                      "App::expose(name, f): f must return lumen::Value or void");
        return f(args[I]...);
    }
}

template <class F>
ExposedFn make_exposed(F&& f, std::size_t arity) {
    using Traits = callable_traits<std::decay_t<F>>;
    using Seq = std::make_index_sequence<std::tuple_size_v<typename Traits::args>>;
    return [fn = std::forward<F>(f), arity](const std::vector<Value>& given) mutable -> Value {
        std::vector<Value> args = given;
        if (args.size() < arity) args.resize(arity);
        return invoke_exposed(fn, args, Seq{});
    };
}

inline void exposed_trampoline(LumenValue* out, int argc, const LumenValue* argv, void* user) noexcept {
    guarded("an exposed function", [&] {
        std::vector<Value> args;
        args.reserve(static_cast<std::size_t>(argc));
        for (int i = 0; i < argc; ++i) args.push_back(ValueAccess::adopt(argv[i]));
        Value result = (*static_cast<ExposedFn*>(user))(args);
        // Lumen reads *out after this returns, so the value and the storage
        // its view points into stay in thread-local slots until the next call
        // on this thread. Two slots cover a call that re-enters before Lumen
        // has read the first.
        thread_local Value owners[2];
        thread_local ValueAccess::Arena arenas[2];
        thread_local unsigned slot = 0;
        slot ^= 1u;
        owners[slot] = std::move(result);
        arenas[slot].clear();
        *out = ValueAccess::view(owners[slot], arenas[slot]);
    });
}

using ReadyFn = std::function<void()>;

inline void ready_trampoline(void* user) noexcept {
    guarded("a ready hook", [&] { (*static_cast<ReadyFn*>(user))(); });
}

using CloseFn = std::function<bool()>;

inline int close_trampoline(void* user) noexcept {
    int allow = 1;
    guarded("the close hook", [&] { allow = (*static_cast<CloseFn*>(user))() ? 1 : 0; });
    return allow;
}

inline std::string path_utf8(const std::filesystem::path& p) {
#if defined(_WIN32)
    auto u8 = p.u8string();
    return std::string(u8.begin(), u8.end());
#else
    return p.string();
#endif
}

inline std::filesystem::path executable_path() {
#if defined(_WIN32)
    std::wstring buf(260, L'\0');
    for (;;) {
        DWORD n = GetModuleFileNameW(nullptr, buf.data(), static_cast<DWORD>(buf.size()));
        if (n == 0) throw Error(Error::Kind::io, "lumen::App: cannot read the executable's path");
        if (n < buf.size()) {
            buf.resize(n);
            return std::filesystem::path(buf);
        }
        buf.resize(buf.size() * 2);
    }
#elif defined(__APPLE__)
    std::uint32_t size = 0;
    _NSGetExecutablePath(nullptr, &size);
    std::string buf(size, '\0');
    if (_NSGetExecutablePath(buf.data(), &size) != 0) {
        throw Error(Error::Kind::io, "lumen::App: cannot read the executable's path");
    }
    buf.resize(std::char_traits<char>::length(buf.c_str()));
    std::error_code ec;
    auto canonical = std::filesystem::canonical(buf, ec);
    return ec ? std::filesystem::path(buf) : canonical;
#else
    std::error_code ec;
    auto p = std::filesystem::read_symlink("/proc/self/exe", ec);
    if (ec) throw Error(Error::Kind::io, "lumen::App: cannot read /proc/self/exe: " + ec.message());
    return p;
#endif
}

/// The nearest directory at or above the executable's that holds
/// lumen.toml.
inline std::filesystem::path find_app_dir() {
    const auto exe = executable_path();
    std::error_code ec;
    for (auto dir = exe.parent_path(); !dir.empty(); dir = dir.parent_path()) {
        if (std::filesystem::is_regular_file(dir / "lumen.toml", ec)) return dir;
        if (dir == dir.parent_path()) break;
    }
    throw Error(Error::Kind::bad_path,
                "lumen::App: no lumen.toml in " + path_utf8(exe.parent_path()) + " or any directory above it");
}

} // namespace detail

/// The app. Constructing it finds the app's lumen.toml, starting at the
/// running executable's directory and walking up, and checks that the
/// loaded library speaks this header's ABI. Static window configuration
/// (title, size) lives in lumen.toml.
///
/// The App owns the callables given to ready(), expose() and on_close()
/// until it is destroyed, so keep it alive across run().
class App {
public:
    App() {
        const std::uint32_t lib = lumen_abi_version();
        if ((lib >> 8) != (static_cast<std::uint32_t>(LUMEN_ABI_VERSION) >> 8)) {
            throw Error(Error::Kind::abi_mismatch, "lumen::App: the header speaks ABI " +
                                                       version_text(LUMEN_ABI_VERSION) +
                                                       " but the loaded library speaks " + version_text(lib));
        }
        const std::string dir = detail::path_utf8(detail::find_app_dir());
        raw_ = lumen_app_new(dir.c_str());
        if (!raw_) throw detail::error_for(LUMEN_ERR_BAD_PATH, "lumen::App(" + dir + ")");
    }

    App(const App&) = delete;
    App& operator=(const App&) = delete;
    App(App&&) = delete;
    App& operator=(App&&) = delete;

    ~App() {
        if (raw_) lumen_app_free(raw_);
    }

    /// Call `f()` once, on the first tick the element tree can be queried
    /// and before any input is handled. Several hooks run in the order they
    /// were added.
    template <class F>
    void ready(F&& f) {
        static_assert(std::is_invocable_v<F&>, "App::ready(f): f must be callable as f()");
        auto fn = std::make_unique<detail::ReadyFn>(std::forward<F>(f));
        detail::check(lumen_app_on_ready(handle("App::ready"), &detail::ready_trampoline, fn.get()), "App::ready");
        ready_.push_back(std::move(fn));
    }

    /// Make `f` callable from the app's scripts as `name`. Each parameter
    /// of `f` is a `const lumen::Value&`, and their count is the arity
    /// scripts call it with; `f` returns a lumen::Value or nothing. A
    /// candela script declares `host "native" { any name(...); }` and calls
    /// `native::name(...)`.
    template <class F>
    void expose(std::string_view name, F&& f) {
        using Args = typename detail::callable_traits<std::decay_t<F>>::args;
        constexpr std::size_t arity = std::tuple_size_v<Args>;
        auto fn = std::make_unique<detail::ExposedFn>(detail::make_exposed(std::forward<F>(f), arity));
        const std::string n(name);
        detail::check(lumen_app_expose(handle("App::expose"), n.c_str(), static_cast<std::uint32_t>(arity),
                                       &detail::exposed_trampoline, fn.get()),
                      "App::expose(" + n + ")");
        exposed_.push_back(std::move(fn));
    }

    /// Call `f` on each request to close a window, before anything is torn
    /// down. `f` returns bool (false keeps the window open) or nothing
    /// (always closes). A second call replaces the hook. A hook that throws
    /// lets the close go ahead.
    template <class F>
    void on_close(F&& f) {
        auto fn = std::make_unique<detail::CloseFn>();
        if constexpr (std::is_invocable_r_v<bool, F&>) {
            *fn = std::forward<F>(f);
        } else {
            static_assert(std::is_invocable_v<F&>, "App::on_close(f): f must be callable as bool() or void()");
            *fn = [g = std::forward<F>(f)]() mutable {
                g();
                return true;
            };
        }
        detail::check(lumen_app_on_close(handle("App::on_close"), &detail::close_trampoline, fn.get()),
                      "App::on_close");
        close_ = std::move(fn);
    }

    /// Run the app until its window closes. Started with LUMEN_HEADLESS in
    /// the environment, it renders
    /// offscreen for LUMEN_HEADLESS_TICKS ticks instead of opening a
    /// window. Throws lumen::Error when the app fails.
    void run() { detail::check(lumen_app_run(take("App::run")), "App::run"); }

    /// Build the app and drive `ticks` ticks with no window and no
    /// rendering: scripts, signals, ready hooks, timers and watchers run;
    /// no input arrives. For tests and CI.
    void run_headless(std::uint32_t ticks) {
        detail::check(lumen_app_run_headless(take("App::run_headless"), ticks), "App::run_headless");
    }

    /// Ask the running app to quit. Every window is asked to close, and a
    /// close hook can veto it.
    static void quit() { detail::check(lumen_app_quit(), "App::quit"); }

private:
    static std::string version_text(std::uint32_t v) {
        return std::to_string(v >> 16) + "." + std::to_string((v >> 8) & 0xFF) + "." + std::to_string(v & 0xFF);
    }

    LumenApp* handle(const char* op) const {
        if (!raw_) throw Error(Error::Kind::invalid_handle, std::string(op) + ": the app has already run");
        return raw_;
    }

    LumenApp* take(const char* op) {
        LumenApp* app = handle(op);
        raw_ = nullptr;
        return app;
    }

    LumenApp* raw_ = nullptr;
    std::vector<std::unique_ptr<detail::ReadyFn>> ready_;
    std::vector<std::unique_ptr<detail::ExposedFn>> exposed_;
    std::unique_ptr<detail::CloseFn> close_;
};

} // namespace lumen

#endif // LUMEN_SDK_HPP
