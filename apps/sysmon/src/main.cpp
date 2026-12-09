// Sysmon: a system monitor written in C++ on the Lumen C++ SDK.
//
// Every signal the markup binds is written from this program. A timer on
// the tick thread samples /proc every half second; the history bars are
// static elements in main.lmn whose heights it sets directly.

#include <lumen.hpp>

#include <algorithm>
#include <cctype>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <filesystem>
#include <fstream>
#include <sstream>
#include <string>
#include <unordered_map>
#include <vector>

namespace fs = std::filesystem;
using namespace std::chrono_literals;

// One signal per label the markup binds. Naming a signal makes no call into
// the runtime, so these are safe as file-scope constants.
static const lumen::signal<std::string> cpu_label{"cpu_label"};
static const lumen::signal<std::string> mem_label{"mem_label"};
static const lumen::signal<std::string> mem_sub_label{"mem_sub_label"};
static const lumen::signal<std::string> cpu_cores_label{"cpu_cores_label"};
static const lumen::signal<std::string> updated_label{"updated_label"};
static const lumen::signal<std::string> proc_label{"proc_label"};
static const lumen::signal<lumen::Rows> procs{"procs"};

// ---------- /proc parsing ----------

struct CpuStat {
    uint64_t user = 0, nice = 0, sys = 0, idle = 0;
    uint64_t iowait = 0, irq = 0, softirq = 0, steal = 0;
    uint64_t total() const { return user + nice + sys + idle + iowait + irq + softirq + steal; }
    uint64_t busy()  const { return total() - idle - iowait; }
};

static bool parse_cpu_line(const std::string& line, CpuStat& out) {
    std::istringstream is(line);
    std::string tag;
    is >> tag >> out.user >> out.nice >> out.sys >> out.idle
       >> out.iowait >> out.irq >> out.softirq >> out.steal;
    return !is.fail();
}

static CpuStat read_cpu_total() {
    std::ifstream f("/proc/stat");
    std::string line;
    CpuStat s{};
    if (std::getline(f, line)) parse_cpu_line(line, s);
    return s;
}

static std::vector<CpuStat> read_cpu_per_core() {
    std::vector<CpuStat> v;
    std::ifstream f("/proc/stat");
    std::string line;
    while (std::getline(f, line)) {
        if (line.rfind("cpu", 0) != 0) break;
        // First "cpu " line is the aggregate; per-core lines look like "cpu0", "cpu1", ...
        if (line.size() < 4 || line[3] == ' ') continue;
        if (!std::isdigit(static_cast<unsigned char>(line[3]))) break;
        CpuStat s{};
        if (parse_cpu_line(line, s)) v.push_back(s);
    }
    return v;
}

static uint64_t read_kb_field(const char* key) {
    std::ifstream f("/proc/meminfo");
    std::string line;
    size_t klen = std::strlen(key);
    while (std::getline(f, line)) {
        if (line.size() > klen && line.compare(0, klen, key) == 0 && line[klen] == ':') {
            std::istringstream is(line.substr(klen + 1));
            uint64_t v = 0;
            is >> v;
            return v;
        }
    }
    return 0;
}

struct ProcEntry {
    int         pid = 0;
    std::string name;
    uint64_t    cpu_jiffies = 0;
    uint64_t    rss_kb = 0;
};

static std::vector<ProcEntry> read_processes() {
    std::vector<ProcEntry> out;
    std::error_code ec;
    for (auto const& dirent : fs::directory_iterator("/proc", ec)) {
        if (!dirent.is_directory(ec)) continue;
        auto nm = dirent.path().filename().string();
        if (nm.empty() || !std::all_of(nm.begin(), nm.end(),
                                       [](unsigned char c) { return std::isdigit(c); })) {
            continue;
        }
        std::ifstream sf(dirent.path() / "stat");
        if (!sf) continue;
        std::string line;
        if (!std::getline(sf, line)) continue;
        auto open  = line.find('(');
        auto close = line.rfind(')');
        if (open == std::string::npos || close == std::string::npos || close <= open) continue;
        ProcEntry p{};
        p.pid  = std::atoi(nm.c_str());
        p.name = line.substr(open + 1, close - open - 1);
        std::istringstream is(line.substr(close + 2));
        std::string state;
        is >> state;
        // After comm + state, /proc/[pid]/stat has 10 fields before utime (field 14).
        for (int i = 0; i < 10; ++i) {
            std::string tmp;
            is >> tmp;
        }
        uint64_t utime = 0, stime = 0;
        is >> utime >> stime;
        // skip 8 fields to get to rss (field 24)
        for (int i = 0; i < 8; ++i) {
            std::string tmp;
            is >> tmp;
        }
        uint64_t rss_pages = 0;
        is >> rss_pages;
        p.cpu_jiffies = utime + stime;
        p.rss_kb      = rss_pages * 4;  // 4 KiB pages on x86_64
        out.push_back(std::move(p));
    }
    return out;
}

