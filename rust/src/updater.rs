//! Auto-update checker for Ceiling
//! Checks GitHub releases for new versions and handles background downloads

use crate::settings::UpdateChannel;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::watch;

#[cfg(target_os = "windows")]
mod signature;

const GITHUB_REPO: &str = "btsouth/ceiling";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// State of the update download process
#[derive(Debug, Clone, PartialEq, Default)]
pub enum UpdateState {
    /// No update available or not checked
    #[default]
    Idle,
    /// Update available but not downloaded
    Available,
    /// Currently downloading with progress (0.0 to 1.0)
    Downloading(f32),
    /// Download complete, ready to install
    Ready(PathBuf),
    /// Download or install failed
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateDelivery {
    Installer,
    Manual,
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
    pub expected_sha256: Option<String>,
    #[allow(dead_code)]
    pub release_url: String,
    #[allow(dead_code)]
    pub release_notes: String,
    pub delivery: UpdateDelivery,
}

impl UpdateInfo {
    pub fn supports_auto_apply(&self) -> bool {
        self.delivery == UpdateDelivery::Installer
    }

    pub fn supports_auto_download(&self) -> bool {
        // Authenticode is the independent trust check. If we cannot verify the
        // installer signature, do not auto-download it.
        installer_signature_verification_available()
            && self.delivery == UpdateDelivery::Installer
            && self.expected_sha256.is_some()
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    body: Option<String>,
    assets: Vec<GitHubAsset>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    #[allow(dead_code)]
    prerelease: bool,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

/// Why an update check could not decide whether a newer release exists.
///
/// Idle / "up to date" is only a successful "latest is not newer". A GitHub
/// 403, a dropped connection, or unreadable JSON is this error, not current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckError {
    /// HTTP client could not be constructed.
    Client,
    /// Transport failure talking to GitHub.
    Network,
    /// GitHub answered, but not with a successful release payload.
    Http { status: u16 },
    /// Body was not a release JSON object/array we can read.
    Parse,
}

impl UpdateCheckError {
    /// Safe, user-facing sentence. No URLs, bodies, or raw error chains.
    ///
    /// Localized here rather than in the surface that shows it: this is the
    /// whole sentence the user reads, and About used to glue an English one
    /// onto a translated prefix.
    pub fn user_message(&self) -> String {
        crate::locale::get_text(
            crate::locale::current_language(),
            match self {
                Self::Client | Self::Network => crate::locale::LocaleKey::UpdateErrorNetwork,
                Self::Http { .. } => crate::locale::LocaleKey::UpdateErrorHttp,
                Self::Parse => crate::locale::LocaleKey::UpdateErrorParse,
            },
        )
    }
}

/// Check for updates from GitHub releases
///
/// When `channel` is `UpdateChannel::Beta`, includes pre-release versions.
/// When `channel` is `UpdateChannel::Stable`, only considers stable releases.
///
/// `Ok(Some)` is a newer release. `Ok(None)` is a successful "no newer
/// release". Failures are `Err` so callers cannot treat them as current.
#[allow(dead_code)]
pub async fn check_for_updates() -> Result<Option<UpdateInfo>, UpdateCheckError> {
    check_for_updates_with_channel(UpdateChannel::Stable).await
}

/// Check for updates from GitHub releases with a specific channel
///
/// When `channel` is `UpdateChannel::Beta`, includes pre-release versions.
/// When `channel` is `UpdateChannel::Stable`, only considers stable releases.
///
/// SBS-931: only a successful "latest is not newer" is `Ok(None)` (Idle).
/// Network, HTTP, and parse failures are `Err`.
pub async fn check_for_updates_with_channel(
    channel: UpdateChannel,
) -> Result<Option<UpdateInfo>, UpdateCheckError> {
    let client = update_client().ok_or(UpdateCheckError::Client)?;
    let response = client
        .get(release_url(channel))
        .send()
        .await
        .map_err(|_| UpdateCheckError::Network)?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|_| UpdateCheckError::Network)?;
    let Some(release) = interpret_release_http(status, &body, channel)? else {
        return Ok(None);
    };
    Ok(update_from_release(release))
}

fn release_url(channel: UpdateChannel) -> String {
    match channel {
        UpdateChannel::Beta => format!("https://api.github.com/repos/{}/releases", GITHUB_REPO),
        UpdateChannel::Stable => {
            format!(
                "https://api.github.com/repos/{}/releases/latest",
                GITHUB_REPO
            )
        }
    }
}

fn update_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent("Ceiling")
        .build()
        .ok()
}

/// Classify a GitHub releases HTTP response.
///
/// A non-success status or unreadable body is an error, not "no update".
/// The release to consider, or `None` when the listing simply has none.
///
/// A beta listing with nothing published yet, or only drafts, is a successful
/// answer meaning "no release to offer". Reporting it as a failure made a new
/// or draft-only repository read as "Could not check for updates" on About.
fn interpret_release_http(
    status: reqwest::StatusCode,
    body: &[u8],
    channel: UpdateChannel,
) -> Result<Option<GitHubRelease>, UpdateCheckError> {
    if !status.is_success() {
        tracing::debug!("GitHub API returned status: {status}");
        return Err(UpdateCheckError::Http {
            status: status.as_u16(),
        });
    }

    match channel {
        UpdateChannel::Beta => {
            let releases: Vec<GitHubRelease> =
                serde_json::from_slice(body).map_err(|_| UpdateCheckError::Parse)?;
            Ok(releases.into_iter().find(|r| !r.draft))
        }
        UpdateChannel::Stable => serde_json::from_slice(body)
            .map(Some)
            .map_err(|_| UpdateCheckError::Parse),
    }
}

/// `Some` only when the remote tag is newer than this build. A readable
/// same-or-older release is `None` (current), not a failure.
fn update_from_release(release: GitHubRelease) -> Option<UpdateInfo> {
    let remote_version = remote_version_from_tag(&release.tag_name);
    if is_newer_version(remote_version, CURRENT_VERSION) {
        select_release_target(&release)
    } else {
        None
    }
}

fn remote_version_from_tag(tag_name: &str) -> &str {
    tag_name
        .trim_start_matches('v')
        .split('-')
        .next()
        .unwrap_or(tag_name)
}

fn select_release_target(release: &GitHubRelease) -> Option<UpdateInfo> {
    let installer = release
        .assets
        .iter()
        .find(|a| is_installer_asset_name(&a.name));

    let (download_url, delivery, expected_sha256) = if let Some(asset) = installer {
        (
            asset.browser_download_url.clone(),
            UpdateDelivery::Installer,
            asset
                .digest
                .as_deref()
                .and_then(parse_sha256_digest)
                .map(str::to_string),
        )
    } else {
        (release.html_url.clone(), UpdateDelivery::Manual, None)
    };

    Some(UpdateInfo {
        version: release.tag_name.clone(),
        download_url,
        expected_sha256,
        release_url: release.html_url.clone(),
        release_notes: release.body.clone().unwrap_or_default(),
        delivery,
    })
}

