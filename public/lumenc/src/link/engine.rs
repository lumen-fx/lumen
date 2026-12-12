//! An engine of the app's own for a folder package.
//!
//! A folder package ships the engine as a shared library beside the
//! executable: `liblumen_engine` on Linux and macOS, which `liblumen` and every
//! runtime module link against, and `lumen.dll` on Windows, where the engine is
//! compiled into the C library itself. The toolchain's copy carries every
//! optional capability (the tray, notifications, dialogs, the HTTP client, the
//! developer tools) and exports every symbol its crate graph defines, which is
//! most of its size.
//!
//! The release publishes the link that produced it as an engine kit (see
//! [`lumen_modules::link_kit`]), and replaying that link is how a package gets
//! an engine of its own, with no compiler involved:
//!
//! - Each capability the app uses is forced onto the line by its register
//!   symbol, and nothing else names one, so the others are left out. Which
//!   ones the app uses is [`CapabilityChoice::select`]'s answer.
//! - On Linux and macOS the export list is replaced with the names the files
//!   shipped beside the engine resolve against it (the keep list), each one
//!   forced in, and section garbage collection drops everything nothing
//!   reaches. What the toolchain's engine exported for code nobody ships stops
//!   being kept alive.
//! - On Windows `lumen.dll` exports the C ABI and nothing more, so its own
//!   export list stays, less the register symbols of the capabilities left
//!   out. The script host modules the app's program runs on are forced in
//!   the way a capability is, since no file beside `lumen.dll` could be
//!   opened; on Linux and macOS they ship beside the engine and count among
//!   the consumers instead.
//!
//! The engine build id is untouched by a relink, so the runtime modules
//! shipped beside the engine still pass the loader's handshake.
//!
//! When there is no kit to replay - none published for this release, none
//! downloadable, another platform's package, a toolchain built locally - the
//! toolchain's engine travels whole and the package step says so in one line.
//! An app whose `[capabilities]` turns something off is refused then rather
//! than shipped with what it asked to leave out.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use lumen_ir::artifact::UnlinkedCapability;
use lumen_modules::link_kit::{KitCapability, KitModule, LinkArg, Manifest};
use lumen_runtime::modules::DependenciesCfg;
use object::{BinaryFormat, Object, ObjectSymbol};

use crate::link::kit::{self, CapabilityChoice, KitKind, Library};
use crate::package::cli::Target;
use crate::package::release;

/// Everything the engine step of one package works from.
pub(crate) struct EngineJob<'a> {
    /// The platform being packaged.
    pub(crate) target: Target,
    /// `--lib-dir`, which a static kit is looked for in; an engine kit is not.
    pub(crate) lib_dir: Option<&'a Path>,
    /// The toolchain's own engine: `liblumen_engine` on Linux and macOS,
    /// `lumen.dll` on Windows.
    pub(crate) full: &'a Path,
    /// Where the package's engine goes.
    pub(crate) out: &'a Path,
    /// Every file shipped beside the engine that resolves symbols against it:
    /// `liblumen`, the Rust standard library, each runtime module. Empty on
    /// Windows, where nothing does.
    pub(crate) consumers: &'a [PathBuf],
    /// The runtime modules the app needs that an engine kit can link in: on
    /// Windows, the script hosts its program runs on, which nothing beside
    /// `lumen.dll` could load. A kit links the ones its record carries and
    /// leaves the rest to the files staged beside the engine.
    pub(crate) modules: &'a DependenciesCfg,
    /// What decides the capabilities.
    pub(crate) choice: &'a CapabilityChoice<'a>,
}

/// The engine a package ended up with.
#[derive(Debug)]
pub(crate) enum Engine {
    /// Relinked for the app.
    Relinked {
        /// The capabilities it carries, in the kit's order.
        linked: Vec<String>,
        /// The capabilities left out, in the kit's order.
        left_out: Vec<String>,
        /// What the app's artifact records about the ones left out.
        unlinked: Vec<UnlinkedCapability>,
    },
    /// The toolchain's engine, whole, for the reason given.
    Full {
        /// Why no relink happened.
        why: String,
    },
}

impl Engine {
    /// What the app's artifact records about the capabilities its engine was
    /// linked without.
    pub(crate) fn unlinked(&self) -> Vec<UnlinkedCapability> {
        match self {
            Engine::Relinked { unlinked, .. } => unlinked.clone(),
            Engine::Full { .. } => Vec::new(),
        }
    }

    /// The part of the package summary that describes the engine.
    pub(crate) fn summary(&self) -> String {
        match self {
            Engine::Relinked {
                linked, left_out, ..
            } => format!(
                ", engine linked for the app with {} ({}) and without {} ({})",
                count(linked.len()),
                list(linked),
                count(left_out.len()),
                list(left_out)
            ),
            Engine::Full { .. } => ", the full engine".to_string(),
        }
    }
}

fn count(n: usize) -> String {
    format!("{n} capabilit{}", if n == 1 { "y" } else { "ies" })
}

fn list(names: &[String]) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

