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
/// for an app that compiles its markup when it starts (a C++ or Python app),
/// keyed by plugin name. Nothing here asks the registry.
///
/// The directories searched, in order ([`registry_plugin_dirs`]): each entry
/// of [`PLUGIN_DIR_ENV`](crate::app_kind::PLUGIN_DIR_ENV), which `lumenc run`
/// points at the plugins it resolved through `lpm`, then the copy `lumenc
/// package` staged into [`STAGED_PLUGIN_DIR`] under each library directory
/// the runtime searches ([`lumen_modules::lib_dirs`]).
///
/// A `version` plugin found in none of them is the error, naming the plugin
/// and every path probed. `path` sources are not looked at; the loader probes
/// those beside the app.
pub fn registry_plugin_libraries(dir: &Path) -> Result<BTreeMap<String, PathBuf>, String> {
    let search = registry_plugin_dirs(
        std::env::var_os(crate::app_kind::PLUGIN_DIR_ENV).as_deref(),
        &lumen_modules::lib_dirs(None),
    );
    let mut found = BTreeMap::new();
    for cfg in read_plugin_cfgs(dir)? {
        if !matches!(cfg.source, lumenc_plugin::PluginSource::Version(_)) {
            continue;
        }
        let probed: Vec<PathBuf> = search
            .iter()
            .flat_map(|dir| {
                lumen_modules::library_spellings(&cfg.name)
                    .into_iter()
                    .map(move |name| dir.join(name))
            })
            .collect();
        let Some(hit) = probed.iter().find(|candidate| candidate.is_file()) else {
            return Err(format!(
                "plugin '{}' comes from the registry, and no copy of it was found; start \
                 the app with `lumenc run`, which resolves its registry plugins, package it \
                 with `lumenc package`, which stages them beside the app, or use a `path` \
                 source.\nProbed:\n{}",
                cfg.name,
                probed
                    .iter()
                    .map(|p| format!("  {}", p.display()))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        };
        found.insert(cfg.name, hit.clone());
    }
    Ok(found)
}

/// The directories a registry plugin is looked for in, in order: each entry
/// of `env` (the value of [`PLUGIN_DIR_ENV`](crate::app_kind::PLUGIN_DIR_ENV),
/// a list in the platform's `PATH` syntax), then [`STAGED_PLUGIN_DIR`] under
/// each of `lib_dirs`. Empty entries in the list are skipped.
pub fn registry_plugin_dirs(env: Option<&std::ffi::OsStr>, lib_dirs: &[PathBuf]) -> Vec<PathBuf> {
    env.into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .chain(lib_dirs.iter().map(|dir| dir.join(STAGED_PLUGIN_DIR)))
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// `LUMEN_PLUGIN_DIR` is searched before the packaged `plugins/` folder,
    /// every entry of the list in its own order, and an empty entry is no
    /// directory at all.
    #[test]
    fn the_plugin_dir_variable_comes_before_the_staged_folders() {
        let first = PathBuf::from("resolved").join("a");
        let second = PathBuf::from("resolved").join("b");
        let list = std::env::join_paths([first.as_path(), Path::new(""), second.as_path()])
            .expect("joinable paths");
        let lib_dirs = [PathBuf::from("exe"), PathBuf::from("engine")];
        assert_eq!(
            registry_plugin_dirs(Some(&list), &lib_dirs),
            vec![
                first,
                second,
                PathBuf::from("exe").join(STAGED_PLUGIN_DIR),
                PathBuf::from("engine").join(STAGED_PLUGIN_DIR),
            ]
        );
    }

    /// Unset, only the staged folders are searched.
    #[test]
    fn without_the_variable_only_the_staged_folders_are_searched() {
        let lib_dirs = [PathBuf::from("exe")];
        assert_eq!(
            registry_plugin_dirs(None, &lib_dirs),
            vec![PathBuf::from("exe").join(STAGED_PLUGIN_DIR)]
        );
    }
}
