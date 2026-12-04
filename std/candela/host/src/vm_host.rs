//! The artifact candela host: runs a precompiled `.cdlb` image through
//! `candela-vm`, with no compiler in the process.
//!
//! Same builtins as [`crate::engine_host`], same registries, same command
//! sink; the difference is where the program comes from. The image records the
//! `host "lumen" { ... }` declarations it made, and
//! [`register_lumen_host_fns`] fills a registry that binds them by name at
//! load. An unregistered or mis-shaped builtin is reported before a single
//! instruction runs, so a broken artifact surfaces as a load failure rather
//! than a crash mid-call.
//!
//! What the compiler carried and this host does not: source compilation, hot
//! reload, and `lumenc check`. [`ScriptHost::replace`] and
//! [`ScriptHost::compile_check`] report that rather than pretending to work.
//! Only functions the artifact exports are callable; a function is exported
//! when it is defined in the built file, is not `main`, and annotates every
//! parameter.

use std::collections::HashSet;
use std::path::PathBuf;

use bevy_ecs::prelude::*;
use candela_vm::{CallError, HostRegistry, RuntimeProgram, Value, load_program};
use lumen_core::prelude::{App, Plugin};
use lumen_core::warn_line;
use lumen_script::{
    CallFailure, CallOutcome, ScriptCommand, ScriptError, ScriptFn, ScriptFnStore, ScriptHost,
    ScriptPlugin, ScriptValue,
};

use crate::host_fns::{Registries, register_lumen_host_fns, register_script_fn};
use crate::library_dir::LibraryDir;
use crate::value::{candela_value_to_script, script_value_to_candela};
use crate::vm_panic;

/// The registry awaiting a load, and the program once loaded, behind a
/// hand-checked `Send`/`Sync` boundary.
///
/// # Safety discipline
///
/// A `HostRegistry` holds `Rc<dyn Fn>` dispatchers and a `RuntimeProgram` holds
/// the VM's heap pools, so both are `!Send`/`!Sync`, while [`ScriptHost`]
/// requires `Send + Sync` because a host sits in a plain bevy `Resource`. The
/// assertion is sound for the same reason it is on the compiler host: Lumen
/// only mutates this state through `&mut CandelaVmHost`, which bevy hands out
/// under exclusive access, and no `&self` method reaches `vm`. [`CandelaVmHost::exports`]
/// is the one export a `Res<CandelaVmHost>` system could call; it reads
/// [`CandelaVmHost::exported_names`], a plain `Vec<String>` cached from `vm.program`
/// when [`ScriptHost::load`] and [`ScriptHost::reset`] already hold `&mut self`,
/// not `vm` itself. Every other `&self` method reads the `Arc`-guarded
/// [`Registries`]. This is stronger than the same assertion on the compiler
/// host, because the browser target this host exists for is single-threaded
/// outright.
struct VmState {
    registry: Option<HostRegistry>,
    program: Option<RuntimeProgram>,
}

// SAFETY: see the `VmState` doc comment. The inner candela state is only
// accessed under exclusive `&mut CandelaVmHost`; no `&self` path reaches it.
unsafe impl Send for VmState {}
// SAFETY: see the `VmState` doc comment.
unsafe impl Sync for VmState {}

/// The names a `.cdlb` image can be called by.
///
/// The image is loaded and nothing in it is run, so this is safe to ask at
/// build time: a build tool has to know what an app will and will not be able
/// to call before it ships the app, and the export table is the answer.
///
/// `fns` are bound beside the builtins, the way the runtime that loads the
/// image binds what an app registered; none of them is called.
///
/// # Errors
///
/// The bytes are not a `.cdlb` image this runtime can load, or the image
/// declares a function nothing here answers for.
pub fn image_exports(image: &[u8], fns: &[ScriptFn]) -> Result<Vec<String>, ScriptError> {
    let registries = Registries::default();
    let mut registry = HostRegistry::new();
    register_lumen_host_fns(&mut registry, &registries);
    for f in fns {
        register_script_fn(&mut registry, &registries, f);
    }
    let program =
        load_program(image, &registry).map_err(|e| ScriptError::Runtime(e.to_string()))?;
    let mut names: Vec<String> = program.exports().map(str::to_owned).collect();
    names.sort();
    Ok(names)
}

