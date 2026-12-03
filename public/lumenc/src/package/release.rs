//! Which published release this toolchain draws its files from.
//!
//! `CARGO_PKG_VERSION` says what this copy of `lumenc` is, and that is all it
//! says. A branch carries the next version number from the moment a tag is
//! cut, so a download URL or a cache directory built out of that number names
//! a release nobody published. Everything that needs to name one asks here
//! instead, and the answer comes from the releases page.
//!
//! Four things can answer, in this order:
//!
//! * The install receipt. An installed toolchain came from a release, and the
//!   receipt's `version` line records which one. That release stays the answer
//!   for as long as the installation lasts, so the launcher stub and the web
//!   runtime a build downloads are the ones this compiler was published
//!   beside. It is also what holds an `install.sh --version` pin in place: the
//!   pinned version is the version the installer wrote. A receipt that says
//!   `nightly` names the rolling nightly prerelease, whose files are published
//!   under the `nightly` tag rather than a version.
//! * The release this binary was built for. The release and nightly workflows
//!   set `LUMEN_RELEASE_TAG` (`vX.Y.Z`, or `nightly`) when they build `lumenc`,
//!   and the build keeps it, so an unpacked portable zip draws on the release
//!   it was published in without a receipt. A nightly names the nightly
//!   prerelease here, never the numbered release that later carries its
//!   version number. A cargo build has no such tag.
//! * This build's own release, if the releases page has published it. A copy
//!   with neither, such as a cargo build or a `cargo install`, asks whether
//!   `v{CARGO_PKG_VERSION}` exists: a HEAD on that release's `sha256sums.txt`,
//!   which is there once the release's files are up. The number is a question
//!   to the page, never a URL taken on faith, so a build of an untagged
//!   version finds nothing and moves on.
//! * The newest published release. `<repo>/releases/latest` redirects to it,
//!   and the last path segment of that redirect is the tag. A build whose
//!   artifact format the newest release's runtime does not read is stopped by
//!   the format check (see `crate::package::runtime_format`) rather than here.
//!
//! When none answers, the caller gets a message saying which case it hit: a
//! repository with no releases and a releases page that cannot be reached are
//! different problems with different fixes.
//!
//! The requests are HEADs through `curl` (or `wget`), read for the status line
//! and the redirect's `location:` header. That avoids the GitHub JSON API,
//! whose anonymous rate limit is per source IP and is shared by everyone
//! behind one NAT. The answers are remembered for a day under the user cache
//! directory, so a machine that resolves twice in a row makes no second
//! request, and a machine that is offline today still has the answers the
//! page gave yesterday.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// The repository releases come from unless `LUMEN_GH_REPO` names another.
const DEFAULT_REPO: &str = "lumen-fx/lumen";

/// How long a resolved answer is reused before the page is asked again.
pub(crate) const INTERVAL_SECS: u64 = 24 * 60 * 60;

/// The repository, as `owner/name`.
pub fn repo() -> String {
    std::env::var("LUMEN_GH_REPO")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_REPO.to_string())
}

/// The repository's web address.
pub fn repo_url() -> String {
    format!("https://github.com/{}", repo())
}

/// The redirect that names the newest published tag.
pub fn latest_url() -> String {
    format!("{}/releases/latest", repo_url())
}

/// The tag the nightly prerelease is published under.
pub const NIGHTLY: &str = "nightly";

/// A published release this toolchain can draw files from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Release {
    /// A numbered release, `vX.Y.Z` on the releases page; the bare version.
    Version(String),
    /// The rolling nightly prerelease. Its version number identifies nothing,
    /// so it is named by its tag alone.
    Nightly,
}

impl Release {
    /// The tag the release's files are published under.
    #[must_use]
    pub fn tag(&self) -> String {
        match self {
            Release::Version(v) => format!("v{v}"),
            Release::Nightly => NIGHTLY.to_string(),
        }
    }

    /// The name the release's cached files are kept under.
    #[must_use]
    pub fn cache_name(&self) -> &str {
        match self {
            Release::Version(v) => v,
            Release::Nightly => NIGHTLY,
        }
    }

    /// Whether a `lumenc` built as `version` is the build this release
    /// published, so a file that has to pair with the exact compiler can come
    /// from it. A nightly's number identifies nothing, so an install of the
    /// nightly is taken as its build; the files that need an exact match check
    /// their build ids on top of this.
    #[must_use]
    pub fn is_build_of(&self, version: &str) -> bool {
        match self {
            Release::Version(v) => v == version,
            Release::Nightly => true,
        }
    }
}

impl fmt::Display for Release {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Release::Version(v) => write!(f, "the v{v} release"),
            Release::Nightly => write!(f, "the nightly prerelease"),
        }
    }
}

/// Where the files published with `release` live.
pub fn asset_base(release: &Release) -> String {
    format!("{}/releases/download/{}", repo_url(), release.tag())
}

/// The version this binary was built as. It says what this copy is, never what
/// is published, so it belongs in messages and in `--version` output, and in
/// the question [`resolve`] asks the releases page about this build's own
/// release, and nowhere else.
pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The tag the release or nightly workflow built this binary for, when one
/// did. Set from the workflow, never from the version number: a nightly's
/// number is the next release's.
const BUILT_RELEASE_TAG: Option<&str> = option_env!("LUMEN_RELEASE_TAG");

/// The release this binary was built for, when the workflow that built it
/// said. `None` for a cargo build.
#[must_use]
pub fn built_release() -> Option<Release> {
    BUILT_RELEASE_TAG.and_then(release_named)
}

/// The release a tag or version names: `nightly`, or a version with or
/// without its `v`. Anything else names none.
fn release_named(value: &str) -> Option<Release> {
    let value = value.trim();
    if value == NIGHTLY {
        return Some(Release::Nightly);
    }
    let value = value.strip_prefix('v').unwrap_or(value);
    parse_version(value).map(|_| Release::Version(value.to_string()))
}