/// GitHub-delivered installer the self-updater may download and run. The
/// `-Store-Setup.exe` asset is the Microsoft Store bundle (300+ MiB), not an
/// update for a GitHub install, so it never qualifies even when GitHub lists
/// it first.
fn is_installer_asset_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with("-store-setup.exe") {
        return false;
    }
    lower.ends_with("-setup.exe") || lower.ends_with(".msi")
}

fn parse_version_triplet(v: &str) -> (u32, u32, u32) {
    let parts: Vec<u32> = v.split('.').filter_map(|p| p.parse().ok()).collect();
    (
        parts.first().copied().unwrap_or(0),
        parts.get(1).copied().unwrap_or(0),
        parts.get(2).copied().unwrap_or(0),
    )
}

fn installer_version_from_name(name: &str) -> Option<(u32, u32, u32)> {
    // Keep pending-install detection in step with release selection: a cached
    // Store bundle is never an update to apply.
    if !is_installer_asset_name(name) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .strip_suffix("-setup.exe")
        .or_else(|| lower.strip_suffix(".msi"))?;
    parse_installer_stem_version(stem)
}

/// Like [`installer_version_from_name`], but also recognizes cached Microsoft
/// Store bundles (`*-Store-Setup.exe`) so [`prune_superseded_downloads`] can
/// reclaim superseded 300+ MiB bundles without ever selecting them to apply.
fn prunable_installer_version_from_name(name: &str) -> Option<(u32, u32, u32)> {
    if let Some(version) = installer_version_from_name(name) {
        return Some(version);
    }
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix("-store-setup.exe")?;
    parse_installer_stem_version(stem)
}

fn parse_installer_stem_version(stem: &str) -> Option<(u32, u32, u32)> {
    let version_candidate = stem.split_once('-').map(|(_, rest)| rest).unwrap_or(stem);
    let version_text: String = version_candidate
        .chars()
        .skip_while(|ch| !ch.is_ascii_digit())
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();

    if version_text.is_empty() {
        return None;
    }

    let version = parse_version_triplet(&version_text);
    if version == (0, 0, 0) {
        return None;
    }

    Some(version)
}

fn parse_sha256_digest(digest: &str) -> Option<&str> {
    let (algo, hex) = digest.split_once(':')?;
    if !algo.eq_ignore_ascii_case("sha256") {
        return None;
    }

    let hex = hex.trim();
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex)
    } else {
        None
    }
}

/// Compare semantic versions, returns true if remote is newer
fn is_newer_version(remote: &str, current: &str) -> bool {
    let remote_v = parse_version_triplet(remote);
    let current_v = parse_version_triplet(current);

    remote_v > current_v
}

/// Get the current version
#[allow(dead_code)]
pub fn current_version() -> &'static str {
    CURRENT_VERSION
}

/// How long the update client waits for a connection before giving up.
const UPDATE_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long an update download may go without receiving any bytes.
const DOWNLOAD_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Get the download directory for updates
fn get_download_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|p| p.join("Ceiling").join("updates"))
}

/// Download an update with progress reporting
///
/// Returns a receiver that will receive progress updates (0.0 to 1.0)
/// and the final downloaded file path on completion.
pub async fn download_update(
    update_info: &UpdateInfo,
    progress_tx: watch::Sender<UpdateState>,
) -> Result<PathBuf, String> {
    validate_auto_download(update_info)?;

    // Clear out installers this build has already outgrown before adding
    // another one, so the cache cannot grow without bound.
    prune_superseded_downloads();

    let file_path = prepare_download_path(update_info)?;
    let response = start_download(&update_info.download_url).await?;
    write_download_response(response, &file_path, &progress_tx).await?;
    verify_download_hash(&file_path, expected_update_sha256(update_info)?).await?;
    verify_download_signature(&file_path).await?;

    // Signal download complete
    let _ = progress_tx.send(UpdateState::Ready(file_path.clone()));

    Ok(file_path)
}

fn installer_signature_verification_available() -> bool {
    cfg!(target_os = "windows")
}

fn validate_auto_download(update_info: &UpdateInfo) -> Result<(), String> {
    if update_info.supports_auto_download() {
        Ok(())
    } else {
        Err("This update must be downloaded manually from the release page.".to_string())
    }
}

fn prepare_download_path(update_info: &UpdateInfo) -> Result<PathBuf, String> {
    let download_dir =
        get_download_dir().ok_or_else(|| "Could not determine download directory".to_string())?;

    std::fs::create_dir_all(&download_dir)
        .map_err(|e| format!("Failed to create download directory: {}", e))?;

    Ok(download_dir.join(download_filename(&update_info.download_url)))
}

fn download_filename(download_url: &str) -> String {
    download_url
        .split('/')
        .next_back()
        .unwrap_or("Ceiling-Setup.exe")
        .to_string()
}

fn expected_update_sha256(update_info: &UpdateInfo) -> Result<&str, String> {
    update_info
        .expected_sha256
        .as_deref()
        .ok_or_else(|| "Missing SHA256 digest for update asset".to_string())
}

fn update_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent("Ceiling")
        .connect_timeout(UPDATE_CONNECT_TIMEOUT)
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

async fn start_download(download_url: &str) -> Result<reqwest::Response, String> {
    let response = await_response_headers(
        update_http_client()?.get(download_url).send(),
        DOWNLOAD_STALL_TIMEOUT,
    )
    .await?;

    if response.status().is_success() {
        Ok(response)
    } else {
        Err(format!(
            "Download failed with status: {}",
            response.status()
        ))
    }
}

/// Wait for the response headers, failing after `timeout`.
///
/// `connect_timeout` only covers the connection. A server that accepts it and
/// then never answers kept `send()` waiting forever, with the state stuck at
/// Downloading. The body has its own per-chunk deadline, so a healthy large
/// download can still take as long as it needs.
async fn await_response_headers<F, T, E>(send: F, timeout: std::time::Duration) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    tokio::time::timeout(timeout, send)
        .await
        .map_err(|_| {
            format!(
                "Failed to start download: no response for {} seconds",
                timeout.as_secs()
            )
        })?
        .map_err(|e| format!("Failed to start download: {}", e))
}

async fn write_download_response(
    response: reqwest::Response,
    file_path: &Path,
    progress_tx: &watch::Sender<UpdateState>,
) -> Result<(), String> {
    let total_size = response.content_length().unwrap_or(0);
    let result = write_download_stream(
        response.bytes_stream(),
        total_size,
        file_path,
        progress_tx,
        DOWNLOAD_STALL_TIMEOUT,
    )
    .await;
    if result.is_err() {
        // A partial installer is never applied; do not leave it in staging.
        let _ = tokio::fs::remove_file(file_path).await;
    }
    result
}