/// Why the step could not relink: either the package carries the full engine
/// instead, or the package itself cannot be made.
enum Stop {
    /// The full engine travels, and the reason is said once.
    Fallback(String),
    /// The package fails with this message.
    Fail(String),
}

impl From<std::io::Error> for Stop {
    fn from(e: std::io::Error) -> Self {
        Stop::Fail(e.to_string())
    }
}

/// Put the package's engine at `job.out`: relinked for the app when an engine
/// kit for this toolchain can be replayed here, the toolchain's own otherwise.
pub(crate) fn engine_for_app(job: &EngineJob<'_>) -> Result<Engine, String> {
    match relink(job) {
        Ok(engine) => Ok(engine),
        Err(Stop::Fail(e)) => Err(e),
        Err(Stop::Fallback(why)) => {
            let engine = without_kit(job.choice, why)?;
            std::fs::copy(job.full, job.out).map_err(|e| {
                format!("copy {} -> {}: {e}", job.full.display(), job.out.display())
            })?;
            Ok(engine)
        }
    }
}

/// The answer for a package that carries the toolchain's engine whole, for
/// the reason `why`: refused when `[capabilities]` turns anything off, since
/// nothing can be left out of that engine and the table is never ignored.
pub(crate) fn without_kit(choice: &CapabilityChoice<'_>, why: String) -> Result<Engine, String> {
    check_names(choice)?;
    if let Some(name) = choice.turns_any_off() {
        return Err(format!(
            "[capabilities] leaves {name} out, and this package carries the full engine: \
             {why}. Remove the entry to package the full engine, or package where the \
             engine kit can be replayed."
        ));
    }
    Ok(Engine::Full { why })
}

/// A `[capabilities]` name nothing registers is a misspelling, whichever
/// engine ships. With no kit to ask, this `lumenc`'s own registry, which
/// links every capability, answers.
fn check_names(choice: &CapabilityChoice<'_>) -> Result<(), String> {
    let registered: Vec<KitCapability> = lumen_capability::registered()
        .iter()
        .map(KitCapability::from)
        .collect();
    if registered.is_empty() {
        return Ok(());
    }
    lumen_modules::link_kit::select_capabilities(
        &registered,
        choice.sources,
        choice.config,
        choice.requested,
        choice.opaque,
    )
    .map(|_| ())
}

fn relink(job: &EngineJob<'_>) -> Result<Engine, Stop> {
    if job.target != Target::host() {
        return Err(Stop::Fallback(format!(
            "an engine for {} is relinked on a {} machine, with its linker",
            job.target.name(),
            job.target.name()
        )));
    }
    let windows = job.target.rust_triple().contains("-windows-");
    let full = std::fs::read(job.full)?;
    let toolchain_id = build_id_in(&full);
    let named = std::env::var_os(KitKind::SharedEngine.dir_env()).is_some_and(|v| !v.is_empty());
    if !named {
        // A kit is fetched from the release this toolchain came from, and
        // only a toolchain that is that release's build can replay it: a
        // download that cannot match is not worth making.
        let published = release::resolve().map_err(|e| Stop::Fallback(e.to_string()))?;
        published_kit_fits(
            &published,
            release::current(),
            release::built_release().as_ref(),
            windows,
        )
        .map_err(Stop::Fallback)?;
    }
    let (kit, manifest) = kit::open(KitKind::SharedEngine, job.target, job.lib_dir)
        .map_err(|e| Stop::Fallback(format!("no engine kit: {e}")))?;
    check_matches(&manifest, toolchain_id.as_deref(), windows).map_err(Stop::Fallback)?;

    let selected = job
        .choice
        .select(&manifest.capabilities)
        .map_err(Stop::Fail)?;
    let left_out: Vec<String> = manifest
        .capabilities
        .iter()
        .filter(|c| !selected.iter().any(|s| s.name == c.name))
        .map(|c| c.name.clone())
        .collect();
    let registers: Vec<String> = manifest
        .capabilities
        .iter()
        .map(|c| c.register_symbol.clone())
        .collect();

    let exports = job.out.with_extension("exports");
    let keep = if windows {
        let recorded = recorded_export_list(&kit, &manifest)?;
        let dropped = entries_left_out(
            &manifest.capabilities,
            &manifest.modules,
            &selected,
            job.modules,
        );
        std::fs::write(
            &exports,
            filter_def(&std::fs::read_to_string(recorded)?, &dropped),
        )?;
        Vec::new()
    } else {
        let mut consumers = Vec::with_capacity(job.consumers.len());
        for file in job.consumers {
            consumers.push(
                std::fs::read(file)
                    .map_err(|e| Stop::Fallback(format!("cannot read {}: {e}", file.display())))?,
            );
        }
        let mut keep = keep_list(&full, &consumers, &registers).map_err(Stop::Fallback)?;
        // Each selected capability's register symbol stays exported, so the
        // engine says which capabilities it carries to anyone who reads its
        // symbol table, and the export check below proves each one linked.
        keep.extend(selected.iter().map(|c| c.register_symbol.clone()));
        let macho = matches!(manifest.driver.flavor.as_str(), "darwin");
        std::fs::write(&exports, export_list(&keep, macho))?;
        keep
    };

    let library = Library {
        exports: Some(&exports),
        keep: &keep,
        unforced_modules_stay: true,
    };
    let linked_in = DependenciesCfg(
        job.modules
            .0
            .iter()
            .filter(|dep| manifest.modules.iter().any(|m| m.name == dep.name))
            .cloned()
            .collect(),
    );
    let linked = kit::plan(
        &kit, &manifest, &linked_in, &selected, &library, job.out, job.out,
    )
    .and_then(|mut plan| {
        kit::link(&plan)?;
        if !windows {
            drop_unused_system_libraries(&mut plan)?;
        }
        kit::finish(&plan, &[])
    });
    let _ = std::fs::remove_file(&exports);
    if let Err(e) = linked {
        let _ = std::fs::remove_file(job.out);
        // The linker's first few words are what tell a missing system
        // library from a missing compiler; the rest is noise in a notice.
        let said: Vec<&str> = e
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(4)
            .collect();
        return Err(Stop::Fallback(format!(
            "the engine kit's link did not complete: {}",
            said.join(" ")
        )));
    }
    if !windows {
        check_exports(job.out, &keep).map_err(|e| {
            let _ = std::fs::remove_file(job.out);
            Stop::Fallback(e)
        })?;
    }

    Ok(Engine::Relinked {
        linked: selected.iter().map(|c| c.name.clone()).collect(),
        left_out,
        unlinked: kit::unlinked(&manifest.capabilities, &selected),
    })
}

