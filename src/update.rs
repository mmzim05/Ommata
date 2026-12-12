//! Updates from GitHub releases and problem reports to GitHub issues. Both go
//! through `curl` and `xdg-open`, which every desktop Linux has, so ommata
//! carries no HTTP or TLS code of its own.
//!
//! The newest version comes from where `releases/latest` redirects to, each
//! time ommata starts; the last answer is kept, so a known update shows at
//! once, even offline. An AppImage can replace itself: the new AppImage is
//! downloaded next to the running one, must match the checksum in the
//! release's `SHA256SUMS`, which must carry a valid signature of the release
//! key (`release-key.pub`), must start and report the expected version, and
//! only then takes its place.

use eframe::egui;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "https://github.com/mmzim05/Ommata";

/// The public half of the release key, the second line of `release-key.pub`.
/// A release is trusted only if its `SHA256SUMS` is signed by this key.
const RELEASE_KEY: &str = "RWRgTq/wOANtcKj3IwCXtAIbHnMIpuVv4u+E7LZRrIo/7n6pOvVPtYjN";

/// Where the update stands.
#[derive(Clone, PartialEq, Debug)]
pub enum State {
    /// Not checked this session.
    Unknown,
    Checking,
    UpToDate,
    /// Checking failed, with this error.
    CheckFailed(String),
    /// This version is out.
    Available(String),
    /// Downloading this version.
    Downloading(String),
    /// This version replaced the AppImage; it runs from the next start.
    Installed(String),
    /// Installing this version failed, with this error.
    Failed(String, String),
}

/// Update state shared with the background thread.
#[derive(Clone)]
pub struct Updater {
    state: Arc<Mutex<State>>,
    ctx: egui::Context,
}

impl Updater {
    /// With `automatic`, offer the update the last check found, and check
    /// again in the background.
    pub fn new(ctx: &egui::Context, automatic: bool) -> Self {
        let known = check_mark()
            .and_then(|mark| std::fs::read_to_string(mark).ok())
            .map(|text| text.trim().to_string())
            .filter(|latest| is_newer(latest, VERSION));
        let updater = Self {
            state: Arc::new(Mutex::new(State::Unknown)),
            ctx: ctx.clone(),
        };
        match known {
            Some(latest) if automatic => {
                updater.set(State::Available(latest));
                updater.refresh();
            }
            _ if automatic => updater.check(),
            _ => {}
        }
        updater
    }

    /// Check quietly while the update the last check found is offered; a
    /// newer one replaces it, unless installing has started.
    fn refresh(&self) {
        let thread = self.clone();
        std::thread::spawn(move || {
            let Ok(latest) = latest_version() else {
                return;
            };
            remember(&latest);
            let offered =
                matches!(thread.state(), State::Available(old) if is_newer(&latest, &old));
            if offered {
                thread.set(State::Available(latest));
            }
        });
    }

    /// Ask GitHub for the newest release now.
    pub fn check(&self) {
        self.set(State::Checking);
        let thread = self.clone();
        std::thread::spawn(move || {
            let state = match latest_version() {
                Ok(latest) => {
                    remember(&latest);
                    if is_newer(&latest, VERSION) {
                        State::Available(latest)
                    } else {
                        State::UpToDate
                    }
                }
                Err(error) => State::CheckFailed(error),
            };
            thread.set(state);
        });
    }

    pub fn state(&self) -> State {
        ommata_core::lock(&self.state).clone()
    }

    fn set(&self, state: State) {
        *ommata_core::lock(&self.state) = state;
        self.ctx.request_repaint();
    }

    /// Download and install `version` over the running AppImage.
    pub fn install(&self, version: String) {
        let Some(appimage) = appimage() else {
            return;
        };
        self.set(State::Downloading(version.clone()));
        let thread = self.clone();
        std::thread::spawn(move || {
            let state = match replace_appimage(&appimage, &version) {
                Ok(()) => State::Installed(version),
                Err(error) => State::Failed(version, error),
            };
            thread.set(state);
        });
    }
}

