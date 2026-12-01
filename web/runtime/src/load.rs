//! Reading an app out of the page it was emitted into.
//!
//! Everything an app is travels as data beside the document: a manifest
//! naming the files, the compiled artifact, one image per script, the
//! translation catalogue for the document's own locale, and the signal state
//! the page was rendered from. This module fetches that set and hands back
//! the parts; starting an app out of them is [`crate::boot`].
//!
//! Paths in the manifest are relative to the site root, which the document
//! carries as `data-lm-base`, so a site published under a prefix resolves the
//! same way from any page in it.

use std::error::Error;
use std::fmt;

use js_sys::Uint8Array;
use lumen_html::contract::{
    DATA_LM_BASE, DATA_LM_CONTRACT, DATA_LM_LOCALE, DEFAULT_MANIFEST_FILE, LM_CONTRACT_VERSION,
    Manifest, SEED_SCRIPT_ID, Seed,
};
use lumen_html::urls::join;
use lumen_ir::artifact::{self, CompiledApp};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Document, Response, Window};

/// What the document says about itself before anything is fetched.
pub struct PageContext {
    /// The document this runtime is booting into.
    pub document: Document,
    /// Site root every path in the manifest hangs off, with a trailing slash.
    pub base: String,
    /// Locale this document was emitted for.
    ///
    /// The document's own, not the manifest's: a site writes one manifest,
    /// shared by every locale tree, so the tag a page reads in is the one
    /// beside it on the document element.
    pub locale: String,
}

/// The locale every other one falls back to when the app names none, which is
/// the locale an app's source strings are written in.
const FALLBACK_LOCALE: &str = "en-US";

/// The app the page names, loaded and ready to start.
pub struct LoadedApp {
    /// Markup, stylesheet, fragments and routing, as the compiler wrote them.
    pub artifact: CompiledApp,
    /// Signal state the page was rendered from.
    pub seed: Seed,
    /// One loaded script per manifest entry, in manifest order.
    pub scripts: Vec<LoadedScript>,
    /// Fluent catalogue sources: the document's own locale first, then each
    /// locale of the fallback chain the site carries a catalogue for.
    pub catalogues: Vec<(String, String)>,
}

/// A script image and the engine that runs it.
pub struct LoadedScript {
    /// Engine name, as the manifest gives it.
    pub engine: String,
    /// Where it was fetched from, which is what a load error names.
    pub uri: String,
    /// The image itself: bytecode, or source text as bytes.
    pub bytes: Vec<u8>,
}

/// Why an app could not be loaded into the page.
#[derive(Debug)]
pub enum LoadError {
    /// There is no window and so no document: a worker, not a page.
    NoDocument,
    /// The document is missing the attribute that says what it is.
    MissingAttribute(&'static str),
    /// The document or the manifest was emitted against a contract this
    /// runtime does not implement.
    Contract {
        /// What the document or manifest said.
        found: String,
        /// What this runtime reads.
        expected: u32,
    },
    /// A file the manifest names could not be fetched.
    Fetch {
        /// The URL asked for.
        url: String,
        /// What the browser said, or the status it answered with.
        reason: String,
    },
    /// The compiled app was written in an artifact format this runtime does
    /// not read: the site was built by a `lumenc` from another release.
    ArtifactFormat {
        /// The URL the artifact came from.
        url: String,
        /// The format the artifact was written in.
        found: u16,
        /// The format this runtime reads.
        expected: u16,
    },
    /// A fetched file was not what it claimed to be.
    Parse {
        /// The URL it came from.
        url: String,
        /// What the decoder said.
        reason: String,
    },
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::NoDocument => f.write_str("no document to boot into"),
            LoadError::MissingAttribute(name) => write!(
                f,
                "the document carries no `{name}`; it was not emitted by `lumenc web`"
            ),
            LoadError::Contract { found, expected } => write!(
                f,
                "this page was emitted against web contract {found}, and this runtime reads {expected}"
            ),
            LoadError::ArtifactFormat {
                url,
                found,
                expected,
            } => write!(
                f,
                "{url} is artifact format {found}, and this runtime reads format {expected}: the \
                 site was built by a lumenc from another release than this runtime. Rebuild the \
                 site with the lumenc from this runtime's release, or give that lumenc the \
                 runtime it was released with (`lumenc web --lib-dir`, `LUMEN_LIB_DIR`, or \
                 `install.sh --version` for its release)"
            ),
            LoadError::Fetch { url, reason } => write!(f, "could not fetch {url}: {reason}"),
            LoadError::Parse { url, reason } => write!(f, "could not read {url}: {reason}"),
        }
    }
}

impl Error for LoadError {}

/// Why the compiled app at `url` could not be read. A format this runtime
/// does not read gets its own error, because the fix is a matching pair of
/// toolchain files rather than a rebuilt artifact.
fn artifact_error(url: String, error: artifact::ArtifactError) -> LoadError {
    match error {
        artifact::ArtifactError::Version { found, expected } => LoadError::ArtifactFormat {
            url,
            found,
            expected,
        },
        other => LoadError::Parse {
            url,
            reason: other.to_string(),
        },
    }
}

