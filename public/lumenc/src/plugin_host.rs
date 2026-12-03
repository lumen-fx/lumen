//! The compiler side of the injected compiler-plugin boundary.
//!
//! `lumen-scene` declares the [`CompilerPlugins`] trait the pipeline calls
//! (the same inversion the parser uses); this module implements it over the
//! `lumenc-plugin` loader and builds the chain from an app's `[[plugins]]`
//! declarations. The runtime never links the loader; every path that
//! compiles from source gets its chain from here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(feature = "dev-run")]
use std::sync::Arc;

#[cfg(feature = "dev-run")]
use lumen_runtime::compiler_plugins::{CompilerPlugins, NoCompilerPlugins};
#[cfg(feature = "dev-run")]
use lumenc_plugin::{PluginSet, SourceKind};

use lumenc_plugin::PluginCfg;

#[cfg(feature = "dev-run")]
use lumen_ir::layout_ir::LayoutIR;

/// A loaded plugin chain behind the scene-facing trait.
#[cfg(feature = "dev-run")]
pub struct InstalledCompilerPlugins(pub PluginSet);

#[cfg(feature = "dev-run")]
impl CompilerPlugins for InstalledCompilerPlugins {
    fn transform_markup(&self, src: String, entry: &Path) -> Result<String, String> {
        self.0
            .transform_source(SourceKind::Markup, src, entry, entry)
            .map_err(|e| e.to_string())
    }

    fn transform_css(&self, src: String, entry: &Path, file: &Path) -> Result<String, String> {
        self.0
            .transform_source(SourceKind::Css, src, entry, file)
            .map_err(|e| e.to_string())
    }

    fn transform_ir(&self, ir: &mut LayoutIR, entry: &Path) -> Result<(), String> {
        self.0.transform_ir(ir, entry).map_err(|e| e.to_string())
    }

    fn finish(&self, ir: &LayoutIR, entry: &Path) -> Result<Vec<String>, String> {
        let findings = self.0.finish(ir, entry).map_err(|e| e.to_string())?;
        Ok(PluginSet::render_findings(&findings, entry))
    }
}

/// Build the plugin chain an app directory declares. Reads `[[plugins]]`
/// straight from `lumen.toml`, probes each `path` source, takes each
/// `version` source from `resolved` (which `lpm` filled in before this ran),
/// dlopens the libraries, and verifies each handshake. An app with no
/// declarations gets the empty chain.
///
/// `check_only` marks the chain for `lumenc check`: hooks still run, emit
/// outputs are discarded.
#[cfg(feature = "dev-run")]
pub fn compiler_plugins_for(
    dir: &Path,
    check_only: bool,
    resolved: &BTreeMap<String, PathBuf>,
) -> Result<Arc<dyn CompilerPlugins>, String> {
    let cfgs = read_plugin_cfgs(dir)?;
    if cfgs.is_empty() {
        return Ok(Arc::new(NoCompilerPlugins));
    }
    let set = PluginSet::load(dir, &cfgs, resolved)
        .map_err(|e| e.to_string())?
        .check_only(check_only);
    Ok(Arc::new(InstalledCompilerPlugins(set)))
}

/// Refuse the app in `dir` when one of its `[[plugins]]` comes from the
/// registry, for a caller that resolves nothing there. `why` finishes the
/// message: what the caller lacks and what to do instead.
pub fn refuse_registry_plugins(dir: &Path, why: &str) -> Result<(), String> {
    match read_plugin_cfgs(dir)?
        .iter()
        .find(|c| matches!(c.source, lumenc_plugin::PluginSource::Version(_)))
    {
        Some(cfg) => Err(format!(
            "plugin '{}' comes from the registry, and {why}",
            cfg.name
        )),
        None => Ok(()),
    }
}

/// The directory of a package that holds the compiler plugins `lumenc
/// package` staged for an app that compiles its markup when it starts (a C++
/// or Python app), beside the executable the way `modules/` holds its runtime
/// modules.
pub const STAGED_PLUGIN_DIR: &str = "plugins";

/// The library each `version` source in the app's `[[plugins]]` resolves to
/// in a packaged app: the copy `lumenc package` staged into
/// [`STAGED_PLUGIN_DIR`] under one of the library directories the runtime
/// searches ([`lumen_modules::lib_dirs`]), keyed by plugin name. Nothing here
/// asks the registry.
///
/// A `version` plugin with no staged copy is the error, naming the plugin and
/// every path probed: the app was not packaged, or was packaged before it
/// declared the plugin. `path` sources are not looked at; the loader probes
/// those beside the app.
pub fn staged_registry_plugins(dir: &Path) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut staged = BTreeMap::new();
    let lib_dirs = lumen_modules::lib_dirs(None);
    for cfg in read_plugin_cfgs(dir)? {
        if !matches!(cfg.source, lumenc_plugin::PluginSource::Version(_)) {
            continue;
        }
        let probed: Vec<PathBuf> = lib_dirs
            .iter()
            .flat_map(|lib_dir| {
                lumen_modules::library_spellings(&cfg.name)
                    .into_iter()
                    .map(move |name| lib_dir.join(STAGED_PLUGIN_DIR).join(name))
            })
            .collect();
        let Some(hit) = probed.iter().find(|candidate| candidate.is_file()) else {
            return Err(format!(
                "plugin '{}' comes from the registry, and no staged copy of it sits beside \
                 this app; package the app with `lumenc package`, which stages its registry \
                 plugins, or use a `path` source.\nProbed:\n{}",
                cfg.name,
                probed
                    .iter()
                    .map(|p| format!("  {}", p.display()))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        };
        staged.insert(cfg.name, hit.clone());
    }
    Ok(staged)
}

/// The `[[plugins]]` declarations of `<dir>/lumen.toml`. A missing or
/// unreadable file is an empty set (matching `LumenToml::load_or_default`'s
/// leniency); a present array with a malformed entry is an error naming it.
pub fn read_plugin_cfgs(dir: &Path) -> Result<Vec<PluginCfg>, String> {
    let Ok(text) = std::fs::read_to_string(dir.join("lumen.toml")) else {
        return Ok(Vec::new());
    };
    let Ok(doc) = toml::from_str::<toml::Table>(&text) else {
        return Ok(Vec::new());
    };
    PluginCfg::from_document(&doc)
}
