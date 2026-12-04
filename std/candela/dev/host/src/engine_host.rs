//! The from-source candela host: compiles a program with [`candela::Engine`]
//! and runs it through [`candela::Program`].
//!
//! This is the host a desktop app runs. It carries the compiler, so a script
//! can be edited and reloaded while the app is up, and `lumenc check` can
//! report a compile error without a program ever running. The artifact host
//! ([`lumen_candela_host::vm_host`]) runs the same builtins without a compiler.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bevy_ecs::prelude::*;
use candela_vm::Value;
use lumen_core::prelude::{App, Plugin};
use lumen_script::{
    CallFailure, CallOutcome, ScriptCommand, ScriptContext, ScriptError, ScriptFn, ScriptFnStore,
    ScriptHost, ScriptPlugin, ScriptValue,
};

use crate::compile_warnings;
use crate::diagnose;
use crate::dylib_check;
use lumen_candela_host::declare;
use lumen_candela_host::host_fns::{Registries, register_lumen_host_fns, register_script_fn};
use lumen_candela_host::library_dir::LibraryDir;
use lumen_candela_host::lmn;
use lumen_candela_host::prelude;
use lumen_candela_host::value::{candela_value_to_script, script_value_to_candela};
use lumen_candela_host::vm_panic;

/// candela's compiler [`candela::Engine`] as a [`HostFnSink`], so the one
/// builtin list `lumen-candela` registers on the bytecode host's registry binds
/// on the compiler too.
pub(crate) struct Sink<'a>(pub(crate) &'a mut candela::Engine);

impl lumen_candela_host::HostFnSink for Sink<'_> {
    fn register_host_fn<Marker, F>(&mut self, namespace: &str, name: &str, f: F)
    where
        F: candela_vm::IntoHostFn<Marker>,
    {
        self.0.register_host_fn(namespace, name, f);
    }

    fn register_host_fn_typed<F>(
        &mut self,
        namespace: &str,
        name: &str,
        arg_types: Vec<candela_vm::HostType>,
        ret_type: candela_vm::HostType,
        f: F,
    ) where
        F: Fn(&[Value]) -> Result<Value, candela_vm::HostError> + 'static,
    {
        self.0
            .register_host_fn_typed(namespace, name, arg_types, ret_type, f);
    }

    fn register_host_fn_variadic<F>(&mut self, namespace: &str, name: &str, f: F)
    where
        F: Fn(&[Value]) -> Result<Value, candela_vm::HostError> + 'static,
    {
        self.0.register_host_fn_variadic(namespace, name, f);
    }
}

/// candela's [`Engine`](candela::Engine) and the compiled [`Program`](candela::Program)
/// bundled behind a hand-checked `Send`/`Sync` boundary.
///
/// # Safety discipline
///
/// candela's `Engine` and `Program` embed `Rc` (host-fn dispatch closures + the
/// VM's heap pools), so they are `!Send`/`!Sync`. The [`ScriptHost`] supertrait
/// nonetheless requires `Send + Sync` (hosts sit in a plain bevy `Resource`).
/// The genuinely correct fix is a `NonSend` plugin variant in the runtime
/// crate (the trait doc calls this out) - but that crate is out of scope for
/// this backend, so we assert the bound here instead.
///
/// The assertion is sound because Lumen only ever touches this VM through
/// `&mut CandelaHost`: bevy hands a `Resource` out under exclusive access, so the
/// embedded `Rc`s are never aliased across threads. Every `&self`
/// [`ScriptHost`] method deliberately reads only the `Arc`-guarded
/// [`Registries`] (which are truly `Send + Sync`) and never this field, so a
/// shared `&CandelaHost` never reaches the `Rc`s.
struct CandelaVm {
    engine: candela::Engine,
    program: Option<candela::Program>,
}

// SAFETY: see the `CandelaVm` doc comment. The inner candela state is only accessed
// under exclusive `&mut CandelaHost`; no `&self` path reaches it.
unsafe impl Send for CandelaVm {}
// SAFETY: see the `CandelaVm` doc comment.
unsafe impl Sync for CandelaVm {}