// ---------- rolling history bars ----------
//
// The 16 bars per strip are static markup (main.lmn, id="cpu-bar-0" ..
// "cpu-bar-15" and "mem-bar-0" .. "mem-bar-15"). Each sample sets their
// heights through the element API, a property change on elements that
// persist rather than a respawn.

constexpr int HISTO_N = 16;

// Pixel height for each of the 8 levels a sample can land in.
constexpr double kBarHeightPx[8] = {6, 10, 15, 20, 25, 30, 36, 44};

// Quantize a 0..100 percentage into one of 8 height levels, with the same
// boundaries as datagrid's bucket_for (apps/datagrid).
static int bucket_for(double pct) {
    double t = pct / 100.0;
    if (t < 0.125) return 0;
    if (t < 0.25)  return 1;
    if (t < 0.375) return 2;
    if (t < 0.5)   return 3;
    if (t < 0.625) return 4;
    if (t < 0.75)  return 5;
    if (t < 0.875) return 6;
    return 7;
}

// Push one sample onto a rolling window, dropping the oldest once full.
static void push_sample(std::deque<double>& hist, double v) {
    hist.push_back(v);
    if (hist.size() > static_cast<size_t>(HISTO_N)) hist.pop_front();
}

// One strip's bars, looked up by id once the tree exists.
static std::vector<lumen::Node> find_bars(const std::string& prefix) {
    std::vector<lumen::Node> nodes;
    for (int i = 0; i < HISTO_N; ++i) {
        if (auto n = lumen::document::get_by_id(prefix + std::to_string(i))) nodes.push_back(*n);
    }
    return nodes;
}

// Paint the rolling window onto a strip, left-padded with the oldest
// sample until the window fills. Bar 0 is the oldest sample.
static void paint_bars(const std::deque<double>& hist, const std::vector<lumen::Node>& nodes) {
    for (size_t i = 0; i < nodes.size(); ++i) {
        int idx = static_cast<int>(hist.size()) - HISTO_N + static_cast<int>(i);
        double v = hist.empty() ? 0.0 : hist[static_cast<size_t>(idx < 0 ? 0 : idx)];
        char px[16];
        std::snprintf(px, sizeof(px), "%.0fpx", kBarHeightPx[bucket_for(v)]);
        nodes[i].style().set("height", px);
    }
}

// ---------- sampler ----------

class Sampler {
public:
    Sampler()
        : prev_total_(read_cpu_total()),
          cores_(read_cpu_per_core().size()),
          last_proc_refresh_(std::chrono::steady_clock::now() - 1h) {}

    void find_bars() {
        cpu_bars_ = ::find_bars("cpu-bar-");
        mem_bars_ = ::find_bars("mem-bar-");
    }

