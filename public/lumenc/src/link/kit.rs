//! Linking an app into one executable from a prebuilt link kit.
//!
//! `lumenc package --static` writes a folder holding a single executable: the
//! engine, the launcher, and the runtime modules the app declares, all in one
//! file with nothing beside it to find. Producing that normally means a Rust
//! toolchain and a from-source build. It does not have to: the release
//! published the link line that built the static launcher and every file that
//! link read (see [`lumen_modules::link_kit`]), so the same executable can be
//! produced by replaying that line with the modules the app did not ask for
//! left out.
//!
//! The three steps are [`locate`] (find or fetch the kit for a target),
//! [`plan`] (turn the manifest plus the app's `[dependencies]` into a command),
//! and [`link`] (run it). The line reaches the linker through a response
//! file, as it did when rustc ran it: every object and archive the engine is
//! built from is on it, which is more than a Windows command line holds. What
//! a replay changes about the recorded line is only this:
//!
//! - The output path becomes the app's executable.
//! - Every argument naming a file the kit carries is re-rooted into the kit.
//! - A module the app did not declare loses its objects and the native
//!   libraries only it asked for, so the executable neither carries the code
//!   nor depends on the system libraries behind it.
//! - Each module the app did declare gains one forced symbol. Its rlib is an
//!   archive nothing else references, and its registration entry is what pulls
//!   the object holding the pre-main constructor out of it.
//!
//! The producer already left `symbols.o` off the line, so nothing here has to
//! drop it: keeping it would have linked every module the kit carries, which
//! is the one thing selection cannot survive.
//!
//! The same replay links the engine's shared library from the other kind of
//! kit (see [`crate::link::engine`]). There the line additionally gets its
//! export list replaced, a forced symbol per name the files beside the library
//! resolve, and the section garbage collection a library link leaves off.
//!
//! The app's own compiled artifact reaches the executable the way the target
//! does it: appended past the end on Linux and Windows, and written into a
//! Mach-O section by the link itself on macOS, where a signature covers the
//! whole file and nothing may follow it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use lumen_ir::artifact::UnlinkedCapability;
use lumen_modules::link_kit::{
    ArtifactKind, Driver, DriverKind, KitCapability, LinkArg, Manifest, SCHEMA_VERSION,
    dropped_but_used, select_capabilities,
};
use lumen_runtime::modules::DependenciesCfg;

use crate::package::cli::{
    EVERY_MEMBER, Members, Target, Unpack, append_artifact, component_cache, fetch_release_files,
    first_dir_with, search_dirs, set_executable,
};

/// The manifest at the root of a kit, and the only member [`locate`] insists
/// on: a directory holding it is a kit, and one that does not is not.
const MANIFEST: &str = "manifest.json";

/// Which of the two kits a release publishes per target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KitKind {
    /// The static launcher's link, which `--static` replays into one
    /// executable.
    Static,
    /// The engine's shared library's link, which a folder package replays
    /// into the engine it ships.
    SharedEngine,
}

impl KitKind {
    /// Directory to take the kit from instead of looking one up. What CI and
    /// the packaging tests point at the kit they just built.
    pub(crate) fn dir_env(self) -> &'static str {
        match self {
            KitKind::Static => "LUMEN_LINK_KIT_DIR",
            KitKind::SharedEngine => "LUMEN_ENGINE_KIT_DIR",
        }
    }

    /// The release asset holding this kind of kit for `target`.
    fn archive_name(self, target: Target) -> String {
        match self {
            KitKind::Static => target.linkkit_archive_name(),
            KitKind::SharedEngine => target.enginekit_archive_name(),
        }
    }

    /// The cache directory's component name for this kind of kit.
    fn component(self, target: Target) -> String {
        match self {
            KitKind::Static => format!("linkkit-{}", target.name()),
            KitKind::SharedEngine => format!("enginekit-{}", target.name()),
        }
    }

    /// Whether a manifest's artifact kind is this kind of kit's.
    fn holds(self, artifact: ArtifactKind) -> bool {
        (artifact == ArtifactKind::SharedEngine) == (self == KitKind::SharedEngine)
    }
}

/// What decides which of a kit's capabilities an app's package carries.
pub(crate) struct CapabilityChoice<'a> {
    /// The app's `[capabilities]` table, which settles a capability it names.
    pub(crate) requested: &'a BTreeMap<String, bool>,
    /// The app's sources, read into one haystack.
    pub(crate) sources: &'a str,
    /// The app's parsed `lumen.toml`.
    pub(crate) config: &'a toml::Table,
    /// Whether the app runs code the scan cannot read, so every use rule
    /// answers yes: a C++ or Python program driving the engine.
    pub(crate) opaque: bool,
}

impl CapabilityChoice<'_> {
    /// The capabilities of `kit` this app gets, after warning about any the
    /// app turns off while its sources still call into them.
    pub(crate) fn select<'k>(
        &self,
        kit: &'k [KitCapability],
    ) -> Result<Vec<&'k KitCapability>, String> {
        let selected =
            select_capabilities(kit, self.sources, self.config, self.requested, self.opaque)?;
        for (capability, markers) in dropped_but_used(kit, self.sources, self.requested) {
            eprintln!(
                "lumenc package: warning: [capabilities] leaves {} out, and the app calls {}. \
                 Those calls will do nothing in the package.",
                capability.name,
                markers
                    .iter()
                    .map(|m| format!("`{}`", m.trim_end_matches('(')))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        Ok(selected)
    }

    /// Whether the table turns any capability off, which a package that
    /// cannot leave anything out has to refuse rather than ignore.
    pub(crate) fn turns_any_off(&self) -> Option<&str> {
        self.requested
            .iter()
            .find(|(_, on)| !**on)
            .map(|(name, _)| name.as_str())
    }
}

/// What an app's artifact records about the capabilities its package left
/// out: each one a script can reach by name, with the names it answers to.
/// One with no builtins (a renderer, a dev server) has nothing to record.
pub(crate) fn unlinked(
    kit: &[KitCapability],
    selected: &[&KitCapability],
) -> Vec<UnlinkedCapability> {
    kit.iter()
        .filter(|c| !selected.iter().any(|s| s.name == c.name))
        .filter(|c| !c.markers().is_empty())
        .map(|c| UnlinkedCapability {
            name: c.name.clone(),
            markers: c.markers().to_vec(),
        })
        .collect()
}

/// Link `exe` from the static kit at `kit`, with the modules `deps` declares
/// compiled in, `capabilities` forced in, and `artifact` inside the file.
pub(crate) fn link_app(
    kit: &Path,
    manifest: &Manifest,
    exe: &Path,
    artifact: &[u8],
    deps: &DependenciesCfg,
    capabilities: &[&KitCapability],
) -> Result<Linked, String> {
    // Written before the line is planned, because macOS puts it on the line.
    let scratch = exe.with_extension("lmna-staging");
    std::fs::write(&scratch, artifact).map_err(|e| format!("write {}: {e}", scratch.display()))?;
    let planned = plan(
        kit,
        manifest,
        deps,
        capabilities,
        &Library::default(),
        exe,
        &scratch,
    );
    let result = planned.and_then(|plan| {
        link(&plan)?;
        finish(&plan, artifact)?;
        Ok(Linked {
            modules: plan.modules,
            capabilities: plan.capabilities,
        })
    });
    let _ = std::fs::remove_file(&scratch);
    result
}

/// The kit of `kind` for `target`, located (and fetched when it has to be)
/// and its manifest read and checked.
pub(crate) fn open(
    kind: KitKind,
    target: Target,
    lib_dir: Option<&Path>,
) -> Result<(PathBuf, Manifest), String> {
    let kit = locate(kind, target, lib_dir)?;
    let manifest = read_manifest(&kit, target, kind.dir_env())?;
    if !kind.holds(manifest.artifact.kind) {
        return Err(format!(
            "the kit in {} links {}, and this package needs one that links {}",
            kit.display(),
            describe(manifest.artifact.kind == ArtifactKind::SharedEngine),
            describe(kind == KitKind::SharedEngine),
        ));
    }
    // The static executable reads the artifact linked into it, so a kit whose
    // engine reads another format would build a program that cannot start.
    // An engine kit is held to this build by its build id instead (see
    // `crate::link::engine`).
    if kind == KitKind::Static {
        crate::package::runtime_format::check(
            crate::package::runtime_format::Runtime::LinkKit,
            manifest.artifact_format,
            &kit,
        )?;
    }
    Ok((kit, manifest))
}