/// A candela [`ScriptHost`]: compiles + runs candela programs and exposes the
/// host-neutral registries the generic runtime drives.
#[derive(Resource)]
pub struct CandelaHost {
    vm: CandelaVm,
    registries: Registries,
    /// The currently-loaded program as candela was handed it, with the uri it
    /// was compiled under, kept so a `Diagnostic` raised once the program is
    /// running can be resolved back against the text its byte span indexes.
    prepared: prelude::PreparedSource,
    uri: String,
    /// The [`ScriptFn`]s an embedder registered, kept so `compile_check` can
    /// replay them into the scratch engine it builds and the namespace
    /// declarations can be synthesized from their signatures.
    script_fns: ScriptFnStore,
    /// `.cdl` sources plugins ship with their namespaces, spliced ahead of the
    /// app's own program.
    wrappers: Vec<(String, String)>,
    /// Where a `dylib "..."` import looks for its library: the app's `lib/`.
    library_dir: Option<PathBuf>,
    /// Script libraries the app depends on, as the name a script imports
    /// under and the directory the `.cdl` files sit in. A registry package on
    /// the `candela` platform arrives here.
    import_roots: Vec<(String, PathBuf)>,
    /// The flags a script's `@cfg(...)` conditions are true for. Every compile
    /// this host runs reads them: a live load, a check, and a bytecode build.
    /// Kept as names because candela's `Cfg` is not `Send`.
    cfg_flags: Vec<String>,
}

impl Default for CandelaHost {
    fn default() -> Self {
        Self::new()
    }
}

impl CandelaHost {
    /// Construct a fresh host with the `lumen` builtins registered and no
    /// program loaded.
    #[must_use]
    pub fn new() -> Self {
        let registries = Registries::default();
        let engine = build_engine(&registries, &[], candela::Cfg::new());
        Self {
            vm: CandelaVm {
                engine,
                program: None,
            },
            registries,
            prepared: prelude::PreparedSource::default(),
            uri: String::new(),
            script_fns: ScriptFnStore::default(),
            wrappers: Vec::new(),
            library_dir: None,
            import_roots: Vec::new(),
            cfg_flags: Vec::new(),
        }
    }

    /// Turn on `flags` for every compile this host runs, so `@cfg(flag)`
    /// holds for each of them and a condition naming anything else does not.
    ///
    /// The host gives no flag a meaning; the embedder names the set for the
    /// target it compiles for, and passes the same set to every compile of
    /// that target. A later call replaces the set.
    pub fn set_cfg_flags<S: AsRef<str>>(&mut self, flags: impl IntoIterator<Item = S>) {
        self.cfg_flags = flags.into_iter().map(|f| f.as_ref().to_owned()).collect();
        // `with_cfg` consumes the engine and keeps what was registered on it,
        // so the host's own functions and an embedder's survive the swap.
        let engine = std::mem::replace(&mut self.vm.engine, candela::Engine::new());
        self.vm.engine = engine.with_cfg(self.cfg());
    }

    /// The flags as the configuration candela reads.
    fn cfg(&self) -> candela::Cfg {
        self.cfg_flags.iter().collect()
    }

    /// Point every `dylib "..."` import at `dir`, the app's `lib/`.
    ///
    /// Unset, a library is looked for beside the file that imports it, which
    /// under the `src/` layout is the script directory rather than the one an
    /// app's `[[hooks]]` build its libraries into.
    pub fn set_library_dir(&mut self, dir: impl Into<PathBuf>) {
        self.library_dir = Some(dir.into());
    }

    /// Let a script `import` from `dir` under `name`, which is what a script
    /// library the app depends on becomes.
    ///
    /// Roots are declared before the engine compiles anything, so this
    /// rebuilds the engine with the root in place. Registration a host did
    /// itself is replayed; an embedder's own `engine_mut` additions are not,
    /// so name every root before reaching for that.
    pub fn add_import_root(&mut self, name: impl Into<String>, dir: impl Into<PathBuf>) {
        self.import_roots.push((name.into(), dir.into()));
        self.vm.engine = build_engine(&self.registries, &self.import_roots, self.cfg());
    }

    /// Name the library directories for the span of a compile.
    fn library_dir(&self) -> LibraryDir {
        LibraryDir::set(self.library_dir.iter().cloned().collect())
    }

    /// Where imports read from, for the paths that have no engine to ask.
    fn resolver(&self) -> candela::ImportResolver {
        let mut resolver = candela::ImportResolver::new();
        for (name, dir) in &self.import_roots {
            let entry = crate::package_entry::of(dir);
            resolver.add_root(name, dir.clone(), entry);
        }
        resolver
    }

    /// Mutable access to the inner candela [`Engine`](candela::Engine) so an
    /// embedder can register additional host functions (theme / navigation /
    /// FFI hooks) under their own namespace BEFORE the script source is
    /// compiled. Lumen itself only registers the UI/script primitives. Mirrors
    /// `LuaHost::lua_mut` / `RhaiHost::engine_mut`.
    pub fn engine_mut(&mut self) -> &mut candela::Engine {
        &mut self.vm.engine
    }

    /// Record what `source` declares, so the `lmn!` expander can map a
    /// component's props onto the function it names. Every compile path calls
    /// this on the source it is about to hand candela.
    fn index_source(&self, source: &str) {
        *self.registries.fn_index.lock().unwrap() = lmn::FnIndex::scan(source);
    }