/// A candela [`ScriptHost`] that runs a `.cdlb` image on `candela-vm`.
#[derive(Resource)]
pub struct CandelaVmHost {
    vm: VmState,
    registries: Registries,
    /// The image to load. Held rather than loaded at construction so a load
    /// failure is reported through [`ScriptHost::load`], the one place the
    /// generic plugin already turns a failure into a `ScriptLoadFailure` the
    /// embedder can show.
    image: Vec<u8>,
    /// The [`ScriptFn`]s an embedder registered. `candela-vm` binds them when
    /// the image loads, so the store only has something to put back when a
    /// reset happens before that.
    script_fns: ScriptFnStore,
    /// Where a `dylib "..."` recipe recorded in the image re-opens its library:
    /// the app's `lib/`.
    library_dir: Option<PathBuf>,
    /// The loaded program's export names, cached by [`ScriptHost::load`] and
    /// cleared by [`ScriptHost::reset`]. [`Self::exports`] reads this instead
    /// of `vm.program`, so it stays a plain `Send + Sync` read even though
    /// `vm` is not; see the `VmState` doc comment.
    exported_names: Vec<String>,
}

impl CandelaVmHost {
    /// Construct a host over the `.cdlb` bytes `image`, with the `lumen`
    /// builtins registered and nothing loaded yet.
    #[must_use]
    pub fn new(image: Vec<u8>) -> Self {
        let registries = Registries::default();
        let mut registry = HostRegistry::new();
        register_lumen_host_fns(&mut registry, &registries);
        Self {
            vm: VmState {
                registry: Some(registry),
                program: None,
            },
            registries,
            image,
            script_fns: ScriptFnStore::default(),
            library_dir: None,
            exported_names: Vec::new(),
        }
    }

    /// Point the image's `dylib` recipes at `dir`, the app's `lib/`.
    ///
    /// A `.cdlb` records a library by name rather than by location, so the
    /// directory has to be named again at load or the library has nowhere to
    /// resolve.
    pub fn set_library_dir(&mut self, dir: impl Into<PathBuf>) {
        self.library_dir = Some(dir.into());
    }

    /// Mutable access to the pending [`HostRegistry`] so an embedder can
    /// register additional host functions under its own namespace before the
    /// image loads. Mirrors `CandelaHost::engine_mut`.
    ///
    /// Returns `None` once the image has loaded: `candela-vm` binds every
    /// declaration at load, and a closure registered after that has nothing
    /// left to bind to.
    pub fn registry_mut(&mut self) -> Option<&mut HostRegistry> {
        self.vm.registry.as_mut()
    }

    /// The names of every function the loaded image exports, or an empty list
    /// before the load. Reads the cache [`ScriptHost::load`] fills, not
    /// `vm.program`: see [`Self::exported_names`].
    pub fn exports(&self) -> Vec<String> {
        self.exported_names.clone()
    }

    /// One call into the loaded image, with a panic out of the VM contained
    /// and the image dropped after it. [`crate::vm_panic`] says why a panic
    /// costs the program; the compiler host contains its calls the same way.
    ///
    /// A render server runs this host, one program per render on a worker
    /// thread, so an uncontained panic there is not one dead call but every
    /// later request answered with the same failure.
    ///
    /// The export cache goes with the program: [`Self::exports`] answers what
    /// a caller may still call, and after the drop that is nothing.
    ///
    /// Returns `None` when no image is loaded.
    fn vm_call(&mut self, fn_name: &str, args: &[Value]) -> Option<Result<Value, CallError>> {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let program = self.vm.program.as_mut()?;
        match catch_unwind(AssertUnwindSafe(|| program.call(fn_name, args))) {
            Ok(outcome) => Some(outcome),
            Err(payload) => {
                self.vm.program = None;
                self.exported_names.clear();
                Some(Err(CallError::Runtime(vm_panic::vm_panic_diagnostic(
                    fn_name,
                    payload.as_ref(),
                ))))
            }
        }
    }
}