fn describe(shared: bool) -> &'static str {
    if shared {
        "the engine's shared library"
    } else {
        "the static launcher"
    }
}

/// The kit of `kind` for `target` on this machine, fetched from the release
/// channel when it is not there yet.
///
/// The kind's directory variable wins outright and is never fetched over: a
/// caller that names a directory has already decided which kit it wants.
/// Otherwise a static kit is looked for where the toolchain files are -
/// `--lib-dir`, the directory holding this `lumenc`, `LUMEN_LIB_DIR` - and
/// then in the cache for the release [`crate::package::release::resolve`]
/// names. An engine kit never ships with the toolchain, so only the cache
/// and the release hold one.
pub(crate) fn locate(
    kind: KitKind,
    target: Target,
    lib_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let env = kind.dir_env();
    if let Some(dir) = std::env::var_os(env).filter(|v| !v.is_empty()) {
        return named_kit(&PathBuf::from(dir), env);
    }

    let wanted = [MANIFEST.to_string()];
    let dirs = match kind {
        KitKind::Static => search_dirs(lib_dir, target == Target::host()),
        KitKind::SharedEngine => Vec::new(),
    };
    if let Some(dir) = first_dir_with(&dirs, &wanted) {
        return Ok(dir);
    }

    let archive = kind.archive_name(target);
    let (version, dir) = component_cache(&kind.component(target)).map_err(|why| {
        format!(
            "no {archive} on this machine, and it could not be fetched: {why}. Point {env} \
             at a kit for {} instead.",
            target.name()
        )
    })?;
    if !dir.join(MANIFEST).is_file() {
        fetch_release_files(
            &version,
            &archive,
            &Members {
                wanted: &wanted,
                optional: &[EVERY_MEMBER.to_string()],
                trees: &[],
                layout: Unpack::Tree,
            },
            &dir,
            &format!(
                "A release older than this lumenc ships no {archive}; build the {} kit \
                 yourself and point {env} at it instead.",
                target.name()
            ),
        )?;
    }
    Ok(dir)
}

/// The kit a caller named outright in `env`, checked for being one at all. A
/// directory handed in by name is used as it is: a caller that says where the
/// kit is has already decided which one it wants, so nothing is fetched over
/// it.
fn named_kit(dir: &Path, env: &str) -> Result<PathBuf, String> {
    if !dir.join(MANIFEST).is_file() {
        return Err(format!(
            "{env} points at {}, which holds no {MANIFEST}, so it is not a link kit",
            dir.display()
        ));
    }
    Ok(dir.to_path_buf())
}

/// Read and check the manifest at the root of `kit`.
///
/// The schema is checked before anything else is read, and the target after
/// it: a kit is one platform's link line, and replaying another platform's
/// would fail deep inside a linker rather than here. `env` is the variable
/// that names a kit by hand, which a refusal offers as the way round it.
fn read_manifest(kit: &Path, target: Target, env: &str) -> Result<Manifest, String> {
    let path = kit.join(MANIFEST);
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let manifest: Manifest =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if manifest.schema != SCHEMA_VERSION {
        return Err(format!(
            "the link kit in {} was written against schema {} and this lumenc reads schema \
             {SCHEMA_VERSION}. A kit and the lumenc that replays it come from one release; \
             use the kit published with this one, or point {env} at a kit recorded from this \
             build.",
            kit.display(),
            manifest.schema
        ));
    }
    if manifest.target != target.name() {
        return Err(format!(
            "the link kit in {} is for {}, and this package is for {}",
            kit.display(),
            manifest.target,
            target.name()
        ));
    }
    Ok(manifest)
}

/// A replay: the program to run, its arguments, and what still has to happen
/// to the file the link writes.
#[derive(Debug)]
pub(crate) struct Plan {
    /// The program the replay runs.
    program: PathBuf,
    /// What goes on the command line itself: the flavor that selects one of
    /// the linkers inside LLD, which it reads before it opens any file.
    lead: Vec<OsString>,
    /// The line, in order. It reaches the program through a response file.
    args: Vec<OsString>,
    /// How that file spells an argument, which is the program's own rule.
    tokens: Tokens,
    /// Which of the two the program is, for a failure that reads differently
    /// depending on whose tools are missing.
    kind: DriverKind,
    /// How the app's artifact reaches the executable.
    artifact: ArtifactKind,
    /// The executable being written.
    exe: PathBuf,
    /// The modules linked in, in declaration order.
    modules: Vec<String>,
    /// The capabilities linked in, in the kit's order.
    capabilities: Vec<String>,
    /// The system libraries the line asks for (`-l<name>`), by name, with
    /// where each request sits in `args`.
    system_libraries: Vec<(usize, String)>,
}

impl Plan {
    /// The file the link writes.
    pub(crate) fn output(&self) -> &Path {
        &self.exe
    }

    /// The names of the system libraries the line asks for, each once.
    pub(crate) fn system_libraries(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for (_, name) in &self.system_libraries {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names
    }

    /// Where the C compiler driver finds the shared library `-l<name>` names
    /// on its default search path. `None` from any other program, and when
    /// the driver does not find one.
    pub(crate) fn shared_library(&self, name: &str) -> Option<PathBuf> {
        if self.kind != DriverKind::Cc {
            return None;
        }
        let file = format!("lib{name}.so");
        let output = Command::new(&self.program)
            .arg(format!("-print-file-name={file}"))
            .output()
            .ok()?;
        let path = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
        // A driver that finds nothing prints the name back unchanged.
        (output.status.success() && path.is_absolute() && path.is_file()).then_some(path)
    }

    /// Take every request for the named system libraries off the line.
    pub(crate) fn drop_system_libraries(&mut self, names: &[String]) {
        let dropped: Vec<usize> = self
            .system_libraries
            .iter()
            .filter(|(_, name)| names.contains(name))
            .map(|(at, _)| *at)
            .collect();
        let mut at = 0;
        self.args.retain(|_| {
            let keep = !dropped.contains(&at);
            at += 1;
            keep
        });
        let mut kept = Vec::with_capacity(self.system_libraries.len());
        for (at, name) in self.system_libraries.drain(..) {
            if !names.contains(&name) {
                let before = dropped.iter().filter(|d| **d < at).count();
                kept.push((at - before, name));
            }
        }
        self.system_libraries = kept;
    }
}

#[cfg(test)]
impl Plan {
    /// A plan with no kit behind it: `program` runs over `args` and writes
    /// `exe`, and every `-l<name>` in `args` is a system library request.
    pub(crate) fn of_line(program: PathBuf, args: Vec<OsString>, exe: PathBuf) -> Plan {
        let system_libraries = args
            .iter()
            .enumerate()
            .filter_map(|(at, arg)| Some((at, arg.to_str()?.strip_prefix("-l")?.to_string())))
            .collect();
        Plan {
            program,
            lead: Vec::new(),
            args,
            tokens: Tokens::Gnu,
            kind: DriverKind::Cc,
            artifact: ArtifactKind::Append,
            exe,
            modules: Vec::new(),
            capabilities: Vec::new(),
            system_libraries,
        }
    }
}

/// What a static link put into the executable, for the summary.
pub(crate) struct Linked {
    /// The declared modules, in declaration order.
    pub modules: Vec<String>,
    /// The capabilities selected for the app, in the kit's order.
    pub capabilities: Vec<String>,
}

/// What a replay of a shared library changes beyond which modules and
/// capabilities it carries. An executable's replay changes none of it.
#[derive(Debug, Default)]
pub(crate) struct Library<'a> {
    /// The export list that takes the recorded one's place; `None` passes the
    /// recorded list on.
    pub(crate) exports: Option<&'a Path>,
    /// The symbols the library keeps, each forced onto the line the way a
    /// capability's register symbol is: with rustc's `symbols.o` left off,
    /// nothing else asks the linker to read the archives defining them.
    pub(crate) keep: &'a [String],
    /// Whether the archives of a module the app does not run on stay on the
    /// line, unforced. A library's own code can call into a module it links:
    /// with shared generics, rustc points an instantiation the library needs
    /// at whichever upstream crate already exported one, and that can be a
    /// module's. The archive then has to be there for the linker to read
    /// when something asks; when nothing does, it adds nothing.
    pub(crate) unforced_modules_stay: bool,
}