    /// Put the prelude, the synthesized namespace declarations, and any plugin
    /// wrappers in front of `source`.
    fn prepare(&self, source: &str) -> prelude::PreparedSource {
        prelude::prepare(
            source,
            &self.namespace_blocks(),
            &self.wrappers,
            &self.prelude_extras(),
        )
    }

    /// Declaration lines for the functions an embedder registered under the
    /// prelude's own `lumen` namespace: what a runtime module contributes to
    /// the builtin surface. `prelude::prepare` folds them into the prelude's
    /// `host "lumen"` block, because candela resolves a namespace against its
    /// first block only.
    fn prelude_extras(&self) -> Vec<String> {
        let fns: Vec<ScriptFn> = self
            .script_fns
            .iter()
            .filter(|f| declare::namespace(f) == lumen_candela_host::host_fns::HOST_NAMESPACE)
            .cloned()
            .collect();
        let mut lines = declare::struct_declarations(&fns);
        lines.extend(fns.iter().map(declare::declaration));
        lines
    }

    /// One folded `host "<ns>" { .. }` block per namespace an embedder
    /// registered functions under.
    ///
    /// This is what lets a script call a plugin function without declaring it:
    /// candela resolves a host call through a declaration, and the host knows
    /// every signature it bound.
    fn namespace_blocks(&self) -> Vec<(String, String)> {
        let mut blocks: Vec<(String, Vec<ScriptFn>)> = Vec::new();
        for f in self.script_fns.iter() {
            let ns = declare::namespace(f).to_string();
            // The `lumen` namespace is the prelude's; a registration under it
            // rides `prelude_extras` into the prelude's own block instead.
            if ns == lumen_candela_host::host_fns::HOST_NAMESPACE {
                continue;
            }
            match blocks.iter_mut().find(|(name, _)| *name == ns) {
                Some((_, fns)) => fns.push(f.clone()),
                None => blocks.push((ns, vec![f.clone()])),
            }
        }
        blocks
            .into_iter()
            .map(|(ns, fns)| {
                let block = declare::one_line_block(&ns, &fns);
                (ns, block)
            })
            .collect()
    }

    /// Map a candela compile-phase [`Diagnostic`](candela::Diagnostic) to the
    /// structured [`ScriptError::Compile`], resolving `(line, col)` against the
    /// author's own source.
    fn compile_error(
        &self,
        prepared: &prelude::PreparedSource,
        d: &candela::Diagnostic,
        uri: &str,
    ) -> ScriptError {
        let at = prepared.locate(d.span.start);
        let message = diagnose::explain(prepared, uri, d).unwrap_or_else(|| d.message.clone());
        match at.wrapper {
            // A wrapper is the plugin's source, not the app's, so the plugin
            // is what the message has to name.
            Some(ns) => ScriptError::Compile {
                uri: format!("{uri} (plugin namespace `{ns}`)"),
                line: at.line,
                col: at.col,
                message,
            },
            None => ScriptError::Compile {
                uri: uri.to_owned(),
                line: at.line,
                col: at.col,
                message,
            },
        }
    }