/// The release this toolchain downloads published files from.
///
/// An installed copy answers from its receipt, and a release build from the
/// tag it was built for, without a request. Anything else asks the releases
/// page whether this build's own release exists, then for the newest one, and
/// each answer is kept for a day.
pub fn resolve() -> Result<Release, Unresolved> {
    let receipt = receipt_text();
    let now = unix_now().unwrap_or(0);
    let before = read_state();
    let mut state = before.clone();
    let answer = decide(
        receipt.as_deref(),
        built_release(),
        current(),
        &mut state,
        now,
        &mut ReleasesPage,
    )?;
    if state != before
        && let Some(path) = state_path()
    {
        write_full_state_at(&path, &state);
    }
    Ok(answer.into_release())
}

/// Which of the things that can name a release did, so a reader can tell the
/// paths apart.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    /// The receipt named the release this copy was installed from.
    Installed(Release),
    /// The workflow that built this binary named its release.
    Built(Release),
    /// The releases page has published this build's own version, now or
    /// within the day, or did the last time it could be reached.
    Own(String),
    /// The newest-release answer from an earlier run was still inside its
    /// day.
    Remembered(String),
    /// The releases page named the newest release just now.
    Asked(String),
    /// The page could not be reached, so the last answer it gave stands.
    Stale(String),
}

impl Answer {
    fn into_release(self) -> Release {
        match self {
            Answer::Installed(release) | Answer::Built(release) => release,
            Answer::Own(v) | Answer::Remembered(v) | Answer::Asked(v) | Answer::Stale(v) => {
                Release::Version(v)
            }
        }
    }
}

/// What the releases page says about one release's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// The release is published: its `sha256sums.txt` is there.
    Published,
    /// The page answered, and no such release exists.
    Missing,
    /// The request did not get through, or the answer said neither.
    Unreachable,
}

/// The two questions [`decide`] asks the releases page. A trait so a test can
/// stand in for the network.
trait Page {
    /// The newest published version.
    fn latest(&mut self) -> Result<String, Unresolved>;
    /// Whether `version` is published.
    fn published(&mut self, version: &str) -> Probe;
}

/// The releases page itself.
struct ReleasesPage;

impl Page for ReleasesPage {
    fn latest(&mut self) -> Result<String, Unresolved> {
        fetch_latest()
    }

    fn published(&mut self, version: &str) -> Probe {
        probe_published(version)
    }
}

/// The whole decision, with everything it reads handed to it: the install
/// receipt, the release this binary was built for, its version, what an
/// earlier run wrote down, the time, and a way to ask the releases page.
/// What the page answers is written into `state` for the caller to keep.
///
/// Separating this from the reading is what lets the rules be checked without
/// a network, a receipt on disk, or a clock.
fn decide(
    receipt: Option<&str>,
    built: Option<Release>,
    own: &str,
    state: &mut State,
    now: u64,
    page: &mut impl Page,
) -> Result<Answer, Unresolved> {
    // An installed copy came from a release, and its own release is the one
    // whose files match the compiler sitting beside them. A pinned install
    // holds here, because the pinned version is what the installer recorded.
    if let Some(installed) = receipt.and_then(installed_release) {
        return Ok(Answer::Installed(installed));
    }
    // A release build knows which release published it, nightly included.
    if let Some(built) = built {
        return Ok(Answer::Built(built));
    }
    if let Some(answer) = own_release(own, state, now, page) {
        return Ok(answer);
    }
    if now.saturating_sub(state.checked_at) < INTERVAL_SECS
        && let Some(remembered) = state.latest.clone()
    {
        return Ok(Answer::Remembered(remembered));
    }
    match page.latest() {
        Ok(latest) => {
            state.checked_at = now;
            state.latest = Some(latest.clone());
            Ok(Answer::Asked(latest))
        }
        // Yesterday's answer came from the page too, so an unreachable page
        // falls back to it rather than to a number this binary made up. A
        // repository that has dropped its releases is a different answer and
        // replaces the remembered one.
        Err(Unresolved::Unreachable) => state
            .latest
            .clone()
            .map(Answer::Stale)
            .ok_or(Unresolved::Unreachable),
        Err(other) => Err(other),
    }
}

/// This build's own release, when the releases page has published it.
///
/// A remembered answer inside its day stands, whichever way it went. Past the
/// day the page is asked again; a page that cannot be reached leaves a
/// remembered "published" standing, since a release does not disappear, and
/// otherwise moves on to the newest release.
fn own_release(own: &str, state: &mut State, now: u64, page: &mut impl Page) -> Option<Answer> {
    parse_version(own)?;
    let remembered = state.own.as_ref().filter(|probe| probe.version == own);
    if let Some(probe) = remembered
        && now.saturating_sub(probe.checked_at) < INTERVAL_SECS
    {
        return probe.published.then(|| Answer::Own(own.to_string()));
    }
    let published = match page.published(own) {
        Probe::Published => true,
        Probe::Missing => false,
        Probe::Unreachable => {
            return remembered
                .is_some_and(|probe| probe.published)
                .then(|| Answer::Own(own.to_string()));
        }
    };
    state.own = Some(OwnProbe {
        version: own.to_string(),
        checked_at: now,
        published,
    });
    published.then(|| Answer::Own(own.to_string()))
}

/// Whether `version`'s release is published, read off a HEAD on its
/// `sha256sums.txt`: GitHub redirects a published asset to its storage and
/// answers 404 for one that is not there.
fn probe_published(version: &str) -> Probe {
    let url = format!(
        "{}/sha256sums.txt",
        asset_base(&Release::Version(version.to_string()))
    );
    probe_from_headers(&head_request(&url, false).unwrap_or_default())
}