/// Turn the recorded line into the one that produces this app's executable,
/// or, from a shared-engine kit, this app's engine.
///
/// `scratch` is the app's compiled artifact on disk, which only the Mach-O
/// arm puts on the line; every other target appends it afterwards.
pub(crate) fn plan(
    kit: &Path,
    manifest: &Manifest,
    deps: &DependenciesCfg,
    capabilities: &[&KitCapability],
    library: &Library<'_>,
    exe: &Path,
    scratch: &Path,
) -> Result<Plan, String> {
    let mut modules = Vec::with_capacity(deps.0.len());
    for dep in &deps.0 {
        let module = manifest
            .modules
            .iter()
            .find(|module| module.name == dep.name)
            .ok_or_else(|| missing_from_kit(&dep.name, manifest))?;
        modules.push(module);
    }

    let mut args = Vec::with_capacity(
        manifest.args.len() + modules.len() + capabilities.len() + library.keep.len() + 3,
    );
    // Ahead of the archives: a forced symbol is what makes the linker read a
    // module's rlib at all, and GNU ld only looks for one in an archive it
    // has not passed yet. A capability is pulled the same way; the producer
    // left rustc's `symbols.o` off the line, so nothing else names one.
    for module in &modules {
        args.push(OsString::from(force_include(
            &manifest.driver,
            &module.register_symbol,
        )?));
    }
    for capability in capabilities {
        args.push(OsString::from(force_include(
            &manifest.driver,
            &capability.register_symbol,
        )?));
    }
    for symbol in library.keep {
        args.push(OsString::from(force_include(&manifest.driver, symbol)?));
    }

    let declared = |module: &Option<String>| match module {
        Some(name) => {
            library.unforced_modules_stay || modules.iter().any(|kept| &kept.name == name)
        }
        None => true,
    };
    let stage = kit.join("stage");
    let mut system_libraries = Vec::new();
    for arg in &manifest.args {
        match arg {
            LinkArg::Lit { value } => args.push(OsString::from(value)),
            LinkArg::Out { prefix } => args.push(joined(prefix, exe)),
            LinkArg::File { path, module } => {
                if declared(module) {
                    args.push(stage.join(path).into_os_string());
                }
            }
            LinkArg::SysDir {
                prefix,
                path,
                staged,
            } => {
                let dir = if *staged {
                    kit.join(path)
                } else {
                    PathBuf::from(path)
                };
                args.push(joined(prefix, &dir));
            }
            LinkArg::SysLib {
                prefix,
                name,
                module,
            } => {
                if declared(module) {
                    system_libraries.push((args.len(), name.clone()));
                    args.push(OsString::from(format!("{prefix}{name}")));
                }
            }
            LinkArg::ExportList { prefix, path } => match library.exports {
                Some(list) => args.push(joined(prefix, list)),
                None => args.push(joined(prefix, &stage.join(path))),
            },
        }
    }

    // A `cc` driver is pointed at the kit's own linker, which is the one that
    // reads the kit's bitcode; the machine's linker would not.
    if let Some(linker) = manifest.driver.linker.as_deref() {
        args.extend(shipped_linker(&kit.join(linker))?);
    }
    if manifest.lto {
        let cache = crate::package::cache_root::cache_root()
            .map(|root| root.join("lto").join(&manifest.target));
        args.extend(lto_flags(&manifest.driver, cache.as_deref())?);
    }

    match manifest.artifact.kind {
        ArtifactKind::MachoSection => args.push(sectcreate(&manifest.driver, scratch)?),
        // rustc leaves section garbage collection off a library link, so the
        // export list decides nothing until it is on; and what the library
        // ships to is a package, which has no use for debug info.
        ArtifactKind::SharedEngine => {
            for flag in library_flags(&manifest.driver)? {
                if !args
                    .iter()
                    .any(|a| a.to_str().is_some_and(|a| same_flag(a, flag)))
                {
                    args.push(OsString::from(flag));
                }
            }
        }
        ArtifactKind::Append => {}
    }

    let (program, lead) = program(kit, &manifest.driver)?;
    Ok(Plan {
        program,
        lead,
        args,
        tokens: Tokens::of(&manifest.driver),
        kind: manifest.driver.kind,
        artifact: manifest.artifact.kind,
        exe: exe.to_path_buf(),
        modules: modules.iter().map(|m| m.name.clone()).collect(),
        capabilities: capabilities.iter().map(|c| c.name.clone()).collect(),
        system_libraries,
    })
}

/// The flags a library replay adds when the line does not already carry them:
/// section garbage collection, and on the Unix linkers no symbol table or debug
/// info: the dynamic symbols are what a library is used through.
fn library_flags(driver: &Driver) -> Result<&'static [&'static str], String> {
    match (driver.kind, driver.flavor.as_str()) {
        (DriverKind::Cc, "gnu") => Ok(&["-Wl,--gc-sections", "-Wl,--strip-all"]),
        (DriverKind::Cc, "darwin") => Ok(&["-Wl,-dead_strip", "-Wl,-S"]),
        (DriverKind::Lld, "link") => Ok(&["/OPT:REF"]),
        (kind, flavor) => Err(unknown_driver(kind, flavor)),
    }
}

/// The arguments that make a `cc` driver link through the LLD in `dir`
/// instead of the machine's own linker: the directory as a program prefix,
/// where the driver looks for `ld.lld` (`ld64.lld` on macOS) once it is told
/// to use LLD. The files there are made executable first, since an archive
/// unpacked by hand need not have kept the bit.
fn shipped_linker(dir: &Path) -> Result<Vec<OsString>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| {
        format!(
            "the link kit names {} as its linker and it cannot be read: {e}",
            dir.display()
        )
    })?;
    for entry in entries {
        let path = entry
            .map_err(|e| format!("read {}: {e}", dir.display()))?
            .path();
        if path.is_file() {
            set_executable(&path)?;
        }
    }
    Ok(vec![joined("-B", dir), OsString::from("-fuse-ld=lld")])
}

/// Most a replay's link-time optimization cache keeps on disk. LLD's own
/// default lets the cache grow to most of the free space on the drive.
const LTO_CACHE_POLICY: &str = "cache_size_bytes=1g";

/// The flags that point the link-time optimization of a bitcode kit at
/// `cache`, where LLD keeps the machine code it generated for each module and
/// reuses it when the same module comes round again: packaging an app a
/// second time generates code only for what changed. With no cache directory
/// on this machine the link generates everything each time.
fn lto_flags(driver: &Driver, cache: Option<&Path>) -> Result<Vec<OsString>, String> {
    let Some(cache) = cache else {
        return Ok(Vec::new());
    };
    let xlinker = |arg: OsString| [OsString::from("-Xlinker"), arg];
    match (driver.kind, driver.flavor.as_str()) {
        (DriverKind::Cc, "gnu") => Ok(xlinker(joined("--thinlto-cache-dir=", cache))
            .into_iter()
            .chain(xlinker(OsString::from(format!(
                "--thinlto-cache-policy={LTO_CACHE_POLICY}"
            ))))
            .collect()),
        (DriverKind::Cc, "darwin") => Ok(xlinker(OsString::from("-cache_path_lto"))
            .into_iter()
            .chain(xlinker(cache.as_os_str().to_owned()))
            .chain(xlinker(OsString::from(format!(
                "--thinlto-cache-policy={LTO_CACHE_POLICY}"
            ))))
            .collect()),
        (DriverKind::Lld, "link") => Ok(vec![
            joined("/lldltocache:", cache),
            OsString::from(format!("/lldltocachepolicy:{LTO_CACHE_POLICY}")),
        ]),
        (kind, flavor) => Err(unknown_driver(kind, flavor)),
    }
}

/// Whether recorded argument `arg` is `flag`, in MSVC's case-blind spelling
/// where that is the rule. `/OPT:REF,ICF` already asks for `/OPT:REF`.
fn same_flag(arg: &str, flag: &str) -> bool {
    if let Some(wanted) = flag.strip_prefix("/OPT:") {
        return arg
            .get(..5)
            .is_some_and(|head| head.eq_ignore_ascii_case("/OPT:"))
            && arg[5..].split(',').any(|o| o.eq_ignore_ascii_case(wanted));
    }
    arg == flag
}