/// What a JavaScript exception says, for a message a reader can act on.
fn js_reason(error: &JsValue) -> String {
    error
        .as_string()
        .or_else(|| {
            error
                .dyn_ref::<js_sys::Error>()
                .map(|e| String::from(e.message()))
        })
        .unwrap_or_else(|| format!("{error:?}"))
}

impl PageContext {
    /// Read what the document says about itself.
    ///
    /// # Errors
    ///
    /// There is no document, it was not emitted by `lumenc web`, or it was
    /// emitted against a contract this runtime does not implement.
    pub fn from_document() -> Result<Self, LoadError> {
        let window: Window = web_sys::window().ok_or(LoadError::NoDocument)?;
        let document = window.document().ok_or(LoadError::NoDocument)?;
        let root = document
            .document_element()
            .ok_or(LoadError::MissingAttribute(DATA_LM_CONTRACT))?;
        let attribute = |name: &'static str| {
            root.get_attribute(name)
                .ok_or(LoadError::MissingAttribute(name))
        };

        let contract = attribute(DATA_LM_CONTRACT)?;
        if contract.parse::<u32>() != Ok(LM_CONTRACT_VERSION) {
            return Err(LoadError::Contract {
                found: contract,
                expected: LM_CONTRACT_VERSION,
            });
        }
        Ok(Self {
            base: attribute(DATA_LM_BASE)?,
            locale: attribute(DATA_LM_LOCALE)?,
            document,
        })
    }

    /// The URL of the manifest for this site.
    pub fn manifest_url(&self) -> String {
        join(&self.base, DEFAULT_MANIFEST_FILE)
    }

    /// The signal state this page was rendered from.
    ///
    /// A page emitted without a runtime carries no seed block, and a page
    /// whose app has no state carries an empty one; both start from nothing.
    ///
    /// # Errors
    ///
    /// The block is there but is not a seed this runtime reads.
    pub fn seed(&self) -> Result<Seed, LoadError> {
        let Some(block) = self.document.get_element_by_id(SEED_SCRIPT_ID) else {
            return Ok(Seed::new());
        };
        let json = block.text_content().unwrap_or_default();
        let seed: Seed = serde_json::from_str(&json).map_err(|e| LoadError::Parse {
            url: format!("#{SEED_SCRIPT_ID}"),
            reason: e.to_string(),
        })?;
        if seed.contract_version != LM_CONTRACT_VERSION {
            return Err(LoadError::Contract {
                found: seed.contract_version.to_string(),
                expected: LM_CONTRACT_VERSION,
            });
        }
        Ok(seed)
    }

    /// Fetch the manifest, the artifact, every script it names, and the
    /// catalogue this document's locale reads through.
    ///
    /// # Errors
    ///
    /// A file could not be fetched, or was not what the manifest said it was.
    pub async fn load(&self, manifest_url: &str) -> Result<(Manifest, LoadedApp), LoadError> {
        let manifest = fetch_text(manifest_url).await?;
        let manifest: Manifest = serde_json::from_str(&manifest).map_err(|e| LoadError::Parse {
            url: manifest_url.to_owned(),
            reason: e.to_string(),
        })?;
        if manifest.contract_version != LM_CONTRACT_VERSION {
            return Err(LoadError::Contract {
                found: manifest.contract_version.to_string(),
                expected: LM_CONTRACT_VERSION,
            });
        }

        let artifact_url = join(&self.base, &manifest.artifact);
        let bytes = fetch_bytes(&artifact_url).await?;
        let artifact = artifact::read_bytes(&bytes).map_err(|e| artifact_error(artifact_url, e))?;

        let mut scripts = Vec::with_capacity(manifest.scripts.len());
        for script in &manifest.scripts {
            let uri = join(&self.base, &script.path);
            scripts.push(LoadedScript {
                engine: script.engine.clone(),
                bytes: fetch_bytes(&uri).await?,
                uri,
            });
        }

        let loaded = LoadedApp {
            seed: self.seed()?,
            scripts,
            catalogues: self.catalogues(&manifest, &artifact.i18n.fallback).await?,
            artifact,
        };
        Ok((manifest, loaded))
    }

    /// Fetch the catalogue for this document's locale, and the ones its
    /// fallback chain reads through when the site carries them.
    ///
    /// A locale the manifest names no catalogue for fetches nothing, which
    /// leaves its keys resolving to the text the app was authored with.
    async fn catalogues(
        &self,
        manifest: &Manifest,
        fallback: &[String],
    ) -> Result<Vec<(String, String)>, LoadError> {
        let mut catalogues = Vec::new();
        for tag in catalogue_tags(&self.locale, fallback) {
            let Some(path) = manifest.catalogues.get(tag) else {
                continue;
            };
            let source = fetch_text(&join(&self.base, path)).await?;
            catalogues.push((tag.to_string(), source));
        }
        Ok(catalogues)
    }
}