/// The running AppImage, which the AppImage runtime names in `$APPIMAGE`.
pub fn appimage() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
}

/// Start the installed AppImage on `file` and let this instance quit.
pub fn restart(file: Option<&Path>) -> Result<(), String> {
    let appimage = appimage().ok_or("not running as an AppImage")?;
    Command::new(appimage)
        .args(file)
        .spawn()
        .map(drop)
        .map_err(|error| error.to_string())
}

/// The release page of `version`.
pub fn release_url(version: &str) -> String {
    format!("{REPO}/releases/tag/v{version}")
}

/// Every release, with its notes.
pub fn releases_url() -> String {
    format!("{REPO}/releases")
}

/// Open `url` in the browser.
pub fn open_url(url: &str) -> Result<(), String> {
    Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map(drop)
        .map_err(|error| format!("couldn't open the browser: {error}"))
}

/// How this copy was installed.
pub fn install_kind() -> &'static str {
    if appimage().is_some() {
        "AppImage"
    } else if is_system_package() {
        "system package"
    } else {
        "built from source"
    }
}

/// Whether this copy is a distribution package (installed under /usr by
/// pacman), which updates with the rest of the system.
pub fn is_system_package() -> bool {
    std::env::current_exe().is_ok_and(|path| path.starts_with("/usr/bin"))
}

/// A new GitHub issue from the bug report form, with the version and the
/// system details filled in.
pub fn report_url(details: &str) -> String {
    format!(
        "{REPO}/issues/new?template=bug_report.yml&version={}&environment={}",
        encode(&format!("{VERSION} ({})", install_kind())),
        encode(details)
    )
}

/// A new GitHub issue from the feature request form.
pub fn feature_url() -> String {
    format!("{REPO}/issues/new?template=feature_request.yml")
}

/// What a problem report says about the system: distro, desktop, the GPU as
/// Vulkan names it, and how video decodes.
pub fn system_details(renderer: &str, video: &str) -> String {
    let desktop = [
        std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        std::env::var("XDG_SESSION_TYPE").unwrap_or_default(),
    ]
    .join(" ");
    format!(
        "- System: {}\n- Desktop: {}\n- GPU: {renderer}\n- Video decoding: {video}",
        os_name(),
        desktop.trim()
    )
}

fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("PRETTY_NAME="))
                .map(|name| name.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "Linux".into())
}

/// Percent-encode for a URL query value.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// The file that keeps the newest version the last check found.
fn check_mark() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(dir.join("ommata/update-check"))
}

/// Keep `latest` for the next start.
fn remember(latest: &str) {
    if let Some(mark) = check_mark() {
        if let Some(dir) = mark.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&mark, latest);
    }
}