    void sample() {
        CpuStat now_total = read_cpu_total();
        double cpu_pct = 0.0;
        uint64_t dt = now_total.total() - prev_total_.total();
        uint64_t db = now_total.busy() - prev_total_.busy();
        if (dt > 0) cpu_pct = 100.0 * static_cast<double>(db) / static_cast<double>(dt);
        prev_total_ = now_total;

        uint64_t mem_total_kb = read_kb_field("MemTotal");
        uint64_t mem_avail_kb = read_kb_field("MemAvailable");
        uint64_t mem_used_kb  = (mem_total_kb > mem_avail_kb) ? mem_total_kb - mem_avail_kb : 0;
        double   mem_used_mb  = mem_used_kb / 1024.0;
        double   mem_total_mb = mem_total_kb / 1024.0;
        double   mem_pct      = mem_total_kb > 0
                                  ? 100.0 * static_cast<double>(mem_used_kb)
                                          / static_cast<double>(mem_total_kb)
                                  : 0.0;

        char buf[96];
        std::snprintf(buf, sizeof(buf), "%.2f%%", cpu_pct);
        cpu_label.set(buf);
        std::snprintf(buf, sizeof(buf), "%.1f GB", mem_used_mb / 1024.0);
        mem_label.set(buf);
        std::snprintf(buf, sizeof(buf), "of %.1f GB - %.1f%%", mem_total_mb / 1024.0, mem_pct);
        mem_sub_label.set(buf);
        std::snprintf(buf, sizeof(buf), "across %zu cores", cores_);
        cpu_cores_label.set(buf);
        std::snprintf(buf, sizeof(buf), "sample #%d", ++seq_);
        updated_label.set(buf);

        push_sample(cpu_hist_, cpu_pct);
        push_sample(mem_hist_, mem_pct);
        paint_bars(cpu_hist_, cpu_bars_);
        paint_bars(mem_hist_, mem_bars_);

        auto now = std::chrono::steady_clock::now();
        if (now - last_proc_refresh_ >= 3s) {
            last_proc_refresh_ = now;
            refresh_processes();
        }
    }

private:
    void refresh_processes() {
        auto list = read_processes();
        std::unordered_map<int, uint64_t> cur_proc_cpu;
        cur_proc_cpu.reserve(list.size());
        for (auto const& p : list) cur_proc_cpu[p.pid] = p.cpu_jiffies;

        struct Ranked {
            int         pid;
            std::string name;
            double      cpu_delta;
            double      mem_mb;
        };
        std::vector<Ranked> ranked;
        ranked.reserve(list.size());
        for (auto const& p : list) {
            auto it = prev_proc_cpu_.find(p.pid);
            uint64_t prev = it == prev_proc_cpu_.end() ? p.cpu_jiffies : it->second;
            ranked.push_back({
                p.pid, p.name,
                static_cast<double>(p.cpu_jiffies - prev),
                p.rss_kb / 1024.0,
            });
        }
        prev_proc_cpu_ = std::move(cur_proc_cpu);
        std::sort(ranked.begin(), ranked.end(),
                  [](auto const& a, auto const& b) { return a.cpu_delta > b.cpu_delta; });
        if (ranked.size() > 200) ranked.resize(200);

        lumen::Rows rows;
        rows.reserve(ranked.size());
        for (auto const& r : ranked) {
            char cpu_str[32], mem_str[32];
            std::snprintf(cpu_str, sizeof(cpu_str), "%.1f%%", r.cpu_delta);
            std::snprintf(mem_str, sizeof(mem_str), "%.0f MB", r.mem_mb);
            rows.push_back({
                {"id",      "p-" + std::to_string(r.pid)},
                {"pid",     std::to_string(r.pid)},
                {"name",    r.name},
                {"cpu_str", cpu_str},
                {"mem_str", mem_str},
            });
        }
        procs.set(rows);
        proc_label.set(std::to_string(ranked.size()) + " shown");
    }

    CpuStat prev_total_;
    size_t cores_;
    std::chrono::steady_clock::time_point last_proc_refresh_;
    std::unordered_map<int, uint64_t> prev_proc_cpu_;
    int seq_ = 0;
    std::deque<double> cpu_hist_;
    std::deque<double> mem_hist_;
    std::vector<lumen::Node> cpu_bars_;
    std::vector<lumen::Node> mem_bars_;
};

// ---------- main ----------

int main() {
    try {
        lumen::App app;
        Sampler sampler;

        // Seed the labels so the first frame shows placeholders, not dashes.
        for (const auto* label : {&cpu_label, &mem_label, &mem_sub_label, &cpu_cores_label, &proc_label}) {
            label->set("...");
        }
        updated_label.set("starting");

        app.ready([&sampler] {
            sampler.find_bars();
            sampler.sample();
            lumen::window::set_interval(0.5, [&sampler] { sampler.sample(); });
            if (auto doc = lumen::document::root()) {
                doc->on("command", [](lumen::Event& e) {
                    const lumen::Value detail = e.detail();
                    for (const auto& [key, value] : detail.as_map()) {
                        if (key == "id" && value.as_string() == "close-window") lumen::window::close();
                    }
                }).detach();
            }
        });

        app.run();
    } catch (const lumen::Error& e) {
        std::fprintf(stderr, "sysmon: %s\n", e.what());
        return 1;
    }
    return 0;
}