/// What the status line of a HEAD on a release asset says.
fn probe_from_headers(headers: &str) -> Probe {
    match parse_status(headers) {
        Some(200 | 301 | 302 | 303 | 307 | 308) => Probe::Published,
        Some(404) => Probe::Missing,
        _ => Probe::Unreachable,
    }
}

/// The status code of the last HTTP status line, which is the final answer
/// when a proxy answered first.
fn parse_status(headers: &str) -> Option<u16> {
    headers
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| line.starts_with("HTTP/"))
        .find_map(|line| line.split_whitespace().nth(1)?.parse().ok())
}

/// Why the releases page could not name a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unresolved {
    /// The page was reached and the repository has published nothing.
    NoReleases,
    /// The request did not get through.
    Unreachable,
}

impl fmt::Display for Unresolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unresolved::NoReleases => write!(f, "{} has published no releases yet", repo()),
            Unresolved::Unreachable => write!(f, "{} could not be reached", latest_url()),
        }
    }
}

impl std::error::Error for Unresolved {}

/// The newest published release, asked for now.
pub(crate) fn fetch_latest() -> Result<String, Unresolved> {
    let headers = head_request(&latest_url(), true).ok_or(Unresolved::Unreachable)?;
    version_from_headers(&headers)
}

/// The newest tag another repository has published, read the way this one's
/// is: the last path segment of the `releases/latest` redirect. `lpm` is
/// published from the registry's own repository, and a download of it starts
/// here.
///
/// `None` covers an unreachable page and a repository with no releases
/// together, because the caller says the same thing either way: the tag could
/// not be read.
pub fn latest_tag(repo: &str) -> Option<String> {
    let headers = head_request(&format!("https://github.com/{repo}/releases/latest"), true)?;
    let tag = parse_location_tag(&headers)?;
    parse_version(tag.strip_prefix('v').unwrap_or(&tag)).map(|_| tag)
}

/// The published version a redirect points at.
fn version_from_headers(headers: &str) -> Result<String, Unresolved> {
    // No redirect means the request never reached the releases page.
    let tag = parse_location_tag(headers).ok_or(Unresolved::Unreachable)?;
    let version = tag.strip_prefix('v').unwrap_or(&tag);
    // A repository with no releases redirects to the releases index instead of
    // to a tag, which arrives here as a last segment that is not a version.
    parse_version(version)
        .map(|_| version.to_string())
        .ok_or(Unresolved::NoReleases)
}

/// HEAD `url` and hand back whatever the tool printed. curl writes headers to
/// stdout, wget to stderr, so both streams are returned joined. A missing curl
/// (spawn error, not a failed request) falls back to wget. `fail` has curl
/// print nothing for an error status; without it a 404 comes back as headers,
/// which is how a probe tells a missing release from an unreachable page.
fn head_request(url: &str, fail: bool) -> Option<String> {
    let curl = Command::new("curl")
        .args([if fail { "-fsSI" } else { "-sSI" }, "--max-time", "4", url])
        .output();
    let out = match curl {
        Ok(out) => out,
        Err(_) => Command::new("wget")
            .args([
                "--quiet",
                "--server-response",
                "--max-redirect=0",
                "--timeout=4",
                "--tries=1",
                "-O",
                "-",
                url,
            ])
            .output()
            .ok()?,
    };
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Some(text)
}

/// The last path segment of the last `location:` header, which for
/// `releases/latest` is the newest tag.
fn parse_location_tag(headers: &str) -> Option<String> {
    let mut found = None;
    for line in headers.lines() {
        let Some((name, value)) = line.trim().split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("location") {
            continue;
        }
        // wget appends a "[following]" marker after the URL; take the URL only.
        let Some(url) = value.split_whitespace().next() else {
            continue;
        };
        let url = url.trim_end_matches('/');
        if let Some(segment) = url.rsplit('/').next()
            && !segment.is_empty()
        {
            found = Some(segment.to_string());
        }
    }
    found
}

// --- the install receipt ------------------------------------------------------

/// The receipt for the running executable, if this copy was installed.
pub(crate) fn receipt_text() -> Option<String> {
    std::fs::read_to_string(receipt_path()?).ok()
}

/// The receipt for the running executable. Symlinks are resolved first so a
/// `~/.local/bin/lumenc` symlink into the install prefix still finds it.
pub(crate) fn receipt_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    receipt_path_from(&exe)
}

/// `<prefix>/share/lumen/lumen.receipt` for an executable at
/// `<prefix>/bin/lumenc`. Path arithmetic only; the caller resolves symlinks.
fn receipt_path_from(exe: &Path) -> Option<PathBuf> {
    let prefix = exe.parent()?.parent()?;
    Some(prefix.join("share").join("lumen").join("lumen.receipt"))
}

/// The release a receipt records. `install.sh --version nightly` records the
/// nightly by its tag. A receipt whose `version` line is damaged reads as no
/// receipt at all, so the releases page answers instead of a malformed URL
/// being built.
pub(crate) fn installed_release(receipt: &str) -> Option<Release> {
    release_named(&receipt_field(receipt, "version")?)
}

/// Whether a receipt records a pinned install. Pinning is a decision, so a
/// pinned install is never told about newer releases.
pub(crate) fn is_pinned_receipt(receipt: &str) -> bool {
    receipt_field(receipt, "pinned").is_some()
}

/// The value on the receipt line starting with `key`. A receipt line is a key,
/// a space, and a value.
fn receipt_field(receipt: &str, key: &str) -> Option<String> {
    for line in receipt.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some(key)
            && let Some(value) = parts.next()
        {
            return Some(value.to_string());
        }
    }
    None
}

// --- the remembered answer ----------------------------------------------------