/// Whether a kit downloaded from `published` can be the link of this
/// toolchain's engine. `current` is this `lumenc`'s version number, `built` the
/// release the workflow that built it named (`None` for a cargo build).
///
/// A toolchain whose number is not the release's is never its build. On Linux
/// and macOS a matching number is enough to make the download worth it,
/// because [`check_matches`] then compares the engine build ids. `lumen.dll`
/// carries no build id and the release stands in for one, so on Windows only a
/// toolchain built for that release passes. A cargo build shares its number
/// with the release its branch was cut from but not its code, and that
/// release's kit would link the release's script hosts into the package under
/// a program compiled against this build's.
fn published_kit_fits(
    published: &release::Release,
    current: &str,
    built: Option<&release::Release>,
    windows: bool,
) -> Result<(), String> {
    let dir_env = KitKind::SharedEngine.dir_env();
    if !published.is_build_of(current) {
        return Err(format!(
            "this lumenc is {current}, not {published}, so no published engine kit matches \
             it; point {dir_env} at a kit recorded from this build"
        ));
    }
    if windows && built != Some(published) {
        return Err(format!(
            "this lumenc was not built for {published}, and lumen.dll records no build id to \
             match a published engine kit against; point {dir_env} at a kit recorded from \
             this build"
        ));
    }
    Ok(())
}

/// Link again without the system libraries the engine names but calls nothing
/// in.
///
/// The recorded line asks for every system library the full engine uses, and
/// leaving a capability out does not take its requests off the line. Under
/// `--as-needed` LLD keeps a library only when a live section calls into it,
/// but GNU ld, which is the `cc` default a replay runs, decides before it
/// collects the dead sections, so a library only a left-out capability called
/// stays in the engine's `DT_NEEDED`. The app then loads it at every start,
/// and does not start on a machine that lacks it. A library counts as unused
/// when it is needed by name and defines none of the engine's undefined
/// symbols; one the driver cannot locate, or that is not a shared ELF library,
/// stays.
fn drop_unused_system_libraries(plan: &mut kit::Plan) -> Result<(), String> {
    let engine = std::fs::read(plan.output())
        .map_err(|e| format!("read {}: {e}", plan.output().display()))?;
    let Some(needed) = elf_needed(&engine) else {
        return Ok(());
    };
    let undefined = symbols(&engine)?.undefined;
    let unused: Vec<String> = plan
        .system_libraries()
        .into_iter()
        .filter(|name| {
            let Some(library) = plan
                .shared_library(name)
                .and_then(|path| std::fs::read(path).ok())
            else {
                return false;
            };
            let Some(soname) = elf_soname(&library) else {
                return false;
            };
            needed.contains(&soname)
                && symbols(&library).is_ok_and(|defined| defined.defined.is_disjoint(&undefined))
        })
        .collect();
    if unused.is_empty() {
        return Ok(());
    }
    plan.drop_system_libraries(&unused);
    kit::link(plan)
}

/// The `DT_NEEDED` names of a 64-bit ELF file; `None` for anything else.
fn elf_needed(bytes: &[u8]) -> Option<BTreeSet<String>> {
    Some(
        elf_dynamic_strings(bytes, object::elf::DT_NEEDED)?
            .into_iter()
            .collect(),
    )
}

/// The `DT_SONAME` of a 64-bit ELF shared library.
fn elf_soname(bytes: &[u8]) -> Option<String> {
    elf_dynamic_strings(bytes, object::elf::DT_SONAME)?
        .into_iter()
        .next()
}