    /// Compile `source` to the `.cdlb` bytecode image a compiler-free runtime
    /// loads, folding in the same namespace blocks [`Self::prepare`] gives
    /// [`ScriptHost::load`] and [`ScriptHost::compile_check`].
    ///
    /// A function registered through [`ScriptHost::register_script_fn`]
    /// before this call is declared in the image exactly as it is for a live
    /// compile: an app calling a module or plugin function through it needs
    /// no hand-written `host "<ns>" { .. }` block of its own, and the
    /// artifact host binds the declaration by name once the same
    /// registration happens again ahead of the image's own load. A function
    /// nothing ever registered stays opt-in, as it already is for a live
    /// compile: the call site compiles, and the function that makes it is
    /// left out of the image.
    ///
    /// This is the ahead-of-time counterpart to
    /// [`compile_check`](ScriptHost::compile_check): same source, same
    /// prelude, same fold, same diagnostics, but the product is an image
    /// rather than a verdict. A build step calls it so a shipped app carries
    /// the compiled program beside its source, and a host that links
    /// `candela-vm` without the compiler has something to run.
    ///
    /// The image binds its `host "..." { ... }` declarations by name at
    /// load, so the runtime that loads it registers the same closures this
    /// host does or the load fails naming what is missing.
    ///
    /// What comes back beside the image is every warning the compile raised,
    /// one line each, for the caller to print on its own channel; candela
    /// prints none of them itself. A function with a bare parameter is one
    /// line naming every such parameter, however many warnings candela raised
    /// for it.
    ///
    /// # Errors
    ///
    /// [`ScriptError::Compile`] when the program does not compile, carrying
    /// the line and column in the user's own source, and
    /// [`ScriptError::Runtime`] when a compiled program cannot be
    /// serialized.
    pub fn compile_bytecode(
        &self,
        source: &str,
        uri: &str,
    ) -> Result<(Vec<u8>, Vec<String>), ScriptError> {
        let prepared = self.prepare(source);
        // `build_bytecode` is a free function with no engine behind it, so the
        // `lmn!` expander comes from an environment installed for this compile.
        let mut macros = candela::macros::MacroEnv::new();
        macros.register(
            lmn::MACRO_NAME,
            lmn_expander(Arc::new(Mutex::new(lmn::FnIndex::scan(&prepared.text)))),
        );
        let _library_dir = self.library_dir();
        // The ahead-of-time build has no engine behind it either, so the
        // import roots the engine carries are spelled out for it: an artifact
        // is built from the same sources a run from source compiles, and the
        // packages it imports have to resolve the same way.
        let resolver = self.resolver();
        // candela reports a compile error by unwinding into the diagnostic
        // sink `collect_diagnostic` installs. Without the sink the same error
        // ends the process, which a build tool must not do to the shell it
        // was run from.
        // No engine carries the flags here either, so the compile runs inside
        // the host's configuration.
        let (image, warnings) = self
            .cfg()
            .scope(|| {
                macros.scope(|| {
                    candela::collect_diagnostic(|| {
                        candela::collect_warnings(|| {
                            candela::build_bytecode(prepared.text.clone(), uri, &resolver)
                        })
                    })
                })
            })
            .map_err(|d| self.compile_error(&prepared, &d, uri))?;
        let image = image.map_err(ScriptError::Runtime)?;
        Ok((image, compile_warnings::relay(&prepared, uri, &warnings)))
    }

    /// What a diagnostic raised by the running program should say.
    ///
    /// candela compiles a function it cannot type from that function's own
    /// declaration on the first call that reaches it, so a resolution failure
    /// in a handler with a bare parameter surfaces here rather than at load.
    /// The message is candela's own unless the host can name the symbol that
    /// failed to resolve.
    fn runtime_message(&self, d: &candela::Diagnostic) -> String {
        diagnose::explain(&self.prepared, &self.uri, d).unwrap_or_else(|| d.message.clone())
    }

    /// One call into the loaded program, with a panic out of the VM contained
    /// and the program dropped after it. [`lumen_candela_host::vm_panic`] says why a panic
    /// costs the program; the artifact host contains its calls the same way.
    ///
    /// Returns `None` when no program is loaded.
    fn vm_call(
        &mut self,
        fn_name: &str,
        args: &[Value],
    ) -> Option<Result<Value, candela::Diagnostic>> {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let program = self.vm.program.as_mut()?;
        match catch_unwind(AssertUnwindSafe(|| program.call(fn_name, args))) {
            Ok(outcome) => Some(outcome),
            Err(payload) => {
                self.vm.program = None;
                Some(Err(vm_panic::vm_panic_diagnostic(
                    fn_name,
                    payload.as_ref(),
                )))
            }
        }
    }
}

/// Build an [`Engine`](candela::Engine) carrying the whole builtin surface,
/// each closure closing over `r`'s registries.
/// The `lmn!` expander: a markup block becomes the candela call that
/// instantiates it, against whatever `index` last recorded.
fn lmn_expander(
    index: Arc<Mutex<lmn::FnIndex>>,
) -> impl Fn(&str) -> Result<String, candela::macros::MacroError> + 'static {
    move |body: &str| {
        let index = index.lock().unwrap();
        lmn::expand(body, &index).map_err(|e| candela::macros::MacroError::at(e.message, e.offset))
    }
}

/// Whether candela can compile the declaration this function would be given.
///
/// [`CandelaHost::namespace_blocks`] writes a `host "<ns>" { .. }` block for
/// every namespace an embedder registered under and
/// [`prelude::prepare`] puts it in front of the app's own source. A namespace
/// or a name the grammar rejects (a hyphen, a quote, a keyword, the empty
/// string) fails that compile, and the app author reads the error against a
/// line they never wrote. Compiling the one block on its own answers the
/// question before anything is bound.
///
/// The scratch engine carries no Lumen builtins; the block names one function
/// and it is registered here, so nothing else has to resolve.
fn check_declarable(f: &ScriptFn) -> Result<(), ScriptError> {
    let ns = declare::namespace(f);
    let block = declare::one_line_block(ns, std::slice::from_ref(f));
    let scratch = Registries::default();
    let mut engine = candela::Engine::new();
    register_script_fn(&mut Sink(&mut engine), &scratch, f);
    engine
        .compile(&format!("{block}\nfn main() {{}}\n"), "<declaration>")
        .map(|_| ())
        .map_err(|d| {
            ScriptError::compile(format!(
                "candela cannot declare `{}::{}`: {}",
                ns, f.name, d.message
            ))
        })
}