/// A module the app declared and the kit does not carry. Naming what the kit
/// offers separates a misspelled name from a kit built without the module.
fn missing_from_kit(name: &str, manifest: &Manifest) -> String {
    let offered: Vec<&str> = manifest
        .modules
        .iter()
        .map(|module| module.name.as_str())
        .collect();
    format!(
        "dependency '{name}': the {} link kit carries no module by that name, so a static \
         package cannot compile it in. The kit offers: {}. A module from outside the \
         toolchain is not in any kit; package without --static and ship it beside the app.",
        manifest.target,
        if offered.is_empty() {
            "nothing".to_string()
        } else {
            offered.join(", ")
        }
    )
}

/// The program a replay runs, and the arguments that go before the recorded
/// line. LLD is one binary carrying every object format, so the flavor the
/// manifest records is what selects the one this kit was recorded for.
fn program(kit: &Path, driver: &Driver) -> Result<(PathBuf, Vec<OsString>), String> {
    match driver.kind {
        DriverKind::Cc => Ok((PathBuf::from("cc"), Vec::new())),
        DriverKind::Lld => {
            let path = driver.path.as_deref().ok_or_else(|| {
                "this link kit is replayed through a linker it ships and names none".to_string()
            })?;
            let program = kit.join(path);
            if !program.is_file() {
                return Err(format!(
                    "the link kit names {} as its linker and the file is not there",
                    program.display()
                ));
            }
            set_executable(&program)?;
            Ok((
                program,
                vec![OsString::from("-flavor"), OsString::from(&driver.flavor)],
            ))
        }
    }
}

/// How this driver spells "keep this symbol whether or not anything references
/// it", which is what pulls a module's object out of its archive.
fn force_include(driver: &Driver, symbol: &str) -> Result<String, String> {
    match (driver.kind, driver.flavor.as_str()) {
        (DriverKind::Cc, "gnu") => Ok(format!("-Wl,-u,{symbol}")),
        // Mach-O writes a C symbol with a leading underscore, and the linker
        // is asked for the name the object file carries.
        (DriverKind::Cc, "darwin") => Ok(format!("-Wl,-u,_{symbol}")),
        (DriverKind::Lld, "link") => Ok(format!("/INCLUDE:{symbol}")),
        (kind, flavor) => Err(unknown_driver(kind, flavor)),
    }
}

/// The argument that writes the app's artifact into the executable as it is
/// linked, for the target whose signature leaves no room to append one.
fn sectcreate(driver: &Driver, artifact: &Path) -> Result<OsString, String> {
    match (driver.kind, driver.flavor.as_str()) {
        (DriverKind::Cc, "darwin") => Ok(joined("-Wl,-sectcreate,__LUMEN,__lmna,", artifact)),
        (kind, flavor) => Err(unknown_driver(kind, flavor)),
    }
}

fn unknown_driver(kind: DriverKind, flavor: &str) -> String {
    format!(
        "this link kit is replayed through a {kind:?} driver in the {flavor} flavor, which \
         this lumenc does not know how to drive"
    )
}

/// A flag and the path it is joined to, as one argument.
fn joined(prefix: &str, value: &Path) -> OsString {
    let mut arg = OsString::from(prefix);
    arg.push(value);
    arg
}

/// Run the replay.
///
/// The line goes through a response file beside the executable, removed once
/// the linker has run. Passing it as arguments works everywhere but Windows,
/// where a command line is capped well under what the engine's link takes,
/// and one way of running the linker is enough.
pub(crate) fn link(plan: &Plan) -> Result<(), String> {
    let response = plan.exe.with_extension("link-line");
    std::fs::write(&response, plan.tokens.file(&plan.args)?)
        .map_err(|e| format!("write {}: {e}", response.display()))?;
    let output = Command::new(&plan.program)
        .args(&plan.lead)
        .arg(joined("@", &response))
        .output();
    let _ = std::fs::remove_file(&response);
    let output = output.map_err(|e| cannot_run(plan, &e.to_string()))?;
    if !output.status.success() {
        return Err(link_failed(plan, &String::from_utf8_lossy(&output.stderr)));
    }
    Ok(())
}

/// How a response file spells one argument, which is decided by the program
/// that reads it rather than by the machine writing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tokens {
    /// The C compiler drivers and the ELF and Mach-O linkers: a backslash
    /// escapes the character after it, inside quotes or out.
    Gnu,
    /// The COFF linker reads a line the way Windows programs do: a backslash
    /// is itself unless a run of them ends at a quote.
    Windows,
}

impl Tokens {
    fn of(driver: &Driver) -> Self {
        match (driver.kind, driver.flavor.as_str()) {
            (DriverKind::Lld, "link") => Self::Windows,
            _ => Self::Gnu,
        }
    }

    /// The file's contents: one quoted argument per line.
    fn file(self, args: &[OsString]) -> Result<String, String> {
        let mut file = String::new();
        for arg in args {
            let arg = arg.to_str().ok_or_else(|| {
                format!(
                    "the link line holds {:?}, which is not text a response file can carry",
                    arg
                )
            })?;
            self.token(arg, &mut file);
            file.push('\n');
        }
        Ok(file)
    }

    fn token(self, arg: &str, out: &mut String) {
        out.push('"');
        match self {
            Self::Gnu => {
                for c in arg.chars() {
                    if matches!(c, '\\' | '"') {
                        out.push('\\');
                    }
                    out.push(c);
                }
            }
            Self::Windows => {
                let mut backslashes = 0;
                for c in arg.chars() {
                    match c {
                        '\\' => backslashes += 1,
                        '"' => {
                            out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                            out.push('"');
                            backslashes = 0;
                        }
                        c => {
                            out.extend(std::iter::repeat_n('\\', backslashes));
                            out.push(c);
                            backslashes = 0;
                        }
                    }
                }
                out.extend(std::iter::repeat_n('\\', backslashes * 2));
            }
        }
        out.push('"');
    }
}

/// What a driver that could not be started means. It is the one failure whose
/// answer is a piece of software to install rather than anything about the
/// app, so the message names it.
fn cannot_run(plan: &Plan, why: &str) -> String {
    if plan.kind == DriverKind::Lld {
        return format!(
            "cannot run {}: {why}. It is the linker the link kit ships; re-run to fetch the \
             kit again.",
            plan.program.display()
        );
    }
    let toolchain = if cfg!(target_os = "macos") {
        "the Xcode Command Line Tools (xcode-select --install)"
    } else {
        "a C toolchain (build-essential on Debian and Ubuntu, base-devel on Arch, \
         gcc + glibc-devel elsewhere)"
    };
    format!(
        "cannot run cc: {why}. A static package is linked on this machine, through the C \
         compiler that drives the system linker, so it needs {toolchain}."
    )
}

/// What a replay that ran and failed means.
fn link_failed(plan: &Plan, stderr: &str) -> String {
    // The MSVC C runtime and the Windows SDK import libraries are not
    // redistributable, so no kit can carry them and the linker resolving them
    // is what says whether they are installed.
    if plan.kind == DriverKind::Lld && stderr.to_ascii_lowercase().contains("kernel32.lib") {
        return format!(
            "the link kit's linker could not find the Windows SDK import libraries. A static \
             package links against the Microsoft C runtime and the Windows SDK, which Microsoft \
             does not allow anyone else to ship, so they have to be installed: the Visual Studio \
             Build Tools with the \"Desktop development with C++\" workload. The linker said:\n{}",
            stderr.trim_end()
        );
    }
    format!(
        "linking {} failed:\n{}",
        plan.exe.display(),
        stderr.trim_end()
    )
}

/// Everything the executable still needs once the link has written it.
pub(crate) fn finish(plan: &Plan, artifact: &[u8]) -> Result<(), String> {
    match plan.artifact {
        ArtifactKind::Append => append_artifact(&plan.exe, artifact)?,
        // The link already wrote it into a section; what is left is the
        // signature, which has to be the last thing done to the file.
        ArtifactKind::MachoSection => sign(&plan.exe)?,
        // A library carries no artifact. A Mach-O one is signed like an
        // executable; a Windows one leaves its debug database behind, which a
        // package has no use for.
        ArtifactKind::SharedEngine => {
            if is_mach_o(&plan.exe) {
                sign(&plan.exe)?;
            }
            let _ = std::fs::remove_file(plan.exe.with_extension("pdb"));
            return Ok(());
        }
    }
    set_executable(&plan.exe)
}

/// Whether the file at `path` is a Mach-O image, which is the one a library
/// replay has to sign.
fn is_mach_o(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && matches!(
            u32::from_le_bytes(magic),
            0xfeed_face | 0xfeed_facf | 0xcefa_edfe | 0xcffa_edfe
        )
}