/// The string values of every `tag` entry in an ELF file's dynamic table.
fn elf_dynamic_strings(bytes: &[u8], tag: object::elf::DynamicTag) -> Option<Vec<String>> {
    let file = object::read::elf::ElfFile64::<object::Endianness>::parse(bytes).ok()?;
    let table = file.elf_dynamic_table().ok()?;
    Some(
        table
            .iter()
            .filter(|d| d.tag == tag)
            .filter_map(|d| table.string(d).ok())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect(),
    )
}

/// Whether the kit is the link of the engine this toolchain ships. On Linux
/// and macOS the engine build id says so exactly, and it is what every runtime
/// module beside the engine was compiled against. `lumen.dll` carries none,
/// so on Windows the release the kit was written by stands in for it.
fn check_matches(
    manifest: &Manifest,
    toolchain: Option<&str>,
    windows: bool,
) -> Result<(), String> {
    if windows {
        if manifest.lumen_version != release::current() {
            return Err(format!(
                "the engine kit is from Lumen {} and this toolchain is {}",
                manifest.lumen_version,
                release::current()
            ));
        }
        return Ok(());
    }
    match (manifest.build_id.as_deref(), toolchain) {
        (Some(kit), Some(engine)) if kit == engine => Ok(()),
        (kit, engine) => Err(format!(
            "the engine kit records {} and the toolchain's engine is {}",
            kit.unwrap_or("no engine build"),
            engine.unwrap_or("no engine build")
        )),
    }
}

/// The export list the kit recorded, which on Windows is the C ABI the
/// relinked library still exports.
fn recorded_export_list(kit: &Path, manifest: &Manifest) -> Result<PathBuf, Stop> {
    manifest
        .args
        .iter()
        .find_map(|arg| match arg {
            LinkArg::ExportList { path, .. } => Some(kit.join("stage").join(path)),
            _ => None,
        })
        .ok_or_else(|| Stop::Fallback("the engine kit records no export list".to_string()))
}

/// The register entries a replay leaves out of a recorded export list.
///
/// The recorded list names the register entry of everything the recorded
/// line linked: each of the kit's `capabilities` and `offered` modules. A
/// capability the app goes without, and a module it does not run on, is not
/// on the replayed line, so its entry leaves the list with it: an export
/// nothing defines fails the link. `selected` are the capabilities the app
/// keeps, `modules` the ones it runs on.
fn entries_left_out<'k>(
    capabilities: &'k [KitCapability],
    offered: &'k [KitModule],
    selected: &[&KitCapability],
    modules: &DependenciesCfg,
) -> Vec<&'k str> {
    let capabilities = capabilities
        .iter()
        .filter(|c| !selected.iter().any(|s| s.name == c.name))
        .map(|c| c.register_symbol.as_str());
    let unused_modules = offered
        .iter()
        .filter(|m| !modules.0.iter().any(|dep| dep.name == m.name))
        .map(|m| m.register_symbol.as_str());
    capabilities.chain(unused_modules).collect()
}