/// A fresh engine with the Lumen builtins, the `lmn!` macro, one import root
/// per script library the app depends on, and the `@cfg(...)` flags `cfg`
/// turns on.
fn build_engine(
    r: &Registries,
    import_roots: &[(String, PathBuf)],
    cfg: candela::Cfg,
) -> candela::Engine {
    let mut engine = candela::Engine::new().with_cfg(cfg);
    for (name, dir) in import_roots {
        engine = engine.with_import_root(name, dir);
    }
    register_lumen_host_fns(&mut Sink(&mut engine), r);
    engine.register_macro(lmn::MACRO_NAME, lmn_expander(r.fn_index.clone()));
    engine
}

impl ScriptHost for CandelaHost {
    // `lmn!` is candela's macro, so a component marker in the tree names a
    // function in this program and no other host should answer for it.
    const FILLS_COMPONENTS: bool = true;

    /// candela has no first-class closure value (higher-order calls inline by
    /// symbol at compile time), so a derivation body is modeled by the script
    /// function's *name*. `derive(name, deps, f)` passes `f` as that name, and
    /// [`Self::call_closure`] re-invokes it via [`candela::Program::call`].
    type Closure = String;

    /// What the check reaches: [`candela::Engine::compile`] compiles every
    /// body `main` reaches and then an entry point for every function in the
    /// app's own source that annotates all of its parameters, at those
    /// declared types (a function an imported script library declares is left
    /// to the call that reaches it, whatever it annotates). A handler is
    /// the second kind, since nothing in the script calls it, so a body error
    /// in one fails the check instead of waiting for the event that runs it
    /// (#191). A function with a bare parameter has no type to compile
    /// against and stays with the call that reaches it.
    fn compile_check(&self, source: &str, uri: &str) -> Result<(), ScriptError> {
        // Compile against a throwaway engine + registries: candela's `compile`
        // runs `main` once (module instantiation), so checking on the live
        // engine would leak that run's commands into the real sink. A scratch
        // engine keeps the check side-effect free, matching the trait contract.
        let scratch = Registries::default();
        // The scratch engine carries the same import roots as the live one:
        // what the check accepts has to be what the app compiles, and an app
        // that imports a script library is exactly what would differ.
        // The same flags too, so the check drops the code the compile drops.
        let mut engine = build_engine(&scratch, &self.import_roots, self.cfg());
        // Replay the embedder's registrations. candela binds every `host` block
        // while it compiles, so a source that declares `host "native" { .. }`
        // does not check against an engine carrying only Lumen's own builtins:
        // the check would fail on an app that runs.
        for f in self.script_fns.iter() {
            register_script_fn(&mut Sink(&mut engine), &scratch, f);
        }
        // Prepare the source exactly as `load` does, so what the check accepts
        // is what the app runs.
        let prepared = self.prepare(source);
        *scratch.fn_index.lock().unwrap() = lmn::FnIndex::scan(&prepared.text);
        // A check opens no native library: a `dylib "..."` block is read as a
        // `host` block and its functions are bound to stubs, so an app whose
        // library a build hook produces checks before that hook has ever run.
        // The text keeps every byte offset, so `prepared` still resolves a
        // diagnostic's span. This is the app's own script; candela reads an
        // imported file from disk itself, so a block in one still loads its
        // library. See [`crate::dylib_check`].
        let (as_host, stubs) = dylib_check::as_host_blocks(&prepared.text);
        dylib_check::register_stubs(&mut Sink(&mut engine), stubs);
        let text = as_host.as_deref().unwrap_or(&prepared.text);
        // A block naming its library by path keeps loading it, and so does one
        // in a file the script imports, so the search path is still named
        // here.
        let _library_dir = self.library_dir();
        engine
            .compile(text, uri)
            .map(|_| ())
            .map_err(|d| self.compile_error(&prepared, &d, uri))
    }

    fn load(&mut self, source: &str, uri: &str) -> Result<(), ScriptError> {
        let prepared = self.prepare(source);
        self.index_source(&prepared.text);
        let _library_dir = self.library_dir();
        lumen_candela_host::events::bind_to_app();
        let program = self
            .vm
            .engine
            .compile(&prepared.text, uri)
            .map_err(|d| self.compile_error(&prepared, &d, uri))?;
        self.prepared = prepared;
        self.uri = uri.to_owned();
        self.vm.program = Some(program);
        Ok(())
    }