impl ScriptHost for CandelaVmHost {
    // `lmn!` is candela's macro, so a component marker in the tree names a
    // function in this program and no other host should answer for it.
    const FILLS_COMPONENTS: bool = true;

    /// candela references a function by name, so a derivation body is the
    /// script function's name, exactly as on the compiler host.
    type Closure = String;

    fn compile_check(&self, _source: &str, uri: &str) -> Result<(), ScriptError> {
        Err(ScriptError::Runtime(format!(
            "{uri}: the candela artifact host carries no compiler; check the source with the \
             compiler host before building the .cdlb"
        )))
    }

    /// Load the image handed to [`Self::new`], binding its `host` declarations
    /// against the registered builtins and running `main`.
    ///
    /// The `source` argument is unused: an artifact host runs bytecode, and the
    /// program it runs was chosen at construction. `uri` names the image in the
    /// error.
    fn load(&mut self, _source: &str, uri: &str) -> Result<(), ScriptError> {
        let registry = self.vm.registry.take().ok_or_else(|| {
            ScriptError::Runtime(format!("{uri}: this candela artifact host already loaded"))
        })?;
        let _library_dir = LibraryDir::set(self.library_dir.iter().cloned().collect());
        crate::events::bind_to_app();
        let mut program = load_program(&self.image, &registry).map_err(|e| {
            // Put the registry back so a retry after a swapped image can bind.
            ScriptError::Compile {
                uri: uri.to_owned(),
                line: 0,
                col: 0,
                message: e.to_string(),
            }
        })?;
        // Top-level setup: the image's `main` runs once, before the first
        // handler call, exactly as `Engine::compile` runs it on the compiler
        // host.
        program.run();
        // Cached now, under the exclusive access this method already holds,
        // so `Self::exports` never has to reach into `vm`.
        self.exported_names = program.exports().map(str::to_owned).collect();
        self.vm.program = Some(program);
        Ok(())
    }

    fn replace(&mut self, _source: &str, uri: &str) -> Result<(), ScriptError> {
        Err(ScriptError::Runtime(format!(
            "{uri}: the candela artifact host carries no compiler, so it cannot reload from source"
        )))
    }

    fn reset(&mut self) {
        self.vm.program = None;
        self.exported_names.clear();
        self.registries.reset();
        // Only reachable before the load: `candela-vm` takes the registry when
        // it binds the image, and a closure registered after that has nothing
        // left to bind to.
        let stored = std::mem::take(&mut self.script_fns);
        if let Some(registry) = self.vm.registry.as_mut() {
            for f in stored.iter() {
                register_script_fn(registry, &self.registries, f);
            }
            self.script_fns = stored;
        }
    }