/// The newest release's version, from where `releases/latest` redirects
/// (`.../releases/tag/vX.Y.Z`).
fn latest_version() -> Result<String, String> {
    let output = Command::new("curl")
        .args(["-fsS", "--max-time", "15", "-o", "/dev/null"])
        .args(["-w", "%{redirect_url}"])
        .arg(format!("{REPO}/releases/latest"))
        .output()
        .map_err(|error| format!("couldn't run curl: {error}"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(error.trim().trim_start_matches("curl: ").to_string());
    }
    let url = String::from_utf8_lossy(&output.stdout);
    url.trim()
        .rsplit_once("/tag/v")
        .map(|(_, version)| version)
        .filter(|version| parse(version).is_some())
        .map(str::to_string)
        .ok_or_else(|| "no release found".into())
}

fn parse(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.').map(|part| part.parse().ok());
    let parsed = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(parsed)
}

fn is_newer(version: &str, than: &str) -> bool {
    parse(version)
        .zip(parse(than))
        .is_some_and(|(version, than)| version > than)
}

/// The text at `url`, fetched with curl.
fn fetch(url: &str) -> Result<String, String> {
    let output = Command::new("curl")
        .args(["-fsSL", "--max-time", "60", url])
        .output()
        .map_err(|error| format!("couldn't run curl: {error}"))?;
    if !output.status.success() {
        return Err(format!("couldn't fetch {url} ({})", output.status));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("{url} is not text"))
}

/// The SHA-256 of the file at `path`, as lowercase hex.
fn sha256_of(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut block = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut block).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&block[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Check `file` (named `name` in the release) against `sums`, a `SHA256SUMS`
/// text whose minisign signature `signature` was made with `key`. An
/// unsigned, wrongly signed, tampered or missing entry all refuse.
fn verify_download(
    key: &str,
    sums: &str,
    signature: &str,
    name: &str,
    file: &Path,
) -> Result<(), String> {
    let key = minisign_verify::PublicKey::from_base64(key)
        .map_err(|error| format!("the release key is unusable: {error}"))?;
    let signature = minisign_verify::Signature::decode(signature)
        .map_err(|error| format!("the signature is unreadable: {error}"))?;
    key.verify(sums.as_bytes(), &signature, false)
        .map_err(|_| "the checksums are not signed by the release key".to_string())?;
    let expected = sums
        .lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        .find(|(_, listed)| listed.trim_start_matches(['*', ' ']) == name)
        .map(|(hash, _)| hash.to_ascii_lowercase())
        .ok_or_else(|| format!("{name} is not in the signed checksums"))?;
    if sha256_of(file)? != expected {
        return Err(format!(
            "the download does not match its signed checksum: {name} is damaged or was changed"
        ));
    }
    Ok(())
}

/// Download `version` next to `appimage`, check its signature and checksum
/// and that it starts, then rename it over `appimage`. The running instance
/// keeps its open copy until it quits.
fn replace_appimage(appimage: &Path, version: &str) -> Result<(), String> {
    let base = format!("{REPO}/releases/download/v{version}");
    let name = format!("ommata-{version}-x86_64.AppImage");
    let url = format!("{base}/{name}");
    let mut download = appimage.as_os_str().to_owned();
    download.push(".new");
    let download = PathBuf::from(download);
    let result = (|| {
        let status = Command::new("curl")
            .args(["-fsSL", "--max-time", "600", "-o"])
            .arg(&download)
            .arg(&url)
            .status()
            .map_err(|error| format!("couldn't run curl: {error}"))?;
        if !status.success() {
            return Err(format!("download failed (curl exit code {status})"));
        }
        let sums = fetch(&format!("{base}/SHA256SUMS"))?;
        let signature = fetch(&format!("{base}/SHA256SUMS.minisig"))?;
        verify_download(RELEASE_KEY, &sums, &signature, &name, &download)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&download, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| error.to_string())?;
        let output = Command::new(&download)
            .arg("--version")
            .output()
            .map_err(|error| format!("the new version doesn't start: {error}"))?;
        let reported = String::from_utf8_lossy(&output.stdout);
        if reported.trim() != format!("ommata {version}") {
            return Err(format!(
                "the download reports {:?}, not ommata {version}",
                reported.trim()
            ));
        }
        std::fs::rename(&download, appimage).map_err(|error| error.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&download);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("0.2", "0.1.0"));
        assert!(!is_newer("0.2.0-rc1", "0.1.0"));
    }

    // A throwaway key made for these tests, and a SHA256SUMS it signed.
    const TEST_KEY: &str = "RWTWhrnHAsSlFrJ90wZhG7uZ6EbwerM04XGqbVhD1BtMUxn+nCp+10bM";
    const TEST_NAME: &str = "ommata-9.9.9-x86_64.AppImage";
    const TEST_SUMS: &str = "8b408ed68dfd56d503752ff2ee2ecb3c0ffa55a26f6fa107bd4444c3943ee6e1  ommata-9.9.9-x86_64.AppImage\n";
    const TEST_SIGNATURE: &str = "untrusted comment: test\n\
RUTWhrnHAsSlFo4e7S2PYxXM/OGI7NtYwDdqx1CL//GC8Cv6oLnGW4CK7+q30ybyFMIwOxt6ctEfd3l4Q60ewffzTzBhW3w5xAQ=\n\
trusted comment: timestamp:1797048266\tfile:SHA256SUMS\thashed\n\
fvz8OMYaJpLoxpbDpewh+GXchKRLY32Cozl7uO3Mlqg5yguWhTayDC1V+eUx2Pq3CENW4eHR9ZPJW9QZ5zVTAA==\n";

    fn download(content: &str) -> (std::path::PathBuf, impl Drop) {
        struct Remove(std::path::PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ommata-verify-{}-{count}.AppImage",
            std::process::id()
        ));
        std::fs::write(&path, content).unwrap();
        (path.clone(), Remove(path))
    }

    #[test]
    fn a_signed_matching_download_passes() {
        let (file, _guard) = download("appimage");
        let checked = verify_download(TEST_KEY, TEST_SUMS, TEST_SIGNATURE, TEST_NAME, &file);
        assert_eq!(checked, Ok(()));
    }

    #[test]
    fn a_damaged_download_is_refused() {
        let (file, _guard) = download("appimagX");
        let error =
            verify_download(TEST_KEY, TEST_SUMS, TEST_SIGNATURE, TEST_NAME, &file).unwrap_err();
        assert!(error.contains("does not match"), "{error}");
    }

    #[test]
    fn changed_checksums_are_refused() {
        // The attacker swaps both the file and its line in SHA256SUMS.
        let (file, _guard) = download("evil");
        let sums = format!("{}  {TEST_NAME}\n", "0".repeat(64));
        let error = verify_download(TEST_KEY, &sums, TEST_SIGNATURE, TEST_NAME, &file).unwrap_err();
        assert!(error.contains("not signed"), "{error}");
    }

    #[test]
    fn a_signature_of_another_key_is_refused() {
        let (file, _guard) = download("appimage");
        // The release key did not sign these checksums.
        let error =
            verify_download(RELEASE_KEY, TEST_SUMS, TEST_SIGNATURE, TEST_NAME, &file).unwrap_err();
        assert!(error.contains("not signed"), "{error}");
    }

    #[test]
    fn a_file_missing_from_the_checksums_is_refused() {
        let (file, _guard) = download("appimage");
        let error = verify_download(
            TEST_KEY,
            TEST_SUMS,
            TEST_SIGNATURE,
            "ommata-1.0.0-x86_64.AppImage",
            &file,
        )
        .unwrap_err();
        assert!(error.contains("not in the signed checksums"), "{error}");
    }

    #[test]
    fn a_missing_signature_is_refused() {
        let (file, _guard) = download("appimage");
        let error = verify_download(TEST_KEY, TEST_SUMS, "", TEST_NAME, &file).unwrap_err();
        assert!(error.contains("unreadable"), "{error}");
    }

    #[test]
    fn the_embedded_release_key_matches_the_file_in_the_repo() {
        let file = include_str!("../release-key.pub");
        assert_eq!(file.lines().nth(1), Some(RELEASE_KEY));
    }

    #[test]
    fn encodes_query_values() {
        assert_eq!(encode("0.1.0 (AppImage)"), "0.1.0%20%28AppImage%29");
        assert_eq!(encode("- GPU: a/b\n"), "-%20GPU%3A%20a%2Fb%0A");
    }
}

#[cfg(test)]
mod network_tests {
    /// Downloads a real release over a scratch file:
    /// OMMATA_TEST_UPDATE=/tmp/x.AppImage cargo test -- --ignored replaces
    #[test]
    #[ignore]
    fn replaces_appimage_with_release() {
        let path = std::path::PathBuf::from(std::env::var("OMMATA_TEST_UPDATE").unwrap());
        std::fs::write(&path, "old").unwrap();
        let latest = super::latest_version().unwrap();
        super::replace_appimage(&path, &latest).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 1_000_000);
    }
}