/// Copy a download body to disk, failing if no bytes arrive for `stall_timeout`.
///
/// A connection that dies without a reset (sleep and resume, a Wi-Fi roam, a
/// dropped VPN) never ends the stream. Without the per-chunk deadline the task
/// waited forever, the state stayed at Downloading, and every later check and
/// download was skipped until the app was restarted.
async fn write_download_stream<S, B, E>(
    mut stream: S,
    total_size: u64,
    file_path: &Path,
    progress_tx: &watch::Sender<UpdateState>,
    stall_timeout: std::time::Duration,
) -> Result<(), String>
where
    S: futures::Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
    E: std::fmt::Display,
{
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    let mut downloaded: u64 = 0;
    let mut file = tokio::fs::File::create(file_path)
        .await
        .map_err(|e| format!("Failed to create file: {}", e))?;

    loop {
        let next = tokio::time::timeout(stall_timeout, stream.next())
            .await
            .map_err(|_| {
                format!(
                    "Download stalled: no data received for {} seconds",
                    stall_timeout.as_secs()
                )
            })?;
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk.map_err(|e| format!("Error downloading chunk: {}", e))?;
        let chunk = chunk.as_ref();
        file.write_all(chunk)
            .await
            .map_err(|e| format!("Failed to write chunk: {}", e))?;

        downloaded += chunk.len() as u64;
        send_download_progress(progress_tx, downloaded, total_size);
    }

    file.flush()
        .await
        .map_err(|e| format!("Failed to flush file: {}", e))
}

fn send_download_progress(
    progress_tx: &watch::Sender<UpdateState>,
    downloaded: u64,
    total_size: u64,
) {
    let progress = if total_size > 0 {
        (downloaded as f32 / total_size as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let _ = progress_tx.send(UpdateState::Downloading(progress));
}

/// Verify the SHA256 hash of a downloaded file against release metadata.
async fn verify_download_hash(file_path: &PathBuf, expected_hash: &str) -> Result<(), String> {
    let actual = sha256_file_async(file_path).await?;
    if let Err(e) = verify_sha256_hex(&actual, expected_hash) {
        let _ = std::fs::remove_file(file_path);
        return Err(e);
    }

    tracing::info!("SHA256 verification passed for {:?}", file_path);
    Ok(())
}

/// Verify the Authenticode signature without blocking the async download task.
/// A file that fails this independent trust check must never reach `Ready`.
async fn verify_download_signature(file_path: &Path) -> Result<(), String> {
    let path = file_path.to_path_buf();
    let result = match tokio::task::spawn_blocking(move || verify_installer_signature(&path)).await
    {
        Ok(result) => result,
        Err(error) => Err(format!(
            "Installer signature verification task failed: {error}"
        )),
    };

    if let Err(error) = result {
        return Err(reject_and_delete_installer(file_path, error));
    }

    tracing::info!(path = %file_path.display(), "Authenticode verification passed");
    Ok(())
}

/// Re-verify an installer immediately before launching it.
pub fn verify_installer_hash(file_path: &Path, expected_hash: &str) -> Result<(), String> {
    let actual = sha256_file(file_path)?;
    verify_sha256_hex(&actual, expected_hash)
}

/// Validate the installer's Authenticode chain and the exact Ceiling publisher
/// identity. This is intentionally independent of GitHub's SHA256 metadata.
pub fn verify_installer_signature(file_path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        signature::verify(file_path)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = file_path;
        Err("Automatic installer signature verification is only available on Windows.".to_string())
    }
}

#[cfg(windows)]
fn verify_installer_signature_or_delete(file_path: &Path) -> Result<(), String> {
    match verify_installer_signature(file_path) {
        Ok(()) => Ok(()),
        Err(error) => Err(reject_and_delete_installer(file_path, error)),
    }
}

fn reject_and_delete_installer(file_path: &Path, reason: String) -> String {
    match std::fs::remove_file(file_path) {
        Ok(()) => format!("{reason} The downloaded file was removed."),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => reason,
        Err(error) => {
            tracing::warn!(
                path = %file_path.display(),
                %error,
                "failed to delete rejected update installer"
            );
            format!(
                "{reason} Ceiling could not remove the downloaded file; delete it before retrying."
            )
        }
    }
}

fn verify_sha256_hex(actual_hash: &str, expected_hash: &str) -> Result<(), String> {
    let expected = expected_hash.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid SHA256 digest provided for update asset".to_string());
    }

    if actual_hash != expected {
        return Err("SHA256 mismatch. Download may be corrupted or tampered.".to_string());
    }

    Ok(())
}

async fn sha256_file_async(file_path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};

    let file_bytes = tokio::fs::read(file_path)
        .await
        .map_err(|e| format!("Failed to read downloaded file for hashing: {}", e))?;

    let mut hasher = Sha256::new();
    hasher.update(&file_bytes);
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn sha256_file(file_path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};

    let file_bytes = std::fs::read(file_path)
        .map_err(|e| format!("Failed to read downloaded file for hashing: {}", e))?;

    let mut hasher = Sha256::new();
    hasher.update(&file_bytes);
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Start background download of an update
///
/// Returns a receiver that can be polled for progress updates.
#[allow(dead_code)]
pub fn start_background_download(
    update_info: UpdateInfo,
) -> (
    Arc<watch::Receiver<UpdateState>>,
    std::thread::JoinHandle<()>,
) {
    let (tx, rx) = watch::channel(UpdateState::Available);
    let rx = Arc::new(rx);

    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            match download_update(&update_info, tx.clone()).await {
                Ok(_path) => {
                    // UpdateState::Ready is already sent by download_update
                }
                Err(e) => {
                    let _ = tx.send(UpdateState::Failed(e));
                }
            }
        });
    });

    (rx, handle)
}

/// Apply a downloaded update by spawning the installer and exiting
///
/// This function will:
/// 1. Spawn the installer executable
/// 2. Exit the current application
///
/// The installer should handle upgrading the application while it's closed.
pub fn apply_update(installer_path: &PathBuf) -> Result<(), String> {
    apply_update_then(installer_path, AfterInstall::Relaunch)
}

/// What the update helper does once the installer has finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterInstall {
    /// "Install and restart": bring Ceiling back, also when the installer
    /// failed, so the user is not left without the app.
    Relaunch,
    /// Install on quit: the user asked to quit, so Ceiling stays closed.
    StayClosed,
}

/// Apply a downloaded update and exit, choosing what happens afterwards.
pub fn apply_update_then(
    installer_path: &PathBuf,
    after_install: AfterInstall,
) -> Result<(), String> {
    launch_update_installer(installer_path, after_install)?;

    // Exit the application to allow the installer to proceed
    std::process::exit(0);
}