/// A module-definition file without the exports named in `dropped`: the
/// register symbols of the capabilities left out, which would otherwise pull
/// every one of them back in.
pub(crate) fn filter_def(def: &str, dropped: &[&str]) -> String {
    let mut out = String::with_capacity(def.len());
    for line in def.lines() {
        let name = line.split_whitespace().next().unwrap_or_default();
        if dropped.contains(&name) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The names a relinked engine keeps: every symbol the consumers leave
/// undefined that the engine defines, plus the engine's own entry points
/// (`lumen_*`, among them `lumen_engine_build_id`) and the Rust runtime's
/// (`rust_*`, `__rust*`). `registers` are left out whatever matches them: a
/// capability is in or out by its selection, never by a pattern. So is the
/// crate metadata's marker symbol, which nothing outside a compiler reads.
pub(crate) fn keep_list(
    engine: &[u8],
    consumers: &[Vec<u8>],
    registers: &[String],
) -> Result<Vec<String>, String> {
    let engine = symbols(engine).map_err(|e| format!("the toolchain's engine: {e}"))?;
    let mut needed = BTreeSet::new();
    for consumer in consumers {
        let symbols = symbols(consumer)?;
        needed.extend(symbols.undefined);
    }
    Ok(engine
        .defined
        .into_iter()
        .filter(|name| {
            needed.contains(name)
                || name.starts_with("lumen_")
                || name.starts_with("rust_")
                || name.starts_with("__rust")
        })
        .filter(|name| !registers.contains(name))
        // The crate metadata's marker, defined in the metadata object an
        // engine kit leaves off the line.
        .filter(|name| !name.starts_with("rust_metadata_"))
        .collect())
}

/// One library's dynamic symbols, split by whether it defines them. A Mach-O
/// name loses the leading underscore C symbols carry there, so the two
/// formats compare as the same names.
#[derive(Debug, Default)]
pub(crate) struct Symbols {
    /// What it exports.
    pub(crate) defined: BTreeSet<String>,
    /// What it expects another library to export.
    pub(crate) undefined: BTreeSet<String>,
}

/// Read a shared library's dynamic symbols: the dynamic symbol table of an
/// ELF file, the external symbols of a Mach-O one.
pub(crate) fn symbols(bytes: &[u8]) -> Result<Symbols, String> {
    let file = object::File::parse(bytes).map_err(|e| format!("not a library: {e}"))?;
    let macho = file.format() == BinaryFormat::MachO;
    let mut out = Symbols::default();
    let mut add = |symbol: object::Symbol<'_, '_>| {
        let Ok(name) = symbol.name() else {
            return;
        };
        let name = if macho {
            name.strip_prefix('_').unwrap_or(name)
        } else {
            name
        };
        if name.is_empty() {
            return;
        }
        if symbol.is_undefined() {
            if symbol.is_global() {
                out.undefined.insert(name.to_string());
            }
        } else if symbol.is_global() {
            out.defined.insert(name.to_string());
        }
    };
    match file.format() {
        BinaryFormat::Elf => file.dynamic_symbols().for_each(&mut add),
        BinaryFormat::MachO => file.symbols().for_each(&mut add),
        other => return Err(format!("a {other:?} library has no symbols to keep here")),
    }
    Ok(out)
}

/// The export list a relinked engine is given: a version script for the GNU
/// linkers, an exported-symbols list for ld64.
pub(crate) fn export_list(keep: &[String], macho: bool) -> String {
    let mut out = String::new();
    if macho {
        for name in keep {
            out.push('_');
            out.push_str(name);
            out.push('\n');
        }
        return out;
    }
    out.push_str("{\n  global:\n");
    for name in keep {
        out.push_str("    ");
        out.push_str(name);
        out.push_str(";\n");
    }
    out.push_str("  local:\n    *;\n};\n");
    out
}

/// Check the relinked engine exports every name the files beside it need. A
/// name the link could not find would otherwise surface as a library that
/// fails to load on someone else's machine.
fn check_exports(engine: &Path, keep: &[String]) -> Result<(), String> {
    let bytes = std::fs::read(engine).map_err(|e| format!("read {}: {e}", engine.display()))?;
    let exported = symbols(&bytes)?.defined;
    let missing: Vec<&str> = keep
        .iter()
        .filter(|name| !exported.contains(*name))
        .map(String::as_str)
        .take(3)
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "the relinked engine does not export {}",
        missing.join(", ")
    ))
}

/// The engine build id in a library or object image: the string
/// `lumen_engine_build_id` returns, `lumen-engine <version> <source>
/// rustc:<16 hex digits>`. The constant may sit against other string data
/// with nothing between, so the id ends where its shape does rather than at
/// a terminator.
pub(crate) fn build_id_in(bytes: &[u8]) -> Option<String> {
    const HEAD: &[u8] = b"lumen-engine ";
    let mut from = 0;
    while let Some(at) = find(&bytes[from..], HEAD) {
        let start = from + at;
        if let Some(id) = parse_build_id(&bytes[start..]) {
            return Some(id);
        }
        from = start + 1;
    }
    None
}

/// The build id at the start of `bytes`, when one is there.
fn parse_build_id(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(&bytes[..bytes.len().min(512)])
        .or_else(|e| std::str::from_utf8(&bytes[..e.valid_up_to()]))
        .ok()?;
    let mut fields = text.splitn(4, ' ');
    let (head, version, source, rest) = (
        fields.next()?,
        fields.next()?,
        fields.next()?,
        fields.next()?,
    );
    let hash = rest.strip_prefix("rustc:")?.get(..16)?;
    let printable = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_graphic());
    if head != "lumen-engine"
        || !printable(version)
        || !printable(source)
        || !hash.chars().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    Some(format!("{head} {version} {source} rustc:{hash}"))
}