/// Strip and ad-hoc sign a Mach-O executable.
///
/// A replayed link keeps every symbol the build produced, where the release's
/// own binaries are stripped by their profile. Signing comes after, because
/// the signature covers the file as it ends up, and on Apple silicon an
/// executable without one does not start.
fn sign(exe: &Path) -> Result<(), String> {
    let stripped = Command::new("strip").arg("-x").arg(exe).output();
    if !matches!(&stripped, Ok(output) if output.status.success()) {
        eprintln!(
            "lumenc package: warning: strip did not run, so {} keeps the symbols the link \
             left in it",
            exe.display()
        );
    }
    let signed = Command::new("codesign")
        .args(["-s", "-", "-f"])
        .arg(exe)
        .output()
        .map_err(|e| {
            format!(
                "cannot run codesign: {e}. A macOS executable is signed before it will start, \
                 so packaging needs the Xcode Command Line Tools (xcode-select --install)."
            )
        })?;
    if !signed.status.success() {
        return Err(format!(
            "codesign could not sign {}:\n{}",
            exe.display(),
            String::from_utf8_lossy(&signed.stderr).trim_end()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use lumen_modules::link_kit::{Artifact, KitModule};

    use super::*;

    fn manifest(driver: Driver, artifact: ArtifactKind) -> Manifest {
        Manifest {
            schema: SCHEMA_VERSION,
            target: "linux-x86_64".to_string(),
            rust_triple: "x86_64-unknown-linux-gnu".to_string(),
            rustc: "rustc 1.97.0".to_string(),
            lumen_version: "0.0.9".to_string(),
            driver,
            args: vec![
                LinkArg::Lit {
                    value: "-m64".to_string(),
                },
                LinkArg::File {
                    path: "aa-launcher.o".to_string(),
                    module: None,
                },
                LinkArg::File {
                    path: "bb-liblumen_storage.rlib".to_string(),
                    module: Some("lumen-storage".to_string()),
                },
                LinkArg::File {
                    path: "cc-liblumen_audio.rlib".to_string(),
                    module: Some("lumen-audio".to_string()),
                },
                LinkArg::SysLib {
                    prefix: "-l".to_string(),
                    name: "asound".to_string(),
                    module: Some("lumen-audio".to_string()),
                },
                LinkArg::SysLib {
                    prefix: "-l".to_string(),
                    name: "m".to_string(),
                    module: None,
                },
                LinkArg::SysDir {
                    prefix: "-L".to_string(),
                    path: "libdirs/0".to_string(),
                    staged: true,
                },
                LinkArg::SysDir {
                    prefix: "-L".to_string(),
                    path: "/usr/lib".to_string(),
                    staged: false,
                },
                LinkArg::Lit {
                    value: "-o".to_string(),
                },
                LinkArg::Out {
                    prefix: String::new(),
                },
            ],
            modules: vec![
                KitModule::new("lumen-audio"),
                KitModule::new("lumen-storage"),
            ],
            capabilities: Vec::new(),
            artifact: Artifact { kind: artifact },
            build_id: None,
            artifact_format: Some(lumen_ir::artifact::FORMAT_VERSION),
            lto: false,
        }
    }

    fn unix() -> Driver {
        Driver {
            kind: DriverKind::Cc,
            flavor: "gnu".to_string(),
            path: None,
            linker: None,
        }
    }

    fn deps(names: &[&str]) -> DependenciesCfg {
        DependenciesCfg(
            names
                .iter()
                .map(|name| lumen_runtime::modules::DepCfg {
                    name: (*name).to_string(),
                    source: lumen_runtime::modules::ModuleSource::Bundled,
                    config: toml::Table::new(),
                })
                .collect(),
        )
    }

    fn args(plan: &Plan) -> Vec<String> {
        plan.args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// The whole selection rule in one line: the declared module's rlib and
    /// its forced symbol are on it, and the undeclared module's rlib and the
    /// system library only it asked for are not.
    #[test]
    fn an_undeclared_module_leaves_with_its_native_library() {
        let manifest = manifest(unix(), ArtifactKind::Append);
        let plan = plan(
            Path::new("/kit"),
            &manifest,
            &deps(&["lumen-storage"]),
            &[],
            &Library::default(),
            Path::new("/out/Demo"),
            Path::new("/out/Demo.lmna-staging"),
        )
        .expect("the app declares a module the kit carries");

        // Kit-relative entries render through Path::join, so the expected
        // strings are built the same way to hold on every host separator.
        let kit = Path::new("/kit");
        let staged = |name: &str| kit.join("stage").join(name).display().to_string();
        assert_eq!(
            args(&plan),
            vec![
                "-Wl,-u,lumen_module_register_lumen_storage".to_string(),
                "-m64".to_string(),
                staged("aa-launcher.o"),
                staged("bb-liblumen_storage.rlib"),
                "-lm".to_string(),
                format!("-L{}", kit.join("libdirs/0").display()),
                "-L/usr/lib".to_string(),
                "-o".to_string(),
                "/out/Demo".to_string(),
            ]
        );
        assert_eq!(plan.program, Path::new("cc"));
        assert_eq!(plan.modules, vec!["lumen-storage".to_string()]);
    }

    /// A bitcode kit's line links through the LLD the kit ships, which is
    /// made executable on the way, and runs link-time optimization with a
    /// cache under this machine's Lumen cache directory.
    #[test]
    fn a_bitcode_kit_links_through_its_own_linker_with_a_cache() {
        let kit = std::env::temp_dir().join(format!("lumen-lto-kit-{}", std::process::id()));
        let bin = kit.join("linker/bin");
        std::fs::create_dir_all(&bin).expect("create the linker directory");
        std::fs::write(bin.join("ld.lld"), b"the linker").expect("write the linker");
        let mut driver = unix();
        driver.linker = Some("linker/bin".to_string());
        let mut manifest = manifest(driver, ArtifactKind::Append);
        manifest.lto = true;
        let plan = plan(
            &kit,
            &manifest,
            &deps(&[]),
            &[],
            &Library::default(),
            Path::new("/out/Demo"),
            Path::new("/out/Demo.lmna-staging"),
        )
        .expect("the kit carries its linker");
        let line = args(&plan);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(bin.join("ld.lld"))
                .expect("the linker is still there")
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "the linker is executable");
        }
        let _ = std::fs::remove_dir_all(&kit);

        let prefix = format!("-B{}", bin.display());
        assert!(line.contains(&prefix), "{line:?}");
        assert!(line.contains(&"-fuse-ld=lld".to_string()), "{line:?}");
        if crate::package::cache_root::cache_root().is_some() {
            assert!(
                line.iter().any(|a| a.starts_with("--thinlto-cache-dir=")),
                "{line:?}"
            );
        }
    }

    /// A kit that names a linker directory it does not carry fails the plan
    /// rather than linking with whatever `cc` finds.
    #[test]
    fn a_missing_shipped_linker_is_named() {
        let mut driver = unix();
        driver.linker = Some("linker/bin".to_string());
        let manifest = manifest(driver, ArtifactKind::Append);
        let error = plan(
            Path::new("/no/such/kit"),
            &manifest,
            &deps(&[]),
            &[],
            &Library::default(),
            Path::new("/out/Demo"),
            Path::new("/out/Demo.lmna-staging"),
        )
        .expect_err("no linker there");
        assert!(error.contains("as its linker"), "{error}");
    }

    /// Each linker spells the cache its own way, and with no cache directory
    /// there is nothing to say.
    #[test]
    fn the_lto_cache_is_spelled_per_linker() {
        let cache = Path::new("/cache/lto/x");
        let spell = |kind: DriverKind, flavor: &str| {
            let driver = Driver {
                kind,
                flavor: flavor.to_string(),
                path: None,
                linker: None,
            };
            lto_flags(&driver, Some(cache)).map(|flags| {
                flags
                    .iter()
                    .map(|f| f.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            spell(DriverKind::Cc, "gnu").expect("gnu"),
            [
                "-Xlinker",
                &format!("--thinlto-cache-dir={}", cache.display()),
                "-Xlinker",
                "--thinlto-cache-policy=cache_size_bytes=1g",
            ]
        );
        assert_eq!(
            spell(DriverKind::Cc, "darwin").expect("darwin"),
            [
                "-Xlinker",
                "-cache_path_lto",
                "-Xlinker",
                &cache.display().to_string(),
                "-Xlinker",
                "--thinlto-cache-policy=cache_size_bytes=1g",
            ]
        );
        assert_eq!(
            spell(DriverKind::Lld, "link").expect("link"),
            [
                format!("/lldltocache:{}", cache.display()),
                "/lldltocachepolicy:cache_size_bytes=1g".to_string(),
            ]
        );
        assert!(spell(DriverKind::Lld, "wasm").is_err());
        assert!(
            lto_flags(&unix(), None)
                .expect("no cache is no flags")
                .is_empty()
        );
    }

    /// A library replay that keeps its unforced modules forces only the one
    /// the app runs on, and leaves the other's archive and system library on
    /// the line for the library's own code to reach.
    #[test]
    fn an_unforced_module_stays_on_a_library_line() {
        let manifest = manifest(unix(), ArtifactKind::Append);
        let plan = plan(
            Path::new("/kit"),
            &manifest,
            &deps(&["lumen-storage"]),
            &[],
            &Library {
                unforced_modules_stay: true,
                ..Library::default()
            },
            Path::new("/out/Demo"),
            Path::new("/out/Demo.lmna-staging"),
        )
        .expect("the app declares a module the kit carries");

        let args = args(&plan);
        let forced: Vec<&String> = args.iter().filter(|a| a.starts_with("-Wl,-u,")).collect();
        assert_eq!(forced, ["-Wl,-u,lumen_module_register_lumen_storage"]);
        let staged = Path::new("/kit")
            .join("stage")
            .join("cc-liblumen_audio.rlib")
            .display()
            .to_string();
        assert!(args.contains(&staged), "{args:?}");
        assert!(args.contains(&"-lasound".to_string()), "{args:?}");
        assert_eq!(plan.modules, vec!["lumen-storage".to_string()]);
    }

    /// A capability the app is packaged with is forced onto the line the
    /// way a module is, by its register symbol, ahead of the archives.
    #[test]
    fn a_selected_capability_forces_its_register_symbol() {
        let manifest = manifest(unix(), ArtifactKind::Append);
        let tray = KitCapability {
            name: "os-tray".to_string(),
            register_symbol: lumen_capability::register_symbol("os-tray"),
            select: lumen_modules::link_kit::KitSelect::Always,
        };
        let selected = [&tray];
        let plan = plan(
            Path::new("/kit"),
            &manifest,
            &deps(&[]),
            &selected,
            &Library::default(),
            Path::new("/out/Demo"),
            Path::new("/out/scratch"),
        )
        .expect("the kit carries the capability");
        assert_eq!(
            args(&plan)[0],
            "-Wl,-u,lumen_capability_register_os_tray".to_string()
        );
        assert_eq!(plan.capabilities, vec!["os-tray".to_string()]);
    }

    /// A shared-engine replay puts the app's own export list in the recorded
    /// one's slot, forces every kept name and the selected capability in
    /// ahead of the archives, and turns on the section garbage collection a
    /// library link leaves off.
    #[test]
    fn a_shared_engine_replay_substitutes_the_export_list_and_collects_garbage() {
        let mut manifest = manifest(unix(), ArtifactKind::SharedEngine);
        manifest.args.push(LinkArg::ExportList {
            prefix: "-Wl,--version-script=".to_string(),
            path: "aabbccdd-list".to_string(),
        });
        let tray = KitCapability {
            name: "os-tray".to_string(),
            register_symbol: lumen_capability::register_symbol("os-tray"),
            select: lumen_modules::link_kit::KitSelect::Always,
        };
        let keep = vec!["lumen_engine_build_id".to_string(), "_ZN1a1bE".to_string()];
        let exports = Path::new("/out/liblumen_engine.exports");
        let plan = plan(
            Path::new("/kit"),
            &manifest,
            &deps(&[]),
            &[&tray],
            &Library {
                exports: Some(exports),
                keep: &keep,
                unforced_modules_stay: false,
            },
            Path::new("/out/liblumen_engine.so"),
            Path::new("/out/liblumen_engine.so"),
        )
        .expect("the kit replays");
        let args = args(&plan);
        assert_eq!(
            args[..3],
            [
                "-Wl,-u,lumen_capability_register_os_tray".to_string(),
                "-Wl,-u,lumen_engine_build_id".to_string(),
                "-Wl,-u,_ZN1a1bE".to_string(),
            ]
        );
        assert!(
            args.contains(&format!("-Wl,--version-script={}", exports.display())),
            "{args:?}"
        );
        assert!(
            !args.iter().any(|a| a.contains("aabbccdd-list")),
            "{args:?}"
        );
        assert_eq!(
            args[args.len() - 2..],
            [
                "-Wl,--gc-sections".to_string(),
                "-Wl,--strip-all".to_string()
            ]
        );
        assert_eq!(plan.artifact, ArtifactKind::SharedEngine);

        // With no list of its own, the replay passes the recorded one on.
        let recorded = Path::new("/kit").join("stage").join("aabbccdd-list");
        let passed = args_of_default(&manifest);
        assert!(
            passed.contains(&format!("-Wl,--version-script={}", recorded.display())),
            "{passed:?}"
        );
    }

    /// On macOS the export-list slot holds ld64's exported-symbols list, and
    /// the replay points it at the app's own list or at the kit's copy of the
    /// recorded one, never at the path the recording build wrote it to.
    #[test]
    fn a_macos_engine_replay_points_the_exported_symbols_list_at_a_file_it_has() {
        let mut manifest = manifest(
            Driver {
                kind: DriverKind::Cc,
                flavor: "darwin".to_string(),
                path: None,
                linker: None,
            },
            ArtifactKind::SharedEngine,
        );
        manifest.args.push(LinkArg::ExportList {
            prefix: "-Wl,-exported_symbols_list,".to_string(),
            path: "aabbccdd-list".to_string(),
        });
        let keep = vec!["_lumen_engine_build_id".to_string()];
        let exports = Path::new("/out/liblumen_engine.exports");
        let plan = plan(
            Path::new("/kit"),
            &manifest,
            &deps(&[]),
            &[],
            &Library {
                exports: Some(exports),
                keep: &keep,
                unforced_modules_stay: false,
            },
            Path::new("/out/liblumen_engine.dylib"),
            Path::new("/out/liblumen_engine.dylib"),
        )
        .expect("the kit replays");
        let args = args(&plan);
        assert!(
            args.contains(&format!("-Wl,-exported_symbols_list,{}", exports.display())),
            "{args:?}"
        );
        assert!(
            !args.iter().any(|a| a.contains("aabbccdd-list")),
            "{args:?}"
        );

        let recorded = Path::new("/kit").join("stage").join("aabbccdd-list");
        let passed = args_of_default(&manifest);
        assert!(
            passed.contains(&format!(
                "-Wl,-exported_symbols_list,{}",
                recorded.display()
            )),
            "{passed:?}"
        );
    }

    /// The flags a library replay adds are not doubled when the recorded
    /// line carries them, and MSVC's combined spelling counts.
    #[test]
    fn a_library_flag_the_line_already_carries_is_not_added_again() {
        assert!(same_flag("/OPT:REF,ICF", "/OPT:REF"));
        assert!(same_flag("/opt:icf,ref", "/OPT:REF"));
        assert!(!same_flag("/OPT:NOREF", "/OPT:REF"));
        assert!(same_flag("-Wl,--gc-sections", "-Wl,--gc-sections"));

        let mut manifest = manifest(unix(), ArtifactKind::SharedEngine);
        manifest.args.push(LinkArg::Lit {
            value: "-Wl,--gc-sections".to_string(),
        });
        let args = args_of_default(&manifest);
        assert_eq!(
            args.iter().filter(|a| *a == "-Wl,--gc-sections").count(),
            1,
            "{args:?}"
        );
    }

    /// The line a manifest replays to with nothing of the app's own.
    fn args_of_default(manifest: &Manifest) -> Vec<String> {
        let plan = plan(
            Path::new("/kit"),
            manifest,
            &deps(&[]),
            &[],
            &Library::default(),
            Path::new("/out/lib.so"),
            Path::new("/out/lib.so"),
        )
        .expect("the kit replays");
        args(&plan)
    }

    /// An app declaring nothing links the launcher and the engine alone.
    #[test]
    fn declaring_no_module_forces_no_symbol() {
        let manifest = manifest(unix(), ArtifactKind::Append);
        let plan = plan(
            Path::new("/kit"),
            &manifest,
            &deps(&[]),
            &[],
            &Library::default(),
            Path::new("/out/Demo"),
            Path::new("/out/scratch"),
        )
        .expect("an app may declare nothing");
        let args = args(&plan);
        assert!(
            !args.iter().any(|a| a.contains("register")),
            "no symbol is forced: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a.contains("rlib") || a == "-lasound"),
            "neither module travels: {args:?}"
        );
    }

    #[test]
    fn a_module_the_kit_does_not_carry_names_what_it_carries() {
        let manifest = manifest(unix(), ArtifactKind::Append);
        let error = plan(
            Path::new("/kit"),
            &manifest,
            &deps(&["shape-tools"]),
            &[],
            &Library::default(),
            Path::new("/out/Demo"),
            Path::new("/out/scratch"),
        )
        .expect_err("the kit carries no shape-tools");
        assert!(error.contains("shape-tools"), "{error}");
        assert!(error.contains("lumen-audio, lumen-storage"), "{error}");
        assert!(error.contains("without --static"), "{error}");
    }

    /// macOS spells the symbol the way the object file does and puts the
    /// artifact on the line, because a signature leaves no room after it.
    #[test]
    fn the_mach_o_line_carries_the_artifact_and_the_underscored_symbol() {
        let driver = Driver {
            kind: DriverKind::Cc,
            flavor: "darwin".to_string(),
            path: None,
            linker: None,
        };
        let mut manifest = manifest(driver, ArtifactKind::MachoSection);
        manifest.target = "macos-aarch64".to_string();
        let plan = plan(
            Path::new("/kit"),
            &manifest,
            &deps(&["lumen-storage"]),
            &[],
            &Library::default(),
            Path::new("/out/Demo"),
            Path::new("/out/app.lmna"),
        )
        .expect("the app declares a module the kit carries");
        let args = args(&plan);
        assert_eq!(args[0], "-Wl,-u,_lumen_module_register_lumen_storage");
        assert_eq!(
            args.last().map(String::as_str),
            Some("-Wl,-sectcreate,__LUMEN,__lmna,/out/app.lmna")
        );
        assert_eq!(plan.artifact, ArtifactKind::MachoSection);
    }

    /// Windows has no `cc` to borrow, so the kit's own LLD runs the line and
    /// the flavor selects the object format it was recorded for.
    #[test]
    fn the_windows_line_runs_through_the_linker_the_kit_ships() {
        let kit = std::env::temp_dir().join(format!("lumen-kit-plan-{}", std::process::id()));
        let bin = kit.join("bin");
        std::fs::create_dir_all(&bin).expect("kit dir");
        std::fs::write(bin.join("rust-lld.exe"), b"linker").expect("write linker");

        let driver = Driver {
            kind: DriverKind::Lld,
            flavor: "link".to_string(),
            path: Some("bin/rust-lld.exe".to_string()),
            linker: None,
        };
        let mut manifest = manifest(driver, ArtifactKind::Append);
        manifest.target = "windows-x86_64".to_string();
        let plan = plan(
            &kit,
            &manifest,
            &deps(&["lumen-audio"]),
            &[],
            &Library::default(),
            Path::new("C:/out/Demo.exe"),
            Path::new("C:/out/scratch"),
        )
        .expect("the app declares a module the kit carries");

        assert_eq!(plan.program, bin.join("rust-lld.exe"));
        assert_eq!(plan.lead, ["-flavor", "link"]);
        assert_eq!(plan.tokens, Tokens::Windows);
        let args = args(&plan);
        assert_eq!(args[0], "/INCLUDE:lumen_module_register_lumen_audio");
        assert!(args.iter().any(|a| a == "-lasound"), "{args:?}");

        let _ = std::fs::remove_dir_all(&kit);
    }

    /// Each linker reads the response file by its own rule, and the file is
    /// written by that rule rather than by the one this machine uses.
    #[test]
    fn the_response_file_spells_an_argument_the_way_its_reader_does() {
        let mut gnu = String::new();
        Tokens::Gnu.token(r#"C:\a "q" b"#, &mut gnu);
        assert_eq!(gnu, r#""C:\\a \"q\" b""#);

        // A backslash is itself, except in a run that ends at a quote, where
        // the run doubles so the quote survives as a character or a close.
        let mut windows = String::new();
        Tokens::Windows.token(r#"C:\dir\"#, &mut windows);
        assert_eq!(windows, r#""C:\dir\\""#);
        let mut windows = String::new();
        Tokens::Windows.token(r#"a\"b\\"c"#, &mut windows);
        assert_eq!(windows, r#""a\\\"b\\\\\"c""#);
        let mut windows = String::new();
        Tokens::Windows.token(r#"/OUT:C:\out\Demo App.exe"#, &mut windows);
        assert_eq!(windows, r#""/OUT:C:\out\Demo App.exe""#);

        let file = Tokens::Gnu
            .file(&[OsString::from("-o"), OsString::from("/out/Demo App")])
            .expect("text");
        assert_eq!(file, "\"-o\"\n\"/out/Demo App\"\n");
    }

    /// The flavor decides the rule: LLD in its COFF flavor reads a Windows
    /// line, and every other driver reads a GNU one.
    #[test]
    fn the_coff_flavor_reads_windows_tokens_and_the_rest_read_gnu() {
        let lld = |flavor: &str| Driver {
            kind: DriverKind::Lld,
            flavor: flavor.to_string(),
            path: Some("bin/rust-lld".to_string()),
            linker: None,
        };
        assert_eq!(Tokens::of(&lld("link")), Tokens::Windows);
        assert_eq!(Tokens::of(&lld("gnu")), Tokens::Gnu);
        assert_eq!(Tokens::of(&unix()), Tokens::Gnu);
    }

    /// A kit from another release is refused rather than replayed: its line
    /// names files by fields this build may read differently.
    #[test]
    fn a_kit_of_another_schema_or_another_target_is_refused() {
        let kit = std::env::temp_dir().join(format!("lumen-kit-read-{}", std::process::id()));
        std::fs::create_dir_all(&kit).expect("kit dir");
        let target = Target::parse("linux-x86_64").expect("known target");

        let mut manifest = manifest(unix(), ArtifactKind::Append);
        manifest.schema = SCHEMA_VERSION + 1;
        write_manifest(&kit, &manifest);
        let error = read_manifest(&kit, target, "LUMEN_LINK_KIT_DIR")
            .expect_err("a newer schema is refused");
        assert!(error.contains("schema"), "{error}");
        assert!(
            error.contains("LUMEN_LINK_KIT_DIR"),
            "the way round is named: {error}"
        );

        manifest.schema = SCHEMA_VERSION;
        manifest.target = "macos-aarch64".to_string();
        write_manifest(&kit, &manifest);
        let error = read_manifest(&kit, target, "LUMEN_LINK_KIT_DIR")
            .expect_err("another platform's kit is refused");
        assert!(error.contains("macos-aarch64"), "{error}");
        assert!(error.contains("linux-x86_64"), "{error}");

        manifest.target = "linux-x86_64".to_string();
        write_manifest(&kit, &manifest);
        assert_eq!(
            read_manifest(&kit, target, "LUMEN_LINK_KIT_DIR")
                .expect("its own target reads")
                .target,
            "linux-x86_64"
        );

        std::fs::write(kit.join(MANIFEST), b"{ not a manifest").expect("write");
        let error = read_manifest(&kit, target, "LUMEN_LINK_KIT_DIR")
            .expect_err("the manifest does not parse");
        assert!(error.contains(MANIFEST), "{error}");

        let _ = std::fs::remove_dir_all(&kit);
        let error =
            read_manifest(&kit, target, "LUMEN_LINK_KIT_DIR").expect_err("there is no manifest");
        assert!(error.contains("read "), "{error}");
    }

    fn write_manifest(kit: &Path, manifest: &Manifest) {
        std::fs::write(
            kit.join(MANIFEST),
            serde_json::to_string(manifest).expect("encodes"),
        )
        .expect("write manifest");
    }

    /// The named-directory override is what CI and the static-packaging tests
    /// point at a kit they built rather than one a release published.
    #[test]
    fn a_named_directory_is_a_kit_only_when_it_holds_a_manifest() {
        let kit = std::env::temp_dir().join(format!("lumen-kit-env-{}", std::process::id()));
        std::fs::create_dir_all(&kit).expect("kit dir");

        let error =
            named_kit(&kit, "LUMEN_LINK_KIT_DIR").expect_err("the directory holds no manifest");
        assert!(error.contains(MANIFEST), "{error}");
        assert!(error.contains("LUMEN_LINK_KIT_DIR"), "{error}");

        write_manifest(&kit, &manifest(unix(), ArtifactKind::Append));
        assert_eq!(
            named_kit(&kit, "LUMEN_LINK_KIT_DIR").expect("the kit is there"),
            kit
        );

        let _ = std::fs::remove_dir_all(&kit);
    }

    #[test]
    fn a_driver_this_build_cannot_spell_is_named_rather_than_guessed() {
        let driver = Driver {
            kind: DriverKind::Cc,
            flavor: "wasm".to_string(),
            path: None,
            linker: None,
        };
        let error = force_include(&driver, "sym").expect_err("no such flavor here");
        assert!(error.contains("wasm"), "{error}");

        // The same answer where a replay meets it: forcing a module's symbol
        // is the first thing a planned line does.
        let error = plan(
            Path::new("/kit"),
            &manifest(driver, ArtifactKind::Append),
            &deps(&["lumen-storage"]),
            &[],
            &Library::default(),
            Path::new("/out/Demo"),
            Path::new("/out/scratch"),
        )
        .expect_err("no such flavor here either");
        assert!(error.contains("wasm"), "{error}");
    }

    /// A kit built without any module at all still says what it offers, so a
    /// misspelled name and a kit that carries nothing read differently.
    #[test]
    fn a_kit_that_carries_no_module_says_so() {
        let mut manifest = manifest(unix(), ArtifactKind::Append);
        manifest.modules.clear();
        let error = plan(
            Path::new("/kit"),
            &manifest,
            &deps(&["lumen-storage"]),
            &[],
            &Library::default(),
            Path::new("/out/Demo"),
            Path::new("/out/scratch"),
        )
        .expect_err("the kit carries nothing");
        assert!(error.contains("offers: nothing"), "{error}");
    }

    #[test]
    fn a_prefix_and_its_path_are_one_argument() {
        assert_eq!(
            joined("-L", Path::new("/usr/lib")),
            OsStr::new("-L/usr/lib")
        );
        assert_eq!(joined("", Path::new("/out/Demo")), OsStr::new("/out/Demo"));
    }

    /// A kit that ships its own linker is checked for carrying it:
    /// the alternative is a driver failure deep in a replay.
    #[test]
    fn a_kit_that_ships_a_linker_is_checked_for_carrying_it() {
        let kit = std::env::temp_dir().join(format!("lumen-kit-driver-{}", std::process::id()));
        let mut driver = Driver {
            kind: DriverKind::Lld,
            flavor: "link".to_string(),
            path: None,
            linker: None,
        };
        let error = program(&kit, &driver).expect_err("the kit names no linker");
        assert!(error.contains("names none"), "{error}");

        driver.path = Some("bin/rust-lld.exe".to_string());
        let error = program(&kit, &driver).expect_err("the file is not there");
        assert!(error.contains("is not there"), "{error}");
        assert!(error.contains("rust-lld.exe"), "{error}");
    }

    #[test]
    fn an_artifact_section_is_only_spelled_for_the_driver_that_takes_one() {
        let error =
            sectcreate(&unix(), Path::new("/out/app.lmna")).expect_err("gnu appends instead");
        assert!(error.contains("gnu"), "{error}");
    }

    #[test]
    fn a_dropped_system_library_leaves_the_line_and_every_other_request_stays() {
        let mut plan = a_plan(PathBuf::from("cc"), Vec::new(), DriverKind::Cc);
        plan.args = ["a.o", "-lgtk-3", "-lz", "-Wl,--as-needed", "-lgtk-3", "-lm"]
            .map(OsString::from)
            .to_vec();
        plan.system_libraries = vec![
            (1, "gtk-3".to_string()),
            (2, "z".to_string()),
            (4, "gtk-3".to_string()),
            (5, "m".to_string()),
        ];
        assert_eq!(plan.system_libraries(), ["gtk-3", "z", "m"]);

        plan.drop_system_libraries(&["gtk-3".to_string()]);
        assert_eq!(plan.args, ["a.o", "-lz", "-Wl,--as-needed", "-lm"]);
        assert_eq!(plan.system_libraries(), ["z", "m"]);

        plan.drop_system_libraries(&["m".to_string()]);
        assert_eq!(plan.args, ["a.o", "-lz", "-Wl,--as-needed"]);
        assert_eq!(plan.system_libraries, [(1, "z".to_string())]);
    }

    /// Only a C compiler driver is asked where a library is, and a name it
    /// does not find is no library.
    #[test]
    fn a_shared_library_is_looked_up_only_through_a_c_driver_that_finds_it() {
        let lld = a_plan(PathBuf::from("rust-lld"), Vec::new(), DriverKind::Lld);
        assert_eq!(lld.shared_library("c"), None);

        let cc = a_plan(PathBuf::from("cc"), Vec::new(), DriverKind::Cc);
        assert!(cc.output().starts_with(std::env::temp_dir()));
        assert_eq!(cc.shared_library("lumen-no-such-library-anywhere"), None);

        let absent = a_plan(
            PathBuf::from("lumen-no-such-driver-on-this-machine"),
            Vec::new(),
            DriverKind::Cc,
        );
        assert_eq!(absent.shared_library("c"), None);
    }

    /// A plan whose whole command is `lead`, so a stand-in driver reads it
    /// off the command line and is free to ignore the response file.
    fn a_plan(program: PathBuf, lead: Vec<OsString>, kind: DriverKind) -> Plan {
        Plan {
            program,
            lead,
            args: Vec::new(),
            tokens: Tokens::Gnu,
            kind,
            artifact: ArtifactKind::Append,
            exe: std::env::temp_dir().join(format!("lumen-link-Demo-{}", std::process::id())),
            modules: Vec::new(),
            capabilities: Vec::new(),
            system_libraries: Vec::new(),
        }
    }

    /// A program that says `message` and fails, which is what a linker that
    /// could not resolve something does. Spelling it is the platform-specific
    /// part; what the test is about is what the failure reads as.
    #[cfg(unix)]
    fn failing_driver(message: &str) -> (PathBuf, Vec<OsString>) {
        (
            PathBuf::from("/bin/sh"),
            vec![
                OsString::from("-c"),
                OsString::from(format!("echo '{message}' >&2; exit 1")),
            ],
        )
    }

    #[cfg(windows)]
    fn failing_driver(message: &str) -> (PathBuf, Vec<OsString>) {
        (
            PathBuf::from("cmd"),
            vec![
                OsString::from("/c"),
                // The response file lands after the script; `rem` eats it.
                OsString::from(format!("echo {message} 1>&2 & exit 1 & rem")),
            ],
        )
    }

    /// A driver that cannot be started at all is the one failure whose answer
    /// is a piece of software to install, so the message names it.
    #[test]
    fn a_driver_that_cannot_be_started_names_what_to_install() {
        let absent = PathBuf::from("lumen-no-such-driver-on-this-machine");
        let error = link(&a_plan(absent.clone(), Vec::new(), DriverKind::Cc))
            .expect_err("there is no such program");
        assert!(error.contains("cannot run cc"), "{error}");
        let toolchain = if cfg!(target_os = "macos") {
            "Xcode"
        } else {
            "C toolchain"
        };
        assert!(error.contains(toolchain), "{error}");

        let error = link(&a_plan(absent, Vec::new(), DriverKind::Lld))
            .expect_err("there is no such program");
        assert!(error.contains("the linker the link kit ships"), "{error}");
    }

    /// A replay that ran and failed reports the driver's own words. The one
    /// failure that means the Windows SDK is not installed says so, because no
    /// kit is allowed to carry those libraries.
    #[test]
    fn a_replay_that_fails_reports_what_the_driver_said() {
        let (program, args) = failing_driver("could not open kernel32.lib");
        let error = link(&a_plan(program, args, DriverKind::Lld)).expect_err("the driver failed");
        assert!(error.contains("Windows SDK"), "{error}");
        assert!(error.contains("kernel32.lib"), "{error}");

        let (program, args) = failing_driver("undefined reference to main");
        let error = link(&a_plan(program, args, DriverKind::Cc)).expect_err("the driver failed");
        assert!(error.contains("linking"), "{error}");
        assert!(error.contains("lumen-link-Demo"), "{error}");
        assert!(error.contains("undefined reference to main"), "{error}");
    }
}