/// Verify the staged installer and start the helper that runs it once this
/// process has exited. Returns without exiting, so a caller that is already
/// quitting can finish its normal shutdown.
pub fn launch_update_installer(
    installer_path: &PathBuf,
    after_install: AfterInstall,
) -> Result<(), String> {
    // Verify the file exists
    if !installer_path.exists() {
        return Err(format!("Installer not found: {:?}", installer_path));
    }

    let file_name = installer_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if !is_installer_asset_name(file_name) {
        return Err(
            "Downloaded update is not an installer. Open the release page to update manually."
                .to_string(),
        );
    }

    #[cfg(target_os = "windows")]
    verify_installer_signature_or_delete(installer_path)?;

    #[cfg(target_os = "windows")]
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(reason) = update_would_not_replace_this_copy(&current_exe)
    {
        return Err(reason);
    }

    #[cfg(target_os = "windows")]
    spawn_windows_installer(
        installer_path,
        &windows_update_relaunch_path(
            &std::env::current_exe()
                .map_err(|e| format!("Failed to determine current executable for restart: {e}"))?,
        ),
        after_install,
    )?;

    #[cfg(not(target_os = "windows"))]
    let _ = after_install;

    #[cfg(not(target_os = "windows"))]
    {
        use std::process::Command;

        Command::new(installer_path)
            .spawn()
            .map_err(|e| format!("Failed to launch installer: {}", e))?;
    }

    Ok(())
}

/// Where the official installer puts Ceiling, as recorded by its own
/// Add/Remove Programs registration.
#[cfg(target_os = "windows")]
fn registered_install_dir() -> Option<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\io.github.tsouth89.ceiling_is1",
        )
        .ok()?
        .get_value::<String, _>("InstallLocation")
        .ok()
        .and_then(|location| parse_install_location(&location))
}

/// Turn a raw `InstallLocation` value into a directory worth comparing against.
///
/// Only an absolute path means anything here. A blank or relative value would
/// be resolved against the *current working directory*, which for a shortcut
/// launch is nothing to do with where Ceiling is installed, and could make the
/// "this copy is not the installed one" refusal fire on a perfectly good
/// install. Anything unusable is treated as "no registration", which lets the
/// update proceed rather than blocking it on a malformed registry value.
#[cfg(target_os = "windows")]
fn parse_install_location(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    path.is_absolute().then_some(path)
}

/// Refuse to auto-apply an update that would leave *this* copy untouched.
///
/// The installer writes to a fixed directory. A copy of Ceiling running from
/// anywhere else (a local `tauri build`, an old install from different
/// packaging, a copy on a stick) is not the one it upgrades, so the update
/// silently succeeds, this binary stays on the old version, the next check sees
/// the same release, and it loops forever with nothing to show the user why.
///
/// Returns the reason to refuse, or `None` when applying is safe.
#[cfg(target_os = "windows")]
fn update_would_not_replace_this_copy(current_exe: &Path) -> Option<String> {
    let install_dir = registered_install_dir()?;
    if !install_dir.exists() {
        // Nothing registered on disk to contradict; let the update proceed.
        return None;
    }
    if path_is_within(current_exe, &install_dir) {
        return None;
    }
    Some(format!(
        "This copy of Ceiling is running from {} but the installer updates {}. \
         Applying the update here would leave this copy on the old version and keep \
         prompting you. Close this copy and run the installed Ceiling, or download the \
         installer from the releases page.",
        current_exe.parent().unwrap_or(current_exe).display(),
        install_dir.display()
    ))
}

#[cfg(target_os = "windows")]
fn path_is_within(path: &Path, dir: &Path) -> bool {
    // Compare case-insensitively: Windows paths differing only in case are the
    // same directory, and refusing a valid update over that is worse than the
    // rare false accept.
    let normalize = |value: &Path| value.to_string_lossy().to_lowercase().replace('/', "\\");
    let dir = normalize(dir);
    normalize(path).starts_with(&format!("{}\\", dir.trim_end_matches('\\')))
}

#[cfg(target_os = "windows")]
fn windows_update_relaunch_path(current_exe: &Path) -> PathBuf {
    let file_name = current_exe.file_name().and_then(|name| name.to_str());
    if file_name.is_some_and(|name| name.eq_ignore_ascii_case("codexbar-desktop.exe"))
        && let Some(primary_desktop_exe) = current_exe
            .parent()
            .map(|dir| dir.join("ceiling.exe"))
            .filter(|path| path.exists())
    {
        return primary_desktop_exe;
    }

    current_exe.to_path_buf()
}

#[cfg(target_os = "windows")]
fn spawn_windows_installer(
    installer_path: &Path,
    relaunch_path: &Path,
    after_install: AfterInstall,
) -> Result<(), String> {
    use std::process::Command;

    let plan = windows_installer_launch_plan(installer_path)?;
    Command::new(windows_powershell_path()?)
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &windows_installer_apply_script(
                &plan,
                std::process::id(),
                relaunch_path,
                after_install,
            ),
        ])
        .spawn()
        .map_err(|e| format!("Failed to launch installer: {}", e))?;
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
struct WindowsInstallerLaunchPlan {
    program: PathBuf,
    args: Vec<std::ffi::OsString>,
}

#[cfg(any(target_os = "windows", test))]
fn windows_installer_launch_plan(
    installer_path: &Path,
) -> Result<WindowsInstallerLaunchPlan, String> {
    let extension = installer_path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    if extension == "msi" {
        return Ok(WindowsInstallerLaunchPlan {
            program: PathBuf::from("msiexec.exe"),
            args: vec![
                std::ffi::OsString::from("/i"),
                installer_path.as_os_str().to_os_string(),
                std::ffi::OsString::from("/quiet"),
                std::ffi::OsString::from("/norestart"),
            ],
        });
    }

    // Ceiling release setup executables are built by rust/installer/codexbar.iss
    // (Inno Setup). Silent installs skip the installer's postinstall [Run]
    // entry, so the update helper relaunches Ceiling after setup exits.
    Ok(WindowsInstallerLaunchPlan {
        program: installer_path.to_path_buf(),
        args: vec![
            std::ffi::OsString::from("/SILENT"),
            std::ffi::OsString::from("/SUPPRESSMSGBOXES"),
            std::ffi::OsString::from("/CLOSEAPPLICATIONS"),
            std::ffi::OsString::from("/NORESTART"),
        ],
    })
}

/// The PowerShell helper that outlives Ceiling: wait for this process to
/// exit, run the installer, then relaunch if asked to.
///
/// With [`AfterInstall::Relaunch`] the relaunch does not depend on the
/// installer's exit code. A failed silent install (a locked file, a cancelled
/// elevation prompt) used to leave Ceiling closed with no message; starting the
/// copy that is still on disk at least puts the app back.
#[cfg(any(target_os = "windows", test))]
fn windows_installer_apply_script(
    plan: &WindowsInstallerLaunchPlan,
    current_pid: u32,
    relaunch_path: &Path,
    after_install: AfterInstall,
) -> String {
    let install = format!(
        "Wait-Process -Id {current_pid} -ErrorAction SilentlyContinue; \
         $p = Start-Process -FilePath {} -ArgumentList {} -PassThru -Wait",
        powershell_single_quoted(&plan.program.to_string_lossy()),
        powershell_argument_list(&plan.args),
    );
    match after_install {
        AfterInstall::StayClosed => install,
        AfterInstall::Relaunch => format!(
            "{install}; \
             if (Test-Path {}) {{ \
               Start-Process -FilePath {} -ArgumentList @('menubar') \
             }}",
            powershell_single_quoted(&relaunch_path.to_string_lossy()),
            powershell_single_quoted(&relaunch_path.to_string_lossy()),
        ),
    }
}