/// The first position of `needle` in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut at = 0;
    while let Some(i) = haystack[at..].iter().position(|b| *b == first) {
        let start = at + i;
        if haystack[start..].starts_with(needle) {
            return Some(start);
        }
        at = start + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use object::write::elf::{FileHeader, SectionHeader, Sym, Writer};
    use object::write::{Object as WriteObject, StandardSection, Symbol, SymbolSection};
    use object::{Architecture, Endianness, SymbolFlags, SymbolKind, SymbolScope, elf};

    use super::*;

    /// A shared ELF library with only a dynamic symbol table: `defined` are
    /// exported from its one section, `undefined` are left for another
    /// library. Enough of a file for the dynamic symbol reader, which is all
    /// the keep list reads.
    fn elf_library(defined: &[&str], undefined: &[&str]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut w = Writer::new(Endianness::Little, true, &mut bytes);
        let names: Vec<_> = defined
            .iter()
            .chain(undefined)
            .map(|n| w.add_dynamic_string(n.as_bytes()))
            .collect();
        let text_name = w.add_section_name(b".text");
        w.reserve_file_header();
        w.reserve_null_section_index();
        let text = w.reserve_section_index();
        w.reserve_dynsym_section_index();
        w.reserve_dynstr_section_index();
        w.reserve_shstrtab_section_index();
        w.reserve_null_dynamic_symbol_index();
        for _ in &names {
            w.reserve_dynamic_symbol_index();
        }
        let text_offset = w.reserve(16, 16);
        w.reserve_dynsym();
        w.reserve_dynstr().expect("dynstr");
        w.reserve_shstrtab().expect("shstrtab");
        w.reserve_section_headers();

        w.write_file_header(&FileHeader {
            os_abi: elf::ELFOSABI_NONE,
            abi_version: 0,
            e_type: elf::ET_DYN,
            e_machine: elf::EM_X86_64,
            e_entry: 0,
            e_flags: Default::default(),
        })
        .expect("header");
        w.write_align(16);
        w.write(&[0xC3; 16]);
        w.write_null_dynamic_symbol();
        for (i, name) in names.iter().enumerate() {
            let st_name = w.dynamic_string_offset(Some(*name));
            w.write_dynamic_symbol(&Sym {
                section: (i < defined.len()).then_some(text.0),
                st_name,
                st_info: elf::SymbolInfo::new(elf::STB_GLOBAL, elf::STT_FUNC),
                st_other: elf::STV_DEFAULT.into(),
                st_shndx: elf::SHN_UNDEF,
                st_value: 0,
                st_size: 0,
            });
        }
        w.write_dynstr();
        w.write_shstrtab();
        w.write_null_section_header();
        let sh_name = w.section_name_offset(Some(text_name));
        w.write_section_header(&SectionHeader {
            sh_name,
            sh_type: elf::SHT_PROGBITS,
            sh_flags: elf::SHF_ALLOC | elf::SHF_EXECINSTR,
            sh_addr: 0,
            sh_offset: text_offset,
            sh_size: 16,
            sh_link: 0,
            sh_info: 0,
            sh_addralign: 16,
            sh_entsize: 0,
        });
        w.write_dynsym_section_header(0, 1);
        w.write_dynstr_section_header(0);
        w.write_shstrtab_section_header();
        bytes
    }

    /// A Mach-O object with the same split: external symbols defined in its
    /// text section, and undefined external ones. The writer adds the leading
    /// underscore a C symbol carries there, which the reader takes off.
    fn macho_image(defined: &[&str], undefined: &[&str]) -> Vec<u8> {
        let mut obj = WriteObject::new(
            object::BinaryFormat::MachO,
            Architecture::Aarch64,
            Endianness::Little,
        );
        let text = obj.section_id(StandardSection::Text);
        for name in defined {
            let offset = obj.append_section_data(text, &[0xC0, 0x03, 0x5F, 0xD6], 4);
            obj.add_symbol(Symbol {
                name: name.as_bytes().to_vec(),
                value: offset,
                size: 4,
                kind: SymbolKind::Text,
                scope: SymbolScope::Dynamic,
                weak: false,
                section: SymbolSection::Section(text),
                flags: SymbolFlags::None,
            });
        }
        for name in undefined {
            obj.add_symbol(Symbol {
                name: name.as_bytes().to_vec(),
                value: 0,
                size: 0,
                kind: SymbolKind::Text,
                scope: SymbolScope::Dynamic,
                weak: false,
                section: SymbolSection::Undefined,
                flags: SymbolFlags::None,
            });
        }
        obj.write().expect("the object writes")
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    /// The whole keep rule on ELF: what the consumers need and the engine
    /// has, plus the engine's own entry points, never a register symbol and
    /// never a name the engine does not define.
    #[test]
    fn the_keep_list_of_an_elf_engine_is_what_its_consumers_resolve_against_it() {
        let engine = elf_library(
            &[
                "_ZN13lumen_runtime3run7run_app17h0123456789abcdefE",
                "_ZN4core3fmt5write17h0123456789abcdefE",
                "_ZN9unused_by_anybody17h0123456789abcdefE",
                "lumen_engine_build_id",
                "lumen_capability_register_os_tray",
                "__rust_alloc",
                "rust_begin_unwind",
                "rust_metadata_lumen_engine_0123456789abcdef",
            ],
            &["malloc"],
        );
        let liblumen = elf_library(
            &["lumen_app_new"],
            &[
                "_ZN13lumen_runtime3run7run_app17h0123456789abcdefE",
                "malloc",
            ],
        );
        let module = elf_library(
            &[],
            &["_ZN4core3fmt5write17h0123456789abcdefE", "__rust_alloc"],
        );
        let keep = keep_list(
            &engine,
            &[liblumen, module],
            &strings(&["lumen_capability_register_os_tray"]),
        )
        .expect("both parse");
        assert_eq!(
            keep,
            strings(&[
                "_ZN13lumen_runtime3run7run_app17h0123456789abcdefE",
                "_ZN4core3fmt5write17h0123456789abcdefE",
                "__rust_alloc",
                "lumen_engine_build_id",
                "rust_begin_unwind",
            ])
        );
    }

    /// The same rule on Mach-O, where every C symbol carries an underscore
    /// the keep list does not.
    #[test]
    fn the_keep_list_of_a_mach_o_engine_drops_the_leading_underscore() {
        let engine = macho_image(
            &[
                "lumen_engine_build_id",
                "lumen_capability_register_mcp",
                "needed_by_liblumen",
                "needed_by_nobody",
            ],
            &[],
        );
        let liblumen = macho_image(&["lumen_app_run"], &["needed_by_liblumen", "dlopen"]);
        let symbols = symbols(&liblumen).expect("parses");
        assert!(symbols.defined.contains("lumen_app_run"), "{symbols:?}");
        assert!(symbols.undefined.contains("dlopen"), "{symbols:?}");

        let keep = keep_list(
            &engine,
            &[liblumen],
            &strings(&["lumen_capability_register_mcp"]),
        )
        .expect("both parse");
        assert_eq!(
            keep,
            strings(&["lumen_engine_build_id", "needed_by_liblumen"])
        );
    }

    #[test]
    fn a_file_that_is_no_library_has_no_keep_list() {
        let error = keep_list(b"not a library", &[], &[]).expect_err("nothing to read");
        assert!(error.contains("engine"), "{error}");
    }

    #[test]
    fn the_export_list_is_written_in_each_linker_s_format() {
        let keep = strings(&["lumen_engine_build_id", "_ZN1a1bE"]);
        assert_eq!(
            export_list(&keep, false),
            "{\n  global:\n    lumen_engine_build_id;\n    _ZN1a1bE;\n  local:\n    *;\n};\n"
        );
        assert_eq!(
            export_list(&keep, true),
            "_lumen_engine_build_id\n__ZN1a1bE\n"
        );
    }

    #[test]
    fn a_replay_drops_the_entries_of_what_the_app_does_without() {
        use lumen_modules::link_kit::KitSelect;
        use lumen_modules::{DepCfg, ModuleSource};

        let capability = |name: &str| KitCapability {
            name: name.to_string(),
            register_symbol: lumen_capability::register_symbol(name),
            select: KitSelect::Always,
        };
        let capabilities = [capability("os-tray"), capability("mcp")];
        let offered = [
            KitModule::new("lumen-candela"),
            KitModule::new("lumen-candela-dev"),
            KitModule::new("lumen-lua"),
        ];
        let runs_on = DependenciesCfg(vec![DepCfg {
            name: "lumen-lua".to_string(),
            source: ModuleSource::Bundled,
            config: toml::Table::new(),
        }]);

        assert_eq!(
            entries_left_out(&capabilities, &offered, &[&capabilities[1]], &runs_on),
            [
                lumen_capability::register_symbol("os-tray").as_str(),
                "lumen_module_register_lumen_candela",
                "lumen_module_register_lumen_candela_dev",
            ],
            "the module the app runs on and the capability it keeps stay exported"
        );
    }

    #[test]
    fn a_module_definition_file_loses_the_register_symbols_left_out() {
        let def = "LIBRARY\nEXPORTS\n    lumen_app_new\n    lumen_capability_register_os_tray\n    \
                   lumen_capability_register_mcp\n";
        assert_eq!(
            filter_def(def, &["lumen_capability_register_os_tray"]),
            "LIBRARY\nEXPORTS\n    lumen_app_new\n    lumen_capability_register_mcp\n"
        );
    }

    /// The machine's `cc`, except that it finds a library only in `dir`.
    #[cfg(target_os = "linux")]
    fn driver_finding_in(dir: &Path) -> PathBuf {
        let driver = dir.join("cc");
        let dir = dir.display();
        std::fs::write(
            &driver,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in -print-file-name=*)\n\
                 \x20 f=\"${{1#-print-file-name=}}\"\n\
                 \x20 if [ -f \"{dir}/$f\" ]; then echo \"{dir}/$f\"; else echo \"$f\"; fi\n\
                 \x20 exit 0;;\n\
                 esac\n\
                 exec cc \"$@\"\n"
            ),
        )
        .expect("write the driver");
        crate::package::cli::set_executable(&driver).expect("make the driver executable");
        driver
    }

    #[cfg(target_os = "linux")]
    fn cc(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("cc")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("run cc");
        assert!(
            output.status.success(),
            "cc {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The whole drop on a real link: a library the engine needs but calls
    /// nothing in leaves the line and the engine's `DT_NEEDED`; the one it
    /// calls into, a linker script that is no ELF library, and one the driver
    /// does not find, stay.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_system_library_the_engine_calls_nothing_in_is_linked_away() {
        let dir = std::env::temp_dir().join(format!("lumen-drop-libs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        std::fs::write(dir.join("unused.c"), "int unused_fn(void) { return 1; }\n").expect("write");
        std::fs::write(dir.join("used.c"), "int used_fn(void) { return 2; }\n").expect("write");
        std::fs::write(
            dir.join("engine.c"),
            "int used_fn(void);\nint engine_entry(void) { return used_fn(); }\n",
        )
        .expect("write");
        // How glibc ships `libc.so`: a text file the linker reads as a script.
        std::fs::write(dir.join("libscript.so"), "INPUT(-lused)\n").expect("write");
        for lib in ["unused", "used"] {
            cc(
                &dir,
                &[
                    "-shared",
                    "-fPIC",
                    &format!("-Wl,-soname,lib{lib}.so"),
                    "-o",
                    &format!("lib{lib}.so"),
                    &format!("{lib}.c"),
                ],
            );
        }
        cc(&dir, &["-c", "-fPIC", "-o", "engine.o", "engine.c"]);

        let exe = dir.join("libengine.so");
        let args = [
            "-shared".to_string(),
            "-o".to_string(),
            exe.display().to_string(),
            dir.join("engine.o").display().to_string(),
            format!("-L{}", dir.display()),
            "-Wl,--no-as-needed".to_string(),
            "-lunused".to_string(),
            "-lused".to_string(),
            "-lscript".to_string(),
            "-lunused".to_string(),
            "-lc".to_string(),
        ]
        .map(std::ffi::OsString::from)
        .to_vec();
        let mut plan = kit::Plan::of_line(driver_finding_in(&dir), args, exe.clone());
        kit::link(&plan).expect("the first link");
        let needed = |path: &Path| elf_needed(&std::fs::read(path).expect("read")).expect("ELF");
        assert!(needed(&exe).contains("libunused.so"), "{:?}", needed(&exe));

        drop_unused_system_libraries(&mut plan).expect("the relink");
        assert_eq!(plan.system_libraries(), ["used", "script", "c"]);
        let after = needed(&exe);
        assert!(!after.contains("libunused.so"), "{after:?}");
        assert!(after.contains("libused.so"), "{after:?}");
        assert_eq!(
            elf_soname(&std::fs::read(dir.join("libused.so")).expect("read")).as_deref(),
            Some("libused.so")
        );

        // Nothing left to drop links nothing again.
        let before = std::fs::metadata(&exe)
            .and_then(|m| m.modified())
            .expect("mtime");
        drop_unused_system_libraries(&mut plan).expect("nothing to drop");
        assert_eq!(
            std::fs::metadata(&exe)
                .and_then(|m| m.modified())
                .expect("mtime"),
            before
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An engine that is no ELF file has no `DT_NEEDED` to trim, and one that
    /// is not there is an error rather than a silent keep.
    #[test]
    fn only_an_elf_engine_on_disk_is_trimmed() {
        let exe = std::env::temp_dir().join(format!("lumen-drop-libs-text-{}", std::process::id()));
        std::fs::write(&exe, b"not an engine").expect("write");
        let args = vec![std::ffi::OsString::from("-lz")];
        let mut plan = kit::Plan::of_line(PathBuf::from("cc"), args, exe.clone());
        drop_unused_system_libraries(&mut plan).expect("nothing to trim");
        assert_eq!(plan.system_libraries(), ["z"]);
        assert_eq!(elf_soname(b"not an engine"), None);

        let _ = std::fs::remove_file(&exe);
        let error = drop_unused_system_libraries(&mut plan).expect_err("no engine");
        assert!(error.contains("read "), "{error}");
    }

    #[test]
    fn the_build_id_is_read_out_of_an_image_by_its_shape() {
        let id = "lumen-engine 0.0.9 git:v0.0.9 rustc:0123456789abcdef";
        let mut image = b"\x00\x01lumen-engine is a word\x00".to_vec();
        image.extend_from_slice(id.as_bytes());
        image.extend_from_slice(b"next string with no terminator between");
        assert_eq!(build_id_in(&image).as_deref(), Some(id));
        assert_eq!(build_id_in(b"lumen-engine 0.0.9 nogit rustc:xyz"), None);
        assert_eq!(build_id_in(b"nothing here"), None);
    }

    #[test]
    fn a_cargo_build_takes_no_published_engine_kit_for_windows() {
        let published = release::Release::Version("0.1.0".to_string());
        // A cargo build at the release's number: Linux and macOS go on to
        // compare engine build ids; Windows has none to compare, so it stops.
        assert!(published_kit_fits(&published, "0.1.0", None, false).is_ok());
        let why = published_kit_fits(&published, "0.1.0", None, true)
            .expect_err("a cargo build is not the release's build");
        assert!(why.contains("not built for the v0.1.0 release"), "{why}");
        // The toolchain the release workflow built takes its own kit.
        assert!(published_kit_fits(&published, "0.1.0", Some(&published), true).is_ok());
        // A build for another release, or at another number, takes none.
        let other = release::Release::Version("0.0.12".to_string());
        assert!(published_kit_fits(&published, "0.1.0", Some(&other), true).is_err());
        assert!(published_kit_fits(&published, "0.1.1", None, false).is_err());
        // A nightly toolchain takes the nightly's kit.
        let nightly = release::Release::Nightly;
        assert!(published_kit_fits(&nightly, "0.1.1", Some(&nightly), true).is_ok());
    }
}