    fn call(&mut self, fn_name: &str, args: &[ScriptValue]) -> Result<CallOutcome, CallFailure> {
        let kargs: Vec<Value> = args.iter().map(script_value_to_candela).collect();
        let mut runtime_err: Option<ScriptError> = None;
        let mut ret: Option<ScriptValue> = None;

        if let Some(outcome) = self.vm_call(fn_name, &kargs) {
            match outcome {
                Ok(value) => ret = Some(candela_value_to_script(&value)),
                // The runtime probes optional handlers (`on_start`,
                // `on_click`, ...) on every host and treats a miss as
                // `found: false`.
                Err(CallError::UnknownFunction(_)) => {}
                Err(e) => runtime_err = Some(ScriptError::Runtime(e.to_string())),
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
                crate::events::drain(|budget| program.dispatch_events(budget))
            }));
            match ran {
                Ok(Ok(())) => {}
                Ok(Err(e)) => error = Some(ScriptError::Runtime(e.to_string())),
                Err(payload) => {
                    self.vm.program = None;
                    self.exported_names.clear();
                    error = Some(ScriptError::Runtime(
                        CallError::Runtime(vm_panic::vm_panic_diagnostic(
                            "an event handler",
                            payload.as_ref(),
                        ))
                        .to_string(),
                    ));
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
            .ok_or_else(|| ScriptError::Runtime("no candela artifact loaded".to_owned()))?
            .map(|v| candela_value_to_script(&v))
            .map_err(|e| ScriptError::Runtime(e.to_string()))
    }

    fn dispatch_event_handler(&mut self, token: u64) -> Result<bool, ScriptError> {
        let Some(name) = self.registries.event_handler(token) else {
            return Ok(false);
        };
        let arg = [Value::Int(token as i64)];
        match self.vm_call(&name, &arg) {
            None => Ok(false),
            Some(Ok(_)) => Ok(true),
            Some(Err(CallError::UnknownFunction(_))) => Ok(false),
            Some(Err(e)) => Err(ScriptError::Runtime(e.to_string())),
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
        let registry = self.vm.registry.as_mut().ok_or_else(|| {
            ScriptError::Runtime(format!(
                "{}: candela-vm binds host functions when the artifact loads; register this \
                 before the load",
                f.name
            ))
        })?;
        register_script_fn(registry, &self.registries, f);
        self.script_fns.record(f);
        Ok(())
    }

    /// An artifact carries compiled bytecode, so there is nothing left to
    /// compile a plugin's wrapper into. Say so once, naming the namespace: the
    /// free functions still bind, and the app has to call them directly or be
    /// rebuilt with the plugin present.
    fn add_prelude(&mut self, ns: &str, _source: &str) {
        warn_line!(
            "lumen-candela: the `{ns}` plugin ships a .cdl wrapper, which a prebuilt \
             artifact cannot compile; call `{ns}::` functions directly, or rebuild the app with \
             the plugin installed"
        );
    }

    fn lang(&self) -> &'static str {
        "candela"
    }

    fn builtins(&self) -> &'static [lumen_script::BuiltinFn] {
        crate::BUILTINS
    }
}

/// Plugin: build a [`CandelaVmHost`] over a `.cdlb` image and delegate to the
/// host-generic [`ScriptPlugin`](lumen_script::ScriptPlugin), which loads it,
/// fires `on_start`, installs the host resource, and registers the dispatcher /
/// derivation / timer / fetch system set.
///
/// Selectable alternative to `ScriptCandelaPlugin`
/// for a target that ships no compiler.
pub struct ScriptCandelaVmPlugin {
    /// The `.cdlb` image loaded on app start.
    pub image: Vec<u8>,
    /// Name reported in load errors. Defaults to `<artifact>`.
    pub uri: Option<String>,
    /// Where a `dylib "..."` recipe in the image re-opens its library.
    pub library_dir: Option<PathBuf>,
}

impl ScriptCandelaVmPlugin {
    /// Wrap a `.cdlb` image.
    #[must_use]
    pub fn new(image: Vec<u8>) -> Self {
        Self {
            image,
            uri: None,
            library_dir: None,
        }
    }

    /// Set the name reported in load errors (typically the artifact path).
    #[must_use]
    pub fn with_uri(mut self, uri: impl Into<String>) -> Self {
        self.uri = Some(uri.into());
        self
    }

    /// Set the directory the image's `dylib` recipes resolve their libraries
    /// in, so a bare `dylib "margin_md"` finds `lib/libmargin_md.so` at the app root.
    #[must_use]
    pub fn with_library_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.library_dir = Some(dir.into());
        self
    }
}

impl Plugin for ScriptCandelaVmPlugin {
    fn build(self, app: &mut App) {
        let mut host = CandelaVmHost::new(self.image);
        if let Some(dir) = self.library_dir {
            host.set_library_dir(dir);
        }
        // The artifact host takes its program from the image, so the generic
        // plugin's source string is empty; the uri is what names it.
        ScriptPlugin::new(host, String::new())
            .with_uri(self.uri.unwrap_or_else(|| "<artifact>".to_owned()))
            .build(app);
    }
}