/// When the releases page was last asked, the newest release it named, and
/// what it said about this build's own release.
#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub(crate) struct State {
    pub(crate) checked_at: u64,
    pub(crate) latest: Option<String>,
    pub(crate) own: Option<OwnProbe>,
}

/// What the releases page said about one version's release, and when. Kept
/// per version, so a build of another version asks again.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct OwnProbe {
    pub(crate) version: String,
    pub(crate) checked_at: u64,
    pub(crate) published: bool,
}

/// Lumen's directory under the platform cache directory, which every
/// download and remembered answer lives under: `%LOCALAPPDATA%\lumen` on
/// Windows, `~/Library/Caches/lumen` on macOS, and `$XDG_CACHE_HOME/lumen` or
/// `~/.cache/lumen` elsewhere. An empty variable counts as unset.
pub(crate) fn cache_root() -> Option<PathBuf> {
    let var = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library").join("Caches"))
    } else {
        var("XDG_CACHE_HOME").or_else(|| var("HOME").map(|home| home.join(".cache")))
    }?;
    Some(base.join("lumen"))
}

pub(crate) fn state_path() -> Option<PathBuf> {
    Some(cache_root()?.join("update-check"))
}

/// What the state file holds, or an empty state when there is none.
pub(crate) fn read_state() -> State {
    state_path().map(|p| read_state_at(&p)).unwrap_or_default()
}

/// What the state file at `path` holds. A file that is not there, or cannot be
/// read, is an empty state: the answer is asked for again rather than guessed.
pub(crate) fn read_state_at(path: &Path) -> State {
    std::fs::read_to_string(path)
        .map(|text| parse_state(&text))
        .unwrap_or_default()
}

/// Reads the state file. Unknown keys and malformed lines are ignored, so a
/// file from a future version still parses as far as it can.
///
/// ```text
/// checked <unix seconds>
/// latest <version>
/// own <version> <unix seconds> published|missing
/// ```
fn parse_state(text: &str) -> State {
    let mut state = State::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some("checked"), Some(v)) => state.checked_at = v.parse().unwrap_or(0),
            (Some("latest"), Some(v)) => state.latest = Some(v.to_string()),
            (Some("own"), Some(version)) => {
                let checked_at = parts.next().and_then(|v| v.parse().ok());
                let published = match parts.next() {
                    Some("published") => Some(true),
                    Some("missing") => Some(false),
                    _ => None,
                };
                if let (Some(checked_at), Some(published)) = (checked_at, published) {
                    state.own = Some(OwnProbe {
                        version: version.to_string(),
                        checked_at,
                        published,
                    });
                }
            }
            _ => {}
        }
    }
    state
}

fn format_state(state: &State) -> String {
    let mut out = format!("checked {}\n", state.checked_at);
    if let Some(latest) = &state.latest {
        out.push_str(&format!("latest {latest}\n"));
    }
    if let Some(own) = &state.own {
        let said = if own.published {
            "published"
        } else {
            "missing"
        };
        out.push_str(&format!("own {} {} {said}\n", own.version, own.checked_at));
    }
    out
}

/// Records the newest-release answer in the file at `path`, creating the
/// directory it sits in and keeping what the file says about this build's own
/// release. A failure to write costs one extra request later, so it is not
/// worth reporting.
pub(crate) fn write_state_at(path: &Path, checked_at: u64, latest: Option<&str>) {
    let own = read_state_at(path).own;
    write_full_state_at(
        path,
        &State {
            checked_at,
            latest: latest.map(str::to_string),
            own,
        },
    );
}

/// Records every answer in `state` in the file at `path`.
fn write_full_state_at(path: &Path, state: &State) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, format_state(state));
}

pub(crate) fn unix_now() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

// --- versions -----------------------------------------------------------------

/// `X.Y.Z`, with an optional leading `v` and any `-pre` / `+build` suffix cut.
/// Missing components read as zero; anything non-numeric fails to parse.
pub(crate) fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim();
    let s = s
        .strip_prefix('v')
        .or_else(|| s.strip_prefix('V'))
        .unwrap_or(s);
    let core = s.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether `latest` is a strictly newer release than `current`. A version