#[cfg(any(target_os = "windows", test))]
fn powershell_argument_list(args: &[std::ffi::OsString]) -> String {
    let args = args
        .iter()
        .map(|arg| powershell_single_quoted(&arg.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(",");
    format!("@({args})")
}

#[cfg(any(target_os = "windows", test))]
fn powershell_single_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(target_os = "windows")]
fn windows_powershell_path() -> Result<PathBuf, String> {
    crate::host::windows_powershell_exe()
        .ok_or_else(|| "Could not find the trusted Windows PowerShell".into())
}

/// Check if there's a pending update ready to install
#[allow(dead_code)]
pub fn get_pending_update() -> Option<PathBuf> {
    let download_dir = get_download_dir()?;

    if !download_dir.exists() {
        return None;
    }

    find_pending_installer_in_dir(&download_dir)
}

fn find_pending_installer_in_dir(download_dir: &Path) -> Option<PathBuf> {
    let current_version = parse_version_triplet(CURRENT_VERSION);

    // Only treat newer installer assets as pending updates, and prefer the highest
    // installer version when multiple cached installers are present.
    std::fs::read_dir(download_dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            let file_name = path.file_name()?.to_str()?;
            let installer_version = installer_version_from_name(file_name)?;
            if installer_version <= current_version {
                return None;
            }

            let modified = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .unwrap_or(0);

            Some(((installer_version, modified), path))
        })
        .max_by_key(|(sort_key, _)| *sort_key)
        .map(|(_, path)| path)
}

/// Clean up downloaded updates
#[allow(dead_code)]
pub fn cleanup_downloads() {
    if let Some(download_dir) = get_download_dir() {
        let _ = std::fs::remove_dir_all(&download_dir);
    }
}