    fn replace(&mut self, source: &str, uri: &str) -> Result<(), ScriptError> {
        // Compile first (no live state touched on a parse error), then swap.
        // Snapshot + clear the registries so the re-run of `main` that
        // compilation performs repopulates them from the new source, with full
        // rollback on failure. The signal mirror is preserved across the swap.
        let prior_handlers = self.registries.handlers.read().unwrap().clone();
        let prior_event_handlers = self.registries.event_handlers.read().unwrap().clone();
        let prior_bindings = lumen_script::event::take_host_bindings();
        self.registries.handlers.write().unwrap().clear();
        self.registries.event_handlers.write().unwrap().clear();

        let prepared = self.prepare(source);
        self.index_source(&prepared.text);
        let _library_dir = self.library_dir();
        lumen_candela_host::events::bind_to_app();
        match self.vm.engine.compile(&prepared.text, uri) {
            Ok(program) => {
                self.prepared = prepared;
                self.uri = uri.to_owned();
                self.vm.program = Some(program);
                // Merge the snapshot back under the new registrations. candela
                // has no top level beyond `main`, and apps bind from
                // `on_start`, which the runtime fires once at app construction
                // and never re-fires; without the merge the handler map would
                // come back empty and every click would reach nothing.
                lumen_script::carry_forward(
                    &mut self.registries.handlers.write().unwrap(),
                    prior_handlers,
                );
                let dropped = lumen_script::event::restore_host_bindings(prior_bindings);
                let mut events = self.registries.event_handlers.write().unwrap();
                lumen_script::carry_forward(&mut events, prior_event_handlers);
                for token in dropped {
                    events.remove(&token);
                }
                Ok(())
            }
            Err(d) => {
                *self.registries.handlers.write().unwrap() = prior_handlers;
                *self.registries.event_handlers.write().unwrap() = prior_event_handlers;
                lumen_script::event::clear_host_bindings();
                lumen_script::event::restore_host_bindings(prior_bindings);
                Err(self.compile_error(&prepared, &d, uri))
            }
        }
    }

    fn reset(&mut self) {
        self.vm.program = None;
        self.prepared = prelude::PreparedSource::default();
        self.uri.clear();
        self.registries.reset();
    }

    fn call(&mut self, fn_name: &str, args: &[ScriptValue]) -> Result<CallOutcome, CallFailure> {
        let kargs: Vec<Value> = args.iter().map(script_value_to_candela).collect();
        let mut runtime_err: Option<ScriptError> = None;
        let mut ret: Option<ScriptValue> = None;

        if let Some(outcome) = self.vm_call(fn_name, &kargs) {
            match outcome {
                Ok(value) => ret = Some(candela_value_to_script(&value)),
                // A missing function is silent success - the runtime probes
                // optional handlers (`on_start`, `on_click`, ...) and treats a
                // miss as `found: false`. candela reports it as an
                // `unknown_function` compile diagnostic naming the callee.
                Err(d) if d.code == "unknown_function" && d.message.contains(fn_name) => {}
                Err(d) => runtime_err = Some(ScriptError::Runtime(self.runtime_message(&d))),
            }
        }

        // Drain on a miss and on an error too: what the function queued before
        // it raised still applies.
        let commands = self.registries.drain();
        if let Some(error) = runtime_err {
            return Err(CallFailure { error, commands });
        }
        Ok(CallOutcome {
            commands,
            found: ret.is_some(),
            ret,
        })
    }

    fn dispatch_queued(&mut self) -> Result<CallOutcome, CallFailure> {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let mut error: Option<ScriptError> = None;
        if let Some(program) = self.vm.program.as_mut() {
            let ran = catch_unwind(AssertUnwindSafe(|| {
                lumen_candela_host::events::drain(|budget| program.dispatch_events(budget))
            }));
            match ran {
                Ok(Ok(())) => {}
                Ok(Err(d)) => error = Some(ScriptError::Runtime(self.runtime_message(&d))),
                Err(payload) => {
                    self.vm.program = None;
                    let d = vm_panic::vm_panic_diagnostic("an event handler", payload.as_ref());
                    error = Some(ScriptError::Runtime(self.runtime_message(&d)));
                }
            }
        }
        let commands = self.registries.drain();
        match error {
            Some(error) => Err(CallFailure { error, commands }),
            None => Ok(CallOutcome {
                commands,
                ret: None,
                found: false,
            }),
        }
    }