/// The locales a document in `locale` reads a catalogue for: its own, then
/// each one its fallback chain names, once each.
///
/// `fallback` is the chain the compiled app records, `[app] fallback_locale`.
/// Empty is the default chain, which ends in the locale an app's source
/// strings are written in.
fn catalogue_tags<'a>(locale: &'a str, fallback: &'a [String]) -> Vec<&'a str> {
    let chain: Vec<&str> = if fallback.is_empty() {
        vec![FALLBACK_LOCALE]
    } else {
        fallback.iter().map(String::as_str).collect()
    };
    let mut tags = vec![locale];
    for tag in chain {
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// Fetch `url`, or say why it could not be fetched.
async fn fetch(url: &str) -> Result<Response, LoadError> {
    let window = web_sys::window().ok_or(LoadError::NoDocument)?;
    let response = JsFuture::from(window.fetch_with_str(url))
        .await
        .map_err(|e| LoadError::Fetch {
            url: url.to_owned(),
            reason: js_reason(&e),
        })?;
    let response: Response = response.unchecked_into();
    if !response.ok() {
        return Err(LoadError::Fetch {
            url: url.to_owned(),
            reason: format!("the server answered {}", response.status()),
        });
    }
    Ok(response)
}

/// Fetch `url` as text.
async fn fetch_text(url: &str) -> Result<String, LoadError> {
    let response = fetch(url).await?;
    let text = response.text().map_err(|e| LoadError::Fetch {
        url: url.to_owned(),
        reason: js_reason(&e),
    })?;
    JsFuture::from(text)
        .await
        .map(|value| value.as_string().unwrap_or_default())
        .map_err(|e| LoadError::Fetch {
            url: url.to_owned(),
            reason: js_reason(&e),
        })
}

/// Fetch `url` as bytes.
async fn fetch_bytes(url: &str) -> Result<Vec<u8>, LoadError> {
    let response = fetch(url).await?;
    let buffer = response.array_buffer().map_err(|e| LoadError::Fetch {
        url: url.to_owned(),
        reason: js_reason(&e),
    })?;
    let buffer = JsFuture::from(buffer).await.map_err(|e| LoadError::Fetch {
        url: url.to_owned(),
        reason: js_reason(&e),
    })?;
    Ok(Uint8Array::new(&buffer).to_vec())
}

#[cfg(test)]
mod tests {
    use super::{LoadError, artifact, artifact_error, catalogue_tags};

    /// An artifact from another release says what each side reads and how to
    /// pair them, since a lumenc that already shipped cannot say it for
    /// itself.
    #[test]
    fn an_artifact_in_another_format_says_what_to_do() {
        let mut bytes = artifact::MAGIC.to_vec();
        bytes.extend_from_slice(&(artifact::FORMAT_VERSION - 1).to_le_bytes());
        bytes.extend_from_slice(&[0; 8]);
        let error = artifact::read_bytes(&bytes).expect_err("another format");
        let error = artifact_error("/app.lmna".to_string(), error);
        assert!(
            matches!(error, LoadError::ArtifactFormat { .. }),
            "{error:?}"
        );
        let text = error.to_string();
        for needle in [
            "/app.lmna",
            &format!("format {}", artifact::FORMAT_VERSION - 1),
            &format!("reads format {}", artifact::FORMAT_VERSION),
            "--lib-dir",
            "LUMEN_LIB_DIR",
            "install.sh --version",
        ] {
            assert!(text.contains(needle), "{needle:?} missing from {text}");
        }
    }

    /// Bytes that are not an artifact at all stay a parse failure.
    #[test]
    fn a_foreign_file_stays_a_parse_failure() {
        let error = artifact::read_bytes(b"nothing like it").expect_err("foreign");
        let error = artifact_error("/app.lmna".to_string(), error);
        assert!(matches!(error, LoadError::Parse { .. }), "{error:?}");
    }

    /// The custom section the build carries is the one `lumenc web` reads.
    #[test]
    fn the_runtime_s_section_is_the_one_lumenc_reads() {
        assert_eq!(
            lumen_ir::format_marker::WASM_SECTION,
            "lumen-artifact-format"
        );
    }

    /// A page reads its own catalogue and the ones its app's fallback chain
    /// names, which is the chain the build wrote the document through.
    #[test]
    fn a_page_reads_the_catalogues_its_fallback_chain_names() {
        let german = ["de-DE".to_string()];
        assert_eq!(catalogue_tags("fr-FR", &german), ["fr-FR", "de-DE"]);
        // The chain an app gets when it names none.
        assert_eq!(catalogue_tags("fr-FR", &[]), ["fr-FR", "en-US"]);
        // A locale already on the chain is read once.
        assert_eq!(catalogue_tags("de-DE", &german), ["de-DE"]);
    }
}