/// Delete cached installers at or below the running version.
///
/// Every downloaded installer was kept forever: a real machine had ten of them
/// going back to 0.43.3, 305 MB, none of them useful once installed. Only an
/// installer newer than the running version can still be applied, which is
/// exactly what [`find_pending_installer_in_dir`] looks for, so anything else
/// is dead weight.
///
/// Best-effort by design. A file that will not delete (open, locked, denied) is
/// skipped rather than failing the update it is housekeeping for.
pub fn prune_superseded_downloads() {
    let Some(download_dir) = get_download_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&download_dir) else {
        return;
    };
    let current_version = parse_version_triplet(CURRENT_VERSION);
    let mut removed = 0usize;
    let mut freed = 0u64;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Some(version) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(prunable_installer_version_from_name)
        else {
            continue;
        };
        if version > current_version {
            continue;
        }
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
            freed += size;
        }
    }
    if removed > 0 {
        tracing::info!(
            removed,
            freed_mb = freed / (1024 * 1024),
            "pruned superseded update installers"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copy running outside the installed directory is never the one the
    /// installer upgrades, and applying anyway is what produced a silent
    /// forever-loop: install succeeds elsewhere, this binary stays old, the
    /// next check offers the same release again.
    #[cfg(target_os = "windows")]
    #[test]
    fn an_update_that_would_not_replace_this_copy_is_refused() {
        let installed = Path::new(r"C:\Users\me\AppData\Local\Programs\Ceiling");

        // The installed copy applies normally.
        assert!(path_is_within(
            Path::new(r"C:\Users\me\AppData\Local\Programs\Ceiling\ceiling.exe"),
            installed
        ));
        // Windows path case must not decide whether an update is allowed.
        assert!(path_is_within(
            Path::new(r"c:\users\me\appdata\local\programs\CEILING\ceiling.exe"),
            installed
        ));
        assert!(path_is_within(
            Path::new(r"C:\Users\me\AppData\Local\Programs\Ceiling\bin\ceiling.exe"),
            installed
        ));

        // A local `tauri build`, an old install from different packaging, and a
        // sibling directory that merely shares a prefix are all not it.
        for outside in [
            r"C:\Users\me\AppData\Local\Ceiling\codexbar-desktop-tauri.exe",
            r"C:\projects\ceiling\target\debug\ceiling.exe",
            r"C:\Users\me\AppData\Local\Programs\Ceiling-old\ceiling.exe",
        ] {
            assert!(
                !path_is_within(Path::new(outside), installed),
                "{outside} should not count as installed"
            );
        }
    }

    /// A malformed registry value must not be mistaken for a real install
    /// directory: a blank or relative one resolves against the working
    /// directory, which could refuse a legitimate update.
    #[cfg(target_os = "windows")]
    #[test]
    fn only_an_absolute_install_location_counts_as_a_registration() {
        assert_eq!(
            parse_install_location(r"C:\Users\me\AppData\Local\Programs\Ceiling\"),
            Some(PathBuf::from(r"C:\Users\me\AppData\Local\Programs\Ceiling"))
        );
        // Surrounding whitespace is stripped, not treated as part of the path.
        assert_eq!(
            parse_install_location("  C:\\Programs\\Ceiling  "),
            Some(PathBuf::from(r"C:\Programs\Ceiling"))
        );

        for unusable in ["", "   ", "\\", "/", "Ceiling", r".\Ceiling"] {
            assert_eq!(
                parse_install_location(unusable),
                None,
                "{unusable:?} should not read as an install directory"
            );
        }
    }

    #[test]
    fn only_installers_newer_than_this_build_are_worth_keeping() {
        // prune_superseded_downloads and find_pending_installer_in_dir must
        // agree, or pruning would delete the very update about to be applied.
        let current = parse_version_triplet(CURRENT_VERSION);
        for name in [
            "Ceiling-0.43.3-Setup.exe",
            "Ceiling-1.2.0-Setup.exe",
            "Ceiling-1.5.12-Setup.exe",
        ] {
            let version = installer_version_from_name(name).expect(name);
            assert!(version <= current, "{name} should be prunable");
        }

        let far_future = installer_version_from_name("Ceiling-99.0.0-Setup.exe").unwrap();
        assert!(
            far_future > current,
            "a genuinely newer installer must survive pruning"
        );

        // Superseded Store bundles are never selectable as pending updates,
        // but pruning still recognizes their version so old 300+ MiB bundles
        // can be reclaimed.
        assert_eq!(
            installer_version_from_name("Ceiling-1.5.50-Store-Setup.exe"),
            None
        );
        assert_eq!(
            prunable_installer_version_from_name("Ceiling-1.5.50-Store-Setup.exe"),
            Some((1, 5, 50))
        );
        assert_eq!(
            prunable_installer_version_from_name("Ceiling-99.0.0-Store-Setup.exe"),
            Some((99, 0, 0))
        );
    }

    fn sample_stable_release_json(tag: &str) -> String {
        format!(
            r#"{{
                "tag_name": "{tag}",
                "html_url": "https://github.com/btsouth/ceiling/releases/tag/{tag}",
                "body": "notes",
                "assets": [],
                "draft": false,
                "prerelease": false
            }}"#
        )
    }

    /// SBS-931: GitHub 403/502 is a failed check, not "you are current".
    #[test]
    fn github_http_error_is_not_a_current_release() {
        for status in [
            reqwest::StatusCode::FORBIDDEN,
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            reqwest::StatusCode::BAD_GATEWAY,
        ] {
            let result = interpret_release_http(status, b"{}", UpdateChannel::Stable);
            assert!(
                matches!(result, Err(UpdateCheckError::Http { status: code }) if code == status.as_u16()),
                "{status} must be Error, not Idle/current: {result:?}"
            );
        }
    }

    /// SBS-931: unreadable JSON after HTTP 200 is a failed check, not current.
    #[test]
    fn unreadable_release_json_is_not_a_current_release() {
        let result =
            interpret_release_http(reqwest::StatusCode::OK, b"not-json", UpdateChannel::Stable);
        assert!(
            matches!(result, Err(UpdateCheckError::Parse)),
            "unreadable JSON must be Error, not Idle/current: {result:?}"
        );
    }

    /// A successful latest payload whose tag is this build is current.
    #[test]
    fn successful_same_version_is_current_not_an_error() {
        let body = sample_stable_release_json(&format!("v{CURRENT_VERSION}"));
        let release = interpret_release_http(
            reqwest::StatusCode::OK,
            body.as_bytes(),
            UpdateChannel::Stable,
        )
        .expect("readable current release")
        .expect("a stable payload always carries a release");
        assert!(
            update_from_release(release).is_none(),
            "same version must be Idle/current"
        );
    }

    /// A successful latest payload newer than this build is Available.
    #[test]
    fn successful_newer_release_is_available() {
        let (major, minor, patch) = parse_version_triplet(CURRENT_VERSION);
        let tag = format!("v{}.{}.{}", major, minor, patch + 1);
        let body = sample_stable_release_json(&tag);
        let release = interpret_release_http(
            reqwest::StatusCode::OK,
            body.as_bytes(),
            UpdateChannel::Stable,
        )
        .expect("readable newer release")
        .expect("a stable payload always carries a release");
        let update = update_from_release(release).expect("newer release");
        assert_eq!(update.version, tag);
    }

    /// A beta listing with nothing published, or only drafts, is a successful
    /// "no release to offer". Reporting it as a failure put "Could not check
    /// for updates" on About for a repository that was simply empty.
    #[test]
    fn an_empty_beta_listing_is_not_a_failure() {
        let empty = interpret_release_http(reqwest::StatusCode::OK, b"[]", UpdateChannel::Beta)
            .expect("an empty listing is a successful answer");
        assert!(empty.is_none());

        let drafts_only = interpret_release_http(
            reqwest::StatusCode::OK,
            br#"[{"tag_name":"v9.9.9","html_url":"https://example.com","draft":true,"prerelease":true,"assets":[]}]"#,
            UpdateChannel::Beta,
        )
        .expect("a draft-only listing is a successful answer");
        assert!(drafts_only.is_none());
    }

    #[test]
    fn test_version_comparison() {
        assert!(is_newer_version("1.0.1", "1.0.0"));
        assert!(is_newer_version("1.1.0", "1.0.0"));
        assert!(is_newer_version("2.0.0", "1.0.0"));
        assert!(!is_newer_version("1.0.0", "1.0.0"));
        assert!(!is_newer_version("0.9.0", "1.0.0"));
        assert!(is_newer_version("1.0.0", "0.1.0"));
    }

    #[test]
    fn prefers_installer_asset_for_auto_update() {
        let release = GitHubRelease {
            tag_name: "v1.2.6".to_string(),
            html_url: "https://github.com/btsouth/ceiling/releases/tag/v1.2.6".to_string(),
            body: None,
            assets: vec![
                GitHubAsset {
                    name: "Ceiling-1.2.6-portable.exe".to_string(),
                    browser_download_url: "https://example.com/Ceiling-1.2.6-portable.exe"
                        .to_string(),
                    digest: None,
                },
                GitHubAsset {
                    name: "Ceiling-1.2.6-Setup.exe".to_string(),
                    browser_download_url: "https://example.com/Ceiling-1.2.6-Setup.exe".to_string(),
                    digest: Some(
                        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                            .to_string(),
                    ),
                },
            ],
            draft: false,
            prerelease: false,
        };

        let update = select_release_target(&release).expect("update target");

        assert_eq!(
            update.download_url,
            "https://example.com/Ceiling-1.2.6-Setup.exe"
        );
        assert!(update.supports_auto_apply());
        assert_eq!(
            update.supports_auto_download(),
            installer_signature_verification_available()
        );
        assert_eq!(
            validate_auto_download(&update).is_ok(),
            installer_signature_verification_available()
        );
    }

    #[test]
    fn auto_download_requires_sha256_and_windows_signature_verification() {
        let with_hash = UpdateInfo {
            version: "v9.9.9".to_string(),
            download_url: "https://example.com/Ceiling-9.9.9-Setup.exe".to_string(),
            expected_sha256: Some(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            ),
            release_url: "https://example.com/release".to_string(),
            release_notes: String::new(),
            delivery: UpdateDelivery::Installer,
        };
        let without_hash = UpdateInfo {
            expected_sha256: None,
            ..with_hash.clone()
        };

        assert_eq!(
            with_hash.supports_auto_download(),
            installer_signature_verification_available()
        );
        assert_eq!(
            validate_auto_download(&with_hash).is_ok(),
            installer_signature_verification_available()
        );
        assert!(!without_hash.supports_auto_download());
        assert!(validate_auto_download(&without_hash).is_err());
    }

    fn asset(name: &str) -> GitHubAsset {
        GitHubAsset {
            name: name.to_string(),
            browser_download_url: format!("https://example.com/{name}"),
            digest: None,
        }
    }

    fn release_with_assets(assets: Vec<GitHubAsset>) -> GitHubRelease {
        GitHubRelease {
            tag_name: "v1.5.52".to_string(),
            html_url: "https://github.com/btsouth/ceiling/releases/tag/v1.5.52".to_string(),
            body: None,
            assets,
            draft: false,
            prerelease: false,
        }
    }

    #[test]
    fn store_bundle_listed_first_is_skipped_for_the_github_installer() {
        let release = release_with_assets(vec![
            asset("Ceiling-1.5.52-Store-Setup.exe"),
            asset("Ceiling-1.5.52-Setup.exe"),
        ]);

        let update = select_release_target(&release).expect("update target");

        assert_eq!(update.delivery, UpdateDelivery::Installer);
        assert_eq!(
            update.download_url,
            "https://example.com/Ceiling-1.5.52-Setup.exe"
        );
    }

    #[test]
    fn store_bundle_alone_falls_back_to_manual_release() {
        let release = release_with_assets(vec![asset("Ceiling-1.5.52-Store-Setup.exe")]);

        let update = select_release_target(&release).expect("update target");

        assert_eq!(update.delivery, UpdateDelivery::Manual);
        assert_eq!(
            update.download_url,
            "https://github.com/btsouth/ceiling/releases/tag/v1.5.52"
        );
        assert!(!update.supports_auto_apply());
    }

    #[test]
    fn store_bundle_is_never_an_installer_or_pending_update() {
        for name in [
            "Ceiling-1.5.52-Store-Setup.exe",
            "ceiling-99.0.0-store-setup.exe",
        ] {
            assert!(!is_installer_asset_name(name), "{name}");
            assert_eq!(installer_version_from_name(name), None, "{name}");
        }
        assert!(is_installer_asset_name("Ceiling-1.5.52-Setup.exe"));
        assert_eq!(
            installer_version_from_name("Ceiling-1.5.52-Setup.exe"),
            Some((1, 5, 52))
        );
    }

    #[test]
    fn falls_back_to_manual_release_when_only_portable_exe_exists() {
        let release = GitHubRelease {
            tag_name: "v1.2.6".to_string(),
            html_url: "https://github.com/btsouth/ceiling/releases/tag/v1.2.6".to_string(),
            body: None,
            assets: vec![GitHubAsset {
                name: "Ceiling-1.2.6-portable.exe".to_string(),
                browser_download_url: "https://example.com/Ceiling-1.2.6-portable.exe".to_string(),
                digest: None,
            }],
            draft: false,
            prerelease: false,
        };

        let update = select_release_target(&release).expect("update target");

        assert_eq!(
            update.download_url,
            "https://github.com/btsouth/ceiling/releases/tag/v1.2.6"
        );
        assert!(!update.supports_auto_apply());
    }

    #[test]
    fn finds_newest_pending_installer_and_ignores_portable_exe() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (major, minor, patch) = parse_version_triplet(CURRENT_VERSION);
        let portable = temp.path().join("ceiling.exe");
        let older = temp
            .path()
            .join(format!("Ceiling-{}.{}.{}-Setup.exe", major, minor, patch));
        let newer = temp.path().join(format!(
            "Ceiling-{}.{}.{}-Setup.exe",
            major,
            minor,
            patch + 1
        ));

        std::fs::write(&portable, b"portable").expect("write portable");
        std::fs::write(&older, b"older installer").expect("write older installer");
        std::fs::write(&newer, b"newer installer").expect("write newer installer");

        let pending = find_pending_installer_in_dir(temp.path()).expect("pending installer");

        assert_eq!(pending, newer);
    }

    #[test]
    fn ignores_cached_installers_for_current_or_older_versions() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (major, minor, patch) = parse_version_triplet(CURRENT_VERSION);
        let current = temp
            .path()
            .join(format!("Ceiling-{}.{}.{}-Setup.exe", major, minor, patch));
        let older = temp.path().join(format!(
            "Ceiling-{}.{}.{}-Setup.exe",
            major,
            minor,
            patch.saturating_sub(1)
        ));

        std::fs::write(&current, b"current installer").expect("write current installer");
        std::fs::write(&older, b"older installer").expect("write older installer");

        assert!(find_pending_installer_in_dir(temp.path()).is_none());
    }

    #[test]
    fn parses_prerelease_installer_names_for_beta_updates() {
        let (major, minor, patch) = parse_version_triplet(CURRENT_VERSION);
        assert_eq!(
            installer_version_from_name(&format!(
                "Ceiling-{}.{}.{}-beta.1-Setup.exe",
                major,
                minor,
                patch + 1
            )),
            Some((major, minor, patch + 1))
        );
    }

    #[test]
    fn verify_installer_hash_accepts_matching_sha256() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("Ceiling-1.2.3-Setup.exe");
        std::fs::write(&path, b"installer bytes").expect("write installer");

        let expected = sha256_file(&path).expect("hash");
        assert!(verify_installer_hash(&path, &expected).is_ok());
    }

    #[test]
    fn verify_installer_hash_rejects_mismatched_sha256() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("Ceiling-1.2.3-Setup.exe");
        std::fs::write(&path, b"installer bytes").expect("write installer");

        let wrong = "0".repeat(64);
        let err = verify_installer_hash(&path, &wrong).unwrap_err();
        assert!(err.contains("SHA256 mismatch"));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn rejected_download_signature_is_deleted() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("Ceiling-99.0.0-Setup.exe");
        std::fs::write(&path, b"unsigned installer").expect("write installer");

        let error = verify_download_signature(&path).await.unwrap_err();

        assert!(error.contains("unsigned") || error.contains("invalid or untrusted"));
        assert!(error.contains("downloaded file was removed"));
        assert!(!path.exists(), "a rejected download must be removed");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn prelaunch_signature_rejection_deletes_the_installer() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("Ceiling-99.0.0-Setup.exe");
        std::fs::write(&path, b"unsigned installer").expect("write installer");

        let error = verify_installer_signature_or_delete(&path).unwrap_err();

        assert!(error.contains("unsigned") || error.contains("invalid or untrusted"));
        assert!(error.contains("downloaded file was removed"));
        assert!(!path.exists(), "a rejected installer must be removed");

        let missing = apply_update(&path).unwrap_err();
        assert!(
            missing.contains("Installer not found"),
            "a deleted installer must not remain applyable: {missing}"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_setup_exe_uses_inno_silent_flags() {
        let path = PathBuf::from(r"C:\Temp\Ceiling-1.2.3-Setup.exe");

        let plan = windows_installer_launch_plan(&path).expect("launch plan");

        assert_eq!(plan.program, path);
        assert_eq!(
            plan.args,
            vec![
                std::ffi::OsString::from("/SILENT"),
                std::ffi::OsString::from("/SUPPRESSMSGBOXES"),
                std::ffi::OsString::from("/CLOSEAPPLICATIONS"),
                std::ffi::OsString::from("/NORESTART"),
            ]
        );
    }

    #[test]
    fn windows_apply_script_waits_for_current_process_before_installing() {
        let path = PathBuf::from(r"C:\Temp\Ceiling-1.2.3-Setup.exe");
        let relaunch_path = PathBuf::from(r"C:\Program Files\Ceiling\ceiling.exe");
        let plan = windows_installer_launch_plan(&path).expect("launch plan");

        let script =
            windows_installer_apply_script(&plan, 12345, &relaunch_path, AfterInstall::Relaunch);

        assert!(script.contains("Wait-Process -Id 12345"));
        assert!(script.contains(r"Start-Process -FilePath 'C:\Temp\Ceiling-1.2.3-Setup.exe'"));
        assert!(script.contains(
            "-ArgumentList @('/SILENT','/SUPPRESSMSGBOXES','/CLOSEAPPLICATIONS','/NORESTART')"
        ));
        assert!(script.contains("-PassThru -Wait"));
        assert!(script.contains(r"Start-Process -FilePath 'C:\Program Files\Ceiling\ceiling.exe' -ArgumentList @('menubar')"));
    }

    /// Install on quit: the user quit, so the helper must not start Ceiling again.
    #[test]
    fn install_on_quit_script_installs_without_relaunching() {
        let path = PathBuf::from(r"C:\Temp\Ceiling-1.2.3-Setup.exe");
        let relaunch_path = PathBuf::from(r"C:\Program Files\Ceiling\ceiling.exe");
        let plan = windows_installer_launch_plan(&path).expect("launch plan");

        let script =
            windows_installer_apply_script(&plan, 12345, &relaunch_path, AfterInstall::StayClosed);

        assert!(script.contains("Wait-Process -Id 12345"));
        assert!(script.contains(r"Start-Process -FilePath 'C:\Temp\Ceiling-1.2.3-Setup.exe'"));
        assert!(script.contains("-PassThru -Wait"));
        assert!(!script.contains("ceiling.exe"), "{script}");
        assert!(!script.contains("menubar"), "{script}");
    }

    /// A failed silent install used to leave Ceiling closed: the relaunch was
    /// only run for exit code 0.
    #[test]
    fn restart_script_relaunches_even_when_the_installer_fails() {
        let path = PathBuf::from(r"C:\Temp\Ceiling-1.2.3-Setup.exe");
        let relaunch_path = PathBuf::from(r"C:\Program Files\Ceiling\ceiling.exe");
        let plan = windows_installer_launch_plan(&path).expect("launch plan");

        let script =
            windows_installer_apply_script(&plan, 12345, &relaunch_path, AfterInstall::Relaunch);

        assert!(!script.contains("ExitCode"), "{script}");
        assert!(
            script.contains(r"if (Test-Path 'C:\Program Files\Ceiling\ceiling.exe')"),
            "{script}"
        );
    }

    #[tokio::test]
    async fn a_stalled_download_fails_instead_of_waiting_forever() {
        use futures::StreamExt;

        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("Ceiling-99.0.0-Setup.exe");
        let (tx, _rx) = watch::channel(UpdateState::Available);
        let body = futures::stream::iter([Ok::<_, String>(b"first chunk".to_vec())])
            .chain(futures::stream::pending());

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            write_download_stream(body, 1024, &path, &tx, std::time::Duration::from_millis(50)),
        )
        .await
        .expect("a stalled stream must end on its own deadline");

        let error = result.expect_err("a stall is a failed download");
        assert!(error.contains("Download stalled"), "{error}");
    }

    /// A server that accepts the connection and never answers used to keep
    /// the download waiting for headers forever.
    #[tokio::test]
    async fn a_server_that_never_answers_fails_the_download() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url = format!(
            "http://{}/Ceiling-Setup.exe",
            listener.local_addr().unwrap()
        );
        // Accept and hold the connection without ever writing a response.
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept");
            std::future::pending::<()>().await;
            drop(socket);
        });

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            await_response_headers(
                update_http_client().unwrap().get(&url).send(),
                std::time::Duration::from_millis(200),
            ),
        )
        .await
        .expect("the header wait must end on its own deadline");
        server.abort();

        let error = result.expect_err("no response is a failed download");
        assert!(error.contains("no response for"), "{error}");
    }

    #[tokio::test]
    async fn response_headers_that_arrive_in_time_pass_through() {
        let value = await_response_headers(
            async { Ok::<_, String>(7) },
            std::time::Duration::from_secs(1),
        )
        .await;
        assert_eq!(value, Ok(7));
        let error = await_response_headers(
            async { Err::<u8, _>("refused") },
            std::time::Duration::from_secs(1),
        )
        .await;
        assert_eq!(error, Err("Failed to start download: refused".to_string()));
    }

    #[tokio::test]
    async fn a_complete_download_is_written_and_reports_progress() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("Ceiling-99.0.0-Setup.exe");
        let (tx, rx) = watch::channel(UpdateState::Available);
        let body = futures::stream::iter([
            Ok::<_, String>(b"abcd".to_vec()),
            Ok::<_, String>(b"efgh".to_vec()),
        ]);

        write_download_stream(body, 8, &path, &tx, std::time::Duration::from_secs(5))
            .await
            .expect("download");

        assert_eq!(std::fs::read(&path).expect("read"), b"abcdefgh");
        assert_eq!(*rx.borrow(), UpdateState::Downloading(1.0));
    }

    #[tokio::test]
    async fn a_failed_chunk_ends_the_download_with_its_error() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("Ceiling-99.0.0-Setup.exe");
        let (tx, _rx) = watch::channel(UpdateState::Available);
        let body =
            futures::stream::iter([Ok(b"abcd".to_vec()), Err("connection reset".to_string())]);

        let error = write_download_stream(body, 8, &path, &tx, std::time::Duration::from_secs(5))
            .await
            .expect_err("a broken stream is a failed download");
        assert!(error.contains("connection reset"), "{error}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_update_relaunch_path_prefers_primary_desktop_exe_from_legacy_alias() {
        let temp = tempfile::tempdir().expect("temp dir");
        let desktop_path = temp.path().join("ceiling.exe");
        let legacy_desktop_path = temp.path().join("codexbar-desktop.exe");
        std::fs::write(&desktop_path, b"desktop").expect("write desktop");
        std::fs::write(&legacy_desktop_path, b"legacy desktop").expect("write legacy desktop");

        assert_eq!(
            windows_update_relaunch_path(&legacy_desktop_path),
            desktop_path
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_msi_uses_msiexec_quiet_install() {
        let path = PathBuf::from(r"C:\Temp\Ceiling-1.2.3.msi");

        let plan = windows_installer_launch_plan(&path).expect("launch plan");

        assert_eq!(plan.program, PathBuf::from("msiexec.exe"));
        assert_eq!(
            plan.args,
            vec![
                std::ffi::OsString::from("/i"),
                path.as_os_str().to_os_string(),
                std::ffi::OsString::from("/quiet"),
                std::ffi::OsString::from("/norestart"),
            ]
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn powershell_quoting_escapes_single_quotes() {
        assert_eq!(
            powershell_single_quoted(r"C:\Temp\Ceiling's Setup.exe"),
            r"'C:\Temp\Ceiling''s Setup.exe'"
        );
    }
}