    fn call_closure(
        &mut self,
        closure: &Self::Closure,
        args: &[ScriptValue],
    ) -> Result<ScriptValue, ScriptError> {
        let kargs: Vec<Value> = args.iter().map(script_value_to_candela).collect();
        self.vm_call(closure, &kargs)
            .ok_or_else(|| ScriptError::Runtime("no candela program loaded".to_owned()))?
            .map(|v| candela_value_to_script(&v))
            .map_err(|d| ScriptError::Runtime(self.runtime_message(&d)))
    }

    fn dispatch_event_handler(&mut self, token: u64) -> Result<bool, ScriptError> {
        let Some(name) = self.registries.event_handler(token) else {
            return Ok(false);
        };
        // The handler receives the event id (the token); its `event_*`
        // accessors read the current-event cell. Commands it queues drain
        // through the normal sink path.
        let arg = [Value::Int(token as i64)];
        match self.vm_call(&name, &arg) {
            None => Ok(false),
            Some(Ok(_)) => Ok(true),
            Some(Err(d)) if d.code == "unknown_function" && d.message.contains(&name) => Ok(false),
            Some(Err(d)) => Err(ScriptError::Runtime(self.runtime_message(&d))),
        }
    }

    fn drop_event_handler(&mut self, token: u64) {
        self.registries.drop_event_handler(token);
    }

    fn drain_commands(&mut self) -> Vec<ScriptCommand> {
        self.registries.drain()
    }

    fn push_commands(&mut self, cmds: Vec<ScriptCommand>) {
        self.registries.push_front(cmds);
    }

    fn mirror_get(&self, name: &str) -> Option<ScriptValue> {
        self.registries.mirror_get(name)
    }

    fn mirror_set(&mut self, name: &str, value: ScriptValue) {
        self.registries.mirror_set(name, value);
    }

    fn mirror_sync_str(&mut self, name: &str, value: &str) {
        self.registries.mirror_sync_str(name, value);
    }

    fn handler_for(&self, event: &str, key: &str) -> Option<String> {
        self.registries.handler_for(event, key)
    }

    fn derivations_matching(
        &self,
        dirty: &HashSet<&str>,
        pending: &HashSet<String>,
    ) -> Vec<(String, Vec<String>, Self::Closure)> {
        self.registries.derivations_matching(dirty, pending)
    }

    fn pending_initial(&self) -> HashSet<String> {
        self.registries.pending_initial()
    }

    fn clear_pending(&mut self, evaluated: &[String]) {
        self.registries.clear_pending(evaluated);
    }

    fn register_script_fn(&mut self, f: &ScriptFn) -> Result<(), ScriptError> {
        check_declarable(f)?;
        // candela host fns are registered before `compile`; the variadic
        // registration hands the closure a `&[Value]` slice of any length, so
        // one registration serves any arity (like the Lua host). The script
        // declares it in a `host "<ns>" { ... }` block with a `...` arg list
        // and calls it as `<ns>::<name>(...)`.
        register_script_fn(&mut Sink(&mut self.vm.engine), &self.registries, f);
        self.script_fns.record(f);
        Ok(())
    }

    fn add_prelude(&mut self, ns: &str, source: &str) {
        self.wrappers.push((ns.to_owned(), source.to_owned()));
    }

    fn lang(&self) -> &'static str {
        "candela"
    }

    fn builtins(&self) -> &'static [lumen_script::BuiltinFn] {
        lumen_candela_host::BUILTINS
    }
}

/// [`ScriptContext`] borrowing the live [`CandelaHost`] state, mirroring the Rhai
/// host's `RhaiScriptContext`. Reads + writes flow through the same signal
/// mirror the script side sees. Array writes build the `SetArray` command
/// host-side (no candela marshalling), so they work despite the scalar boundary.
pub struct CandelaScriptContext<'a> {
    host: &'a mut CandelaHost,
}

impl<'a> CandelaScriptContext<'a> {
    /// Borrow a context over `host`.
    #[must_use]
    pub fn new(host: &'a mut CandelaHost) -> Self {
        Self { host }
    }
}

impl ScriptContext for CandelaScriptContext<'_> {
    fn get(&self, name: &str) -> Option<ScriptValue> {
        self.host.registries.mirror_get(name)
    }

    fn set(&mut self, name: &str, value: ScriptValue) {
        self.host.registries.set_signal(name, value);
    }

    fn array_push(&mut self, name: &str, value: ScriptValue) {
        let mut next = self.host.registries.array_items(name);
        next.push(value);
        self.host.registries.set_array(name, next);
    }

    fn array_clear(&mut self, name: &str) {
        self.host.registries.set_array(name, Vec::new());
    }
}

// -----------------------------------------------------------------------------
// Plugin
// -----------------------------------------------------------------------------

/// A single `candela::Engine` extension callback; aliased to keep clippy's
/// `type_complexity` lint quiet (mirrors `lumen-lua`'s `LuaExtension`).
type CandelaExtension = Box<dyn FnOnce(&mut candela::Engine) + Send + 'static>;