/// neither side can parse is not newer, which keeps a notice quiet rather than
/// wrong.
pub(crate) fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An installed copy, as the installer writes it.
    const RECEIPT: &str = "version 0.1.0\ntarget linux-x86_64\nfile bin/lumenc\n";

    /// The same, pinned by `install.sh --version`.
    const PINNED: &str = "version 0.1.0\ntarget linux-x86_64\npinned 0.1.0\nfile bin/lumenc\n";

    /// A releases page standing in for the network: what it answers for the
    /// newest release and for the probe, and how often each was asked, so a
    /// test can prove a path made no request at all.
    struct FakePage {
        latest: Result<String, Unresolved>,
        published: Probe,
        asked_latest: u32,
        probed: Vec<String>,
    }

    impl FakePage {
        /// A page whose newest release is `latest` and which has not
        /// published this build's own version.
        fn new(latest: Result<String, Unresolved>) -> Self {
            Self {
                latest,
                published: Probe::Missing,
                asked_latest: 0,
                probed: Vec::new(),
            }
        }

        fn publishing(mut self, probe: Probe) -> Self {
            self.published = probe;
            self
        }

        fn requests(&self) -> usize {
            self.asked_latest as usize + self.probed.len()
        }
    }

    impl Page for FakePage {
        fn latest(&mut self) -> Result<String, Unresolved> {
            self.asked_latest += 1;
            self.latest.clone()
        }

        fn published(&mut self, version: &str) -> Probe {
            self.probed.push(version.to_string());
            self.published
        }
    }

    /// The version these tests' builds carry.
    const OWN: &str = "0.0.13";

    /// The decision for a build of [`OWN`] with no release tag.
    fn run(
        receipt: Option<&str>,
        state: &mut State,
        now: u64,
        page: &mut FakePage,
    ) -> Result<Answer, Unresolved> {
        decide(receipt, None, OWN, state, now, page)
    }

    fn remembered(checked_at: u64, latest: &str) -> State {
        State {
            checked_at,
            latest: Some(latest.to_string()),
            own: None,
        }
    }

    fn own_probe(checked_at: u64, published: bool) -> Option<OwnProbe> {
        Some(OwnProbe {
            version: OWN.to_string(),
            checked_at,
            published,
        })
    }

    /// An installed toolchain uses the release it was installed from, and
    /// makes no request to find that out.
    #[test]
    fn an_installed_copy_answers_from_its_receipt() {
        let mut page = FakePage::new(Ok("9.9.9".to_string())).publishing(Probe::Published);
        let answer = run(Some(RECEIPT), &mut State::default(), 1_000_000, &mut page);
        assert_eq!(
            answer,
            Ok(Answer::Installed(Release::Version("0.1.0".to_string())))
        );
        assert_eq!(page.requests(), 0, "the receipt already answered");
    }

    /// A pin holds because the installer wrote the pinned version as the
    /// installed one: the newest release does not enter into it.
    #[test]
    fn a_pinned_copy_stays_on_the_version_it_was_pinned_to() {
        let mut page = FakePage::new(Ok("9.9.9".to_string()));
        let answer = run(
            Some(PINNED),
            &mut remembered(1_000_000, "9.9.9"),
            1_000_000,
            &mut page,
        );
        assert_eq!(
            answer.map(Answer::into_release),
            Ok(Release::Version("0.1.0".to_string()))
        );
        assert_eq!(page.requests(), 0);
        assert!(is_pinned_receipt(PINNED));
        assert!(!is_pinned_receipt(RECEIPT));
    }

    /// A receipt that does not say which release it came from cannot answer,
    /// so the page does. A damaged line must not become part of a URL.
    #[test]
    fn a_damaged_receipt_falls_through_to_the_page() {
        for receipt in [
            "target linux-x86_64\n",
            "version not-a-number\n",
            "version\n",
        ] {
            assert_eq!(installed_release(receipt), None, "{receipt:?}");
        }
        let mut page = FakePage::new(Ok("0.3.0".to_string()));
        let answer = run(
            Some("version wobble\n"),
            &mut State::default(),
            1_000_000,
            &mut page,
        );
        assert_eq!(answer, Ok(Answer::Asked("0.3.0".to_string())));
        assert_eq!(page.asked_latest, 1);
    }

    /// A receipt records the bare version, but a `v` prefix is tolerated
    /// rather than turned into `vv0.1.0` further down.
    #[test]
    fn a_receipt_version_reads_with_or_without_the_v() {
        let v010 = Some(Release::Version("0.1.0".to_string()));
        assert_eq!(installed_release("version v0.1.0\n"), v010);
        assert_eq!(installed_release(RECEIPT), v010);
    }

    /// `install.sh --version nightly` records the tag as the version, and that
    /// names the nightly prerelease, whose files live under its own tag. It
    /// must not fall through to the newest release, whose kits were written
    /// for another compiler.
    #[test]
    fn a_nightly_receipt_names_the_nightly_prerelease() {
        let mut page = FakePage::new(Ok("0.0.8".to_string()));
        let answer = run(
            Some("version nightly\npinned nightly\n"),
            &mut State::default(),
            1_000_000,
            &mut page,
        );
        assert_eq!(answer, Ok(Answer::Installed(Release::Nightly)));
        assert_eq!(page.requests(), 0, "the receipt already answered");
        assert!(Release::Nightly.is_build_of("0.0.9"));
        assert_eq!(Release::Nightly.cache_name(), "nightly");
        assert_eq!(Release::Nightly.to_string(), "the nightly prerelease");
        assert_eq!(
            asset_base(&Release::Nightly),
            format!("https://github.com/{}/releases/download/nightly", repo())
        );
    }

    /// A binary the release workflow built names its release without a
    /// request, and a nightly names the nightly prerelease even though its
    /// version number is the next release's.
    #[test]
    fn a_release_build_answers_from_the_tag_it_was_built_for() {
        for (tag, release) in [
            ("v0.0.13", Release::Version("0.0.13".to_string())),
            ("nightly", Release::Nightly),
        ] {
            let mut page = FakePage::new(Ok("0.0.12".to_string())).publishing(Probe::Published);
            let built = release_named(tag);
            assert_eq!(built.as_ref(), Some(&release), "{tag}");
            let answer = decide(
                None,
                built,
                OWN,
                &mut State::default(),
                1_000_000,
                &mut page,
            );
            assert_eq!(answer, Ok(Answer::Built(release)), "{tag}");
            assert_eq!(page.requests(), 0, "{tag}: the tag already answered");
        }
        // A receipt still wins: an installed copy resolves from its receipt.
        let mut page = FakePage::new(Ok("0.0.12".to_string()));
        let answer = decide(
            Some(RECEIPT),
            Some(Release::Nightly),
            OWN,
            &mut State::default(),
            1_000_000,
            &mut page,
        );
        assert_eq!(
            answer,
            Ok(Answer::Installed(Release::Version("0.1.0".to_string())))
        );
        // An empty or damaged tag names nothing, so the build asks the page.
        assert_eq!(release_named(""), None);
        assert_eq!(release_named("main"), None);
    }

    /// A copy with no receipt and no tag whose own version is published
    /// draws on that release, not the newest one, and remembers the answer.
    #[test]
    fn a_published_own_version_answers_before_the_newest_release() {
        let mut page = FakePage::new(Ok("0.0.14".to_string())).publishing(Probe::Published);
        let mut state = State::default();
        let answer = run(None, &mut state, 1_000_000, &mut page);
        assert_eq!(answer, Ok(Answer::Own(OWN.to_string())));
        assert_eq!(page.probed, [OWN]);
        assert_eq!(page.asked_latest, 0, "the probe already answered");
        assert_eq!(state.own, own_probe(1_000_000, true));
    }

    /// An unreleased version (a build of main ahead of its tag) finds
    /// nothing, and the newest release answers as before.
    #[test]
    fn an_unpublished_own_version_falls_back_to_the_newest_release() {
        let mut page = FakePage::new(Ok("0.0.12".to_string()));
        let mut state = State::default();
        let answer = run(None, &mut state, 1_000_000, &mut page);
        assert_eq!(answer, Ok(Answer::Asked("0.0.12".to_string())));
        assert_eq!(page.probed, [OWN]);
        assert_eq!(page.asked_latest, 1);
        assert_eq!(state.own, own_probe(1_000_000, false));
        assert_eq!(state.latest.as_deref(), Some("0.0.12"));
    }

    /// Inside the day both answers are reused, whichever way the probe went,
    /// so a run of builds makes no request between them.
    #[test]
    fn a_probe_answer_inside_its_day_is_reused() {
        let now = 1_000_000 + INTERVAL_SECS - 1;
        let mut page = FakePage::new(Ok("0.0.14".to_string())).publishing(Probe::Missing);
        let mut state = State {
            own: own_probe(1_000_000, true),
            ..State::default()
        };
        assert_eq!(
            run(None, &mut state, now, &mut page),
            Ok(Answer::Own(OWN.to_string()))
        );
        assert_eq!(page.requests(), 0);

        let mut state = State {
            own: own_probe(1_000_000, false),
            ..remembered(1_000_000, "0.0.12")
        };
        let mut page = FakePage::new(Ok("0.0.14".to_string())).publishing(Probe::Published);
        assert_eq!(
            run(None, &mut state, now, &mut page),
            Ok(Answer::Remembered("0.0.12".to_string()))
        );
        assert_eq!(page.requests(), 0);
    }

    /// Past the day a "missing" is asked again, because the release may have
    /// been published since.
    #[test]
    fn a_probe_answer_older_than_a_day_is_asked_again() {
        let mut state = State {
            own: own_probe(1_000_000, false),
            ..State::default()
        };
        let now = 1_000_000 + INTERVAL_SECS;
        let mut page = FakePage::new(Ok("0.0.12".to_string())).publishing(Probe::Published);
        assert_eq!(
            run(None, &mut state, now, &mut page),
            Ok(Answer::Own(OWN.to_string()))
        );
        assert_eq!(state.own, own_probe(now, true));
    }

    /// The remembered probe belongs to one version: a build of another one
    /// asks about its own.
    #[test]
    fn a_probe_answer_for_another_version_is_not_reused() {
        let mut state = State {
            own: Some(OwnProbe {
                version: "0.0.12".to_string(),
                checked_at: 1_000_000,
                published: true,
            }),
            ..State::default()
        };
        let mut page = FakePage::new(Ok("0.0.12".to_string()));
        let answer = run(None, &mut state, 1_000_000, &mut page);
        assert_eq!(answer, Ok(Answer::Asked("0.0.12".to_string())));
        assert_eq!(page.probed, [OWN]);
    }

    /// Offline, a release that was published stays published; a version
    /// never seen published moves on to the newest-release answer.
    #[test]
    fn an_unreachable_probe_keeps_a_published_answer() {
        let now = INTERVAL_SECS * 30;
        let mut state = State {
            own: own_probe(0, true),
            ..State::default()
        };
        let mut page = FakePage::new(Err(Unresolved::Unreachable)).publishing(Probe::Unreachable);
        assert_eq!(
            run(None, &mut state, now, &mut page),
            Ok(Answer::Own(OWN.to_string()))
        );
        assert_eq!(state.own, own_probe(0, true), "nothing new was learned");

        let mut state = remembered(0, "0.0.12");
        let mut page = FakePage::new(Err(Unresolved::Unreachable)).publishing(Probe::Unreachable);
        assert_eq!(
            run(None, &mut state, now, &mut page),
            Ok(Answer::Stale("0.0.12".to_string()))
        );
        assert_eq!(state.own, None);
    }

    /// A copy that was not installed asks the page, and the answer is one the
    /// caller should write down.
    #[test]
    fn a_source_build_asks_the_page() {
        let mut page = FakePage::new(Ok("0.0.3".to_string()));
        let mut state = State::default();
        let answer = run(None, &mut state, 1_000_000, &mut page);
        assert_eq!(answer, Ok(Answer::Asked("0.0.3".to_string())));
        assert_eq!(page.asked_latest, 1);
        assert_eq!(state.checked_at, 1_000_000);
    }

    /// Inside the day, the answer from the last request is reused, so a run of
    /// builds makes one request between them.
    #[test]
    fn an_answer_inside_its_day_is_reused() {
        let mut page = FakePage::new(Ok("0.0.4".to_string()));
        let mut state = State {
            own: own_probe(1_000_000, false),
            ..remembered(1_000_000, "0.0.3")
        };
        let answer = run(None, &mut state, 1_000_000 + INTERVAL_SECS - 1, &mut page);
        assert_eq!(answer, Ok(Answer::Remembered("0.0.3".to_string())));
        assert_eq!(page.requests(), 0);
    }

    /// Once the day is up the page is asked again, and its answer wins over
    /// the remembered one.
    #[test]
    fn an_answer_older_than_a_day_is_asked_again() {
        let mut page = FakePage::new(Ok("0.0.4".to_string()));
        let answer = run(
            None,
            &mut remembered(1_000_000, "0.0.3"),
            1_000_000 + INTERVAL_SECS,
            &mut page,
        );
        assert_eq!(answer, Ok(Answer::Asked("0.0.4".to_string())));
        assert_eq!(page.asked_latest, 1);
    }

    /// Offline with an answer already on disk: the last answer the page gave
    /// stands, because it is the page's and not this binary's own version.
    #[test]
    fn an_unreachable_page_falls_back_to_the_last_answer() {
        let mut page = FakePage::new(Err(Unresolved::Unreachable)).publishing(Probe::Unreachable);
        let answer = run(
            None,
            &mut remembered(0, "0.0.3"),
            INTERVAL_SECS * 30,
            &mut page,
        );
        assert_eq!(answer, Ok(Answer::Stale("0.0.3".to_string())));
        assert_eq!(page.asked_latest, 1);
    }

    /// Offline with nothing on disk: no answer, and the message says the page
    /// could not be reached rather than naming a release.
    #[test]
    fn an_unreachable_page_with_nothing_remembered_fails() {
        let mut page = FakePage::new(Err(Unresolved::Unreachable)).publishing(Probe::Unreachable);
        let answer = run(None, &mut State::default(), 1_000_000, &mut page);
        assert_eq!(answer, Err(Unresolved::Unreachable));
    }

    /// A repository that has published nothing replaces a remembered answer
    /// rather than falling back to it: the page was reached, and this is what
    /// it said.
    #[test]
    fn a_repository_with_no_releases_answers_nothing() {
        let mut page = FakePage::new(Err(Unresolved::NoReleases));
        let answer = run(
            None,
            &mut remembered(0, "0.0.3"),
            INTERVAL_SECS * 30,
            &mut page,
        );
        assert_eq!(answer, Err(Unresolved::NoReleases));
    }

    /// GitHub redirects a published asset to its storage and answers 404 for
    /// one that is not there; anything else, or nothing, is not an answer.
    #[test]
    fn a_probe_reads_the_status_line() {
        let published = "HTTP/2 302 \r\n\
                         location: https://release-assets.githubusercontent.com/x\r\n";
        assert_eq!(probe_from_headers(published), Probe::Published);
        assert_eq!(probe_from_headers("HTTP/2 404 \r\n"), Probe::Missing);
        assert_eq!(
            probe_from_headers("  HTTP/1.1 404 Not Found\n"),
            Probe::Missing,
            "wget's indented server response"
        );
        assert_eq!(probe_from_headers("HTTP/2 503 \r\n"), Probe::Unreachable);
        assert_eq!(probe_from_headers(""), Probe::Unreachable);
        // A proxy's own answer comes first; the last status line is the
        // release page's.
        let proxied = "HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 404 \r\n";
        assert_eq!(probe_from_headers(proxied), Probe::Missing);
    }

    /// A copy built by cargo is not an installed one: the search walks up from
    /// the running executable, and a target directory holds no receipt. This
    /// is what keeps a development build from resolving to the release whose
    /// number it happens to carry.
    #[test]
    fn a_build_from_source_has_no_receipt() {
        assert_eq!(receipt_text(), None);
    }

    /// The remembered answer belongs to the user, not to a project, so it sits
    /// under the user cache directory rather than beside a build.
    #[test]
    fn the_remembered_answer_lives_under_the_user_cache() {
        let Some(path) = state_path() else {
            return;
        };
        assert!(path.ends_with("update-check"), "{}", path.display());
        assert!(
            path.parent().is_some_and(|p| p.ends_with("lumen")),
            "{}",
            path.display()
        );
        // And that path is the file the answer is read back from.
        assert_eq!(read_state(), read_state_at(&path));
    }

    /// The state file is the seam between one run and the next, so it has to
    /// survive the round trip on disk and read as empty when it is not there.
    #[test]
    fn the_remembered_answer_survives_a_round_trip() {
        let dir = std::env::temp_dir().join(format!("lumen-state-{}", std::process::id()));
        let path = dir.join("update-check");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(read_state_at(&path), State::default());
        write_state_at(&path, 1_754_697_600, Some("0.2.0"));
        assert_eq!(read_state_at(&path), remembered(1_754_697_600, "0.2.0"));
        write_state_at(&path, 42, None);
        assert_eq!(
            read_state_at(&path),
            State {
                checked_at: 42,
                latest: None,
                own: None,
            }
        );

        // The probe's answer survives too, and the update check's own write
        // of the newest release leaves it in place.
        let full = State {
            own: own_probe(7, true),
            ..remembered(5, "0.2.0")
        };
        write_full_state_at(&path, &full);
        assert_eq!(read_state_at(&path), full);
        write_state_at(&path, 9, Some("0.3.0"));
        assert_eq!(
            read_state_at(&path),
            State {
                own: own_probe(7, true),
                ..remembered(9, "0.3.0")
            }
        );
        let missing = State {
            own: own_probe(8, false),
            ..State::default()
        };
        write_full_state_at(&path, &missing);
        assert_eq!(read_state_at(&path), missing);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn location_header_yields_the_tag() {
        let headers = "HTTP/2 302 \r\n\
                       server: GitHub.com\r\n\
                       location: https://github.com/lumen-fx/lumen/releases/tag/v0.2.0\r\n\
                       content-length: 0\r\n";
        assert_eq!(parse_location_tag(headers).as_deref(), Some("v0.2.0"));
    }

    #[test]
    fn location_header_is_matched_case_insensitively_and_untrimmed() {
        let headers = "  Location: https://github.com/lumen-fx/lumen/releases/tag/v1.10.3\n";
        assert_eq!(parse_location_tag(headers).as_deref(), Some("v1.10.3"));
    }

    #[test]
    fn wget_following_marker_is_ignored() {
        let headers = "  HTTP/1.1 302 Found\n  \
                       Location: https://github.com/lumen-fx/lumen/releases/tag/v0.3.1 [following]\n";
        assert_eq!(parse_location_tag(headers).as_deref(), Some("v0.3.1"));
    }

    #[test]
    fn trailing_slash_and_last_header_win() {
        let headers = "location: https://example.invalid/releases/tag/v0.1.0/\n\
                       location: https://example.invalid/releases/tag/v0.4.0\n";
        assert_eq!(parse_location_tag(headers).as_deref(), Some("v0.4.0"));
    }

    #[test]
    fn headers_without_a_location_yield_nothing() {
        assert_eq!(parse_location_tag(""), None);
        assert_eq!(
            parse_location_tag("HTTP/2 200\r\ncontent-length: 0\r\n"),
            None
        );
        assert_eq!(
            parse_location_tag("relocation: https://example.invalid/x"),
            None
        );
        // A header with nothing after the colon names no tag either.
        assert_eq!(parse_location_tag("location:   \r\n"), None);
    }

    /// Trimmed from a `curl -fsSI` against a GitHub `releases/latest` URL, tag
    /// line and all.
    #[test]
    fn a_github_redirect_yields_a_version() {
        let headers = "HTTP/2 302 \r\n\
                       date: Sun, 09 Aug 2026 15:08:10 GMT\r\n\
                       content-type: text/html; charset=utf-8\r\n\
                       location: https://github.com/rust-lang/rust/releases/tag/1.97.1\r\n\
                       cache-control: no-cache\r\n\
                       content-length: 0\r\n";
        assert_eq!(version_from_headers(headers).as_deref(), Ok("1.97.1"));
    }

    #[test]
    fn a_repository_with_no_releases_says_so() {
        // GitHub sends `releases/latest` to the index when there is no tag.
        let headers = "HTTP/2 302 \r\n\
                       location: https://github.com/lumen-fx/lumen/releases\r\n";
        assert_eq!(version_from_headers(headers), Err(Unresolved::NoReleases));
    }

    #[test]
    fn a_request_that_did_not_get_through_says_so() {
        assert_eq!(version_from_headers(""), Err(Unresolved::Unreachable));
    }

    /// The two cases read differently, because the fix for each is different.
    #[test]
    fn the_two_failures_name_the_repository_or_the_page() {
        let empty = Unresolved::NoReleases.to_string();
        assert!(empty.contains(&repo()), "{empty}");
        let unreachable = Unresolved::Unreachable.to_string();
        assert!(unreachable.contains("releases/latest"), "{unreachable}");
    }

    #[test]
    fn versions_parse_with_and_without_the_v() {
        assert_eq!(parse_version("0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_version("v2.11.4"), Some((2, 11, 4)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("3"), Some((3, 0, 0)));
        assert_eq!(parse_version("0.2.0-rc.1"), Some((0, 2, 0)));
        assert_eq!(parse_version("0.2.0+build7"), Some((0, 2, 0)));
    }

    #[test]
    fn nonsense_versions_do_not_parse() {
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("latest"), None);
        assert_eq!(parse_version("releases"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("1.x.3"), None);
    }

    #[test]
    fn newer_compares_numerically_not_lexically() {
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(!is_newer("v0.9.0", "0.10.0"));
    }

    #[test]
    fn an_unparseable_version_is_never_newer() {
        assert!(!is_newer("latest", "0.1.0"));
        assert!(!is_newer("0.2.0", "not-a-version"));
    }

    /// A receipt line is a key and a value, so a path that merely contains the
    /// word `pinned` is not a pin.
    #[test]
    fn only_a_pinned_line_pins() {
        assert!(!is_pinned_receipt("file bin/pinned\n"));
        assert_eq!(
            receipt_field(RECEIPT, "target").as_deref(),
            Some("linux-x86_64")
        );
        assert_eq!(receipt_field(RECEIPT, "installer"), None);
    }

    /// The MSI installs into `%LOCALAPPDATA%\Programs\Lumen`, two levels
    /// above the receipt and one above the executable. Built out of `join`
    /// rather than a literal path so it reads the same on any host.
    #[test]
    fn the_receipt_sits_beside_the_install_prefix() {
        let prefix = PathBuf::from("C:")
            .join("Users")
            .join("dev")
            .join("AppData")
            .join("Local")
            .join("Programs")
            .join("Lumen");
        let exe = prefix.join("bin").join("lumenc.exe");
        let want = prefix.join("share").join("lumen").join("lumen.receipt");
        assert_eq!(receipt_path_from(&exe), Some(want));

        let prefix = PathBuf::from("home").join("dev").join(".lumen");
        let exe = prefix.join("bin").join("lumenc");
        let want = prefix.join("share").join("lumen").join("lumen.receipt");
        assert_eq!(receipt_path_from(&exe), Some(want));
    }

    #[test]
    fn an_executable_with_nothing_above_it_has_no_receipt() {
        assert_eq!(receipt_path_from(Path::new("lumenc")), None);
    }

    #[test]
    fn a_damaged_state_file_reads_as_never_checked() {
        assert_eq!(
            parse_state("garbage\nchecked notanumber\n"),
            State::default()
        );
        assert_eq!(parse_state(""), State::default());
    }

    /// The repository is one setting for every lookup: the page the newest
    /// release is read from and the release files are downloaded from are the
    /// same repository.
    #[test]
    fn the_urls_all_name_the_same_repository() {
        let repo = repo();
        assert!(latest_url().starts_with(&format!("https://github.com/{repo}/")));
        assert_eq!(
            asset_base(&Release::Version("1.2.3".to_string())),
            format!("https://github.com/{repo}/releases/download/v1.2.3")
        );
    }
}