/// Plugin: build a [`CandelaHost`], apply embedder extensions, and delegate to the
/// host-generic [`ScriptPlugin`](lumen_script::ScriptPlugin) - which
/// loads the source (stderr banner + `ScriptLoadFailure` on failure), fires
/// `on_start`, installs the host resource, and registers the full dispatcher /
/// derivation / timer / fetch system set.
///
/// Selectable alternative to `lumen_script_rhai::ScriptRhaiPlugin` /
/// `lumen_script_lua::ScriptLuaPlugin`; identical shape so an embedder swaps one
/// for the other.
pub struct ScriptCandelaPlugin {
    /// Inline candela source loaded on app start.
    pub source: String,
    /// Source URI reported in compile errors. Defaults to `<inline>`; set it to
    /// the entry file path so an error names a file the author wrote.
    pub uri: Option<String>,
    /// Where each piece of the source was read from, so a compile error names
    /// the script file and line.
    pub source_map: lumen_script::SourceMap,
    /// Where a `dylib "..."` import looks for its library: the app's `lib/`.
    pub library_dir: Option<PathBuf>,
    /// Script libraries the app depends on, as the name a script imports
    /// under and the directory holding its `.cdl` files.
    pub import_roots: Vec<(String, PathBuf)>,
    /// The flags a script's `@cfg(...)` conditions are true for.
    pub cfg_flags: Vec<String>,
    /// Extension callbacks invoked on the inner `candela::Engine` after Lumen's
    /// built-in `host "lumen" { ... }` registrations but before the script is
    /// compiled. Use this to register app-specific host functions (`page()`,
    /// theme, FFI, OS APIs) that the script declares in its own `host` block.
    pub extensions: Vec<CandelaExtension>,
}

impl ScriptCandelaPlugin {
    /// Wrap a source string.
    #[must_use]
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            uri: None,
            source_map: lumen_script::SourceMap::default(),
            library_dir: None,
            import_roots: Vec::new(),
            cfg_flags: Vec::new(),
            extensions: Vec::new(),
        }
    }

    /// Compile the app's scripts with `flags` on, so `@cfg(flag)` holds for
    /// each. See [`CandelaHost::set_cfg_flags`].
    #[must_use]
    pub fn with_cfg_flags<S: AsRef<str>>(mut self, flags: impl IntoIterator<Item = S>) -> Self {
        self.cfg_flags = flags.into_iter().map(|f| f.as_ref().to_owned()).collect();
        self
    }

    /// Let the app's scripts `import` the script libraries in `roots`, each
    /// under the name it was declared by.
    #[must_use]
    pub fn with_import_roots(mut self, roots: Vec<(String, PathBuf)>) -> Self {
        self.import_roots = roots;
        self
    }

    /// Set the source URI (typically the entry file path). Reported in compile
    /// errors.
    #[must_use]
    pub fn with_uri(mut self, uri: impl Into<String>) -> Self {
        self.uri = Some(uri.into());
        self
    }

    /// Say where each piece of the source was read from, so a compile error
    /// names the script file and line instead of the URI.
    #[must_use]
    pub fn with_source_map(mut self, map: lumen_script::SourceMap) -> Self {
        self.source_map = map;
        self
    }

    /// Set the directory a `dylib "..."` import resolves its library in, so a
    /// bare `dylib "margin_md"` finds `lib/libmargin_md.so` at the app root.
    #[must_use]
    pub fn with_library_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.library_dir = Some(dir.into());
        self
    }

    /// Register a callback that runs on the inner `candela::Engine` before the
    /// script compiles. Lets the embedding binary register extra host functions
    /// without forking the framework crate.
    #[must_use]
    pub fn with_extension<F>(mut self, f: F) -> Self
    where
        F: FnOnce(&mut candela::Engine) + Send + 'static,
    {
        self.extensions.push(Box::new(f));
        self
    }
}

impl Plugin for ScriptCandelaPlugin {
    fn build(self, app: &mut App) {
        let mut host = CandelaHost::new();
        if let Some(dir) = self.library_dir {
            host.set_library_dir(dir);
        }
        // Roots first: each one rebuilds the engine, which would drop an
        // extension registered before it.
        for (name, dir) in self.import_roots {
            host.add_import_root(name, dir);
        }
        host.set_cfg_flags(&self.cfg_flags);
        for ext in self.extensions {
            ext(host.engine_mut());
        }
        let mut plugin = ScriptPlugin::new(host, self.source).with_source_map(self.source_map);
        if let Some(uri) = self.uri {
            plugin = plugin.with_uri(uri);
        }
        plugin.build(app);
    }
}
