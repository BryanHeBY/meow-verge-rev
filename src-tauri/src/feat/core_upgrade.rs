use crate::{
    config::Config,
    core::{CoreManager, handle::Handle, manager::RunningMode, sidecar, validate::CoreConfigValidator},
    utils::dirs,
};
use anyhow::{Context as _, Result, ensure};
use sha2::{Digest as _, Sha256};
use std::{io::Read as _, mem::DropGuard, time::Duration};

const LATEST_VERSION: &str = "https://github.com/BryanHeBY/MeowZ/releases/latest/download/version.txt";
const DOWNLOAD_ROOT: &str = "https://github.com/BryanHeBY/MeowZ/releases/download";
const MAX_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 1024;

static UPGRADE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, serde::Serialize, specta::Type)]
pub struct CoreUpgradeReport {
    pub upgraded: bool,
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn stable_version(tag: &str) -> Option<[u64; 3]> {
    let mut parts = tag.strip_prefix('v')?.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    (parts.next().is_none() && tag == format!("v{major}.{minor}.{patch}")).then_some([major, minor, patch])
}

fn release_tag(version: &str) -> Result<(String, [u64; 3])> {
    let version = version.trim();
    let tag = format!("v{}", version.strip_prefix('v').unwrap_or(version));
    let parts = stable_version(&tag).context("MeowZ returned an invalid stable version")?;
    Ok((tag, parts))
}

fn archive_checksum(manifest: &str, archive_name: &str) -> Result<String> {
    let mut fields = manifest.split_whitespace();
    let digest = fields.next().context("MeowZ checksum manifest is empty")?;
    let filename = fields.next().unwrap_or_default();
    let filename = filename.strip_prefix('*').unwrap_or(filename);
    ensure!(
        digest.len() == 64
            && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            && filename == archive_name
            && fields.next().is_none(),
        "invalid MeowZ SHA-256 manifest for {archive_name}"
    );
    Ok(digest.to_ascii_lowercase())
}

pub async fn upgrade_core(force: bool) -> Result<CoreUpgradeReport> {
    let _upgrade = UPGRADE_LOCK.lock().await;
    let manager = CoreManager::global();
    ensure_sidecar_update_supported(manager).await?;

    let client = reqwest::Client::builder()
        .user_agent("meowz-verge-rev")
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let version = download(&client, LATEST_VERSION, MAX_MANIFEST_BYTES, Duration::from_secs(20)).await?;
    let (tag, latest) = release_tag(std::str::from_utf8(&version)?)?;
    let bundled = sidecar::bundled_release()?;
    let current = sidecar::active_update().map_or_else(|| bundled.tag.clone(), |selection| selection.tag);
    let installed = stable_version(&current).context("invalid installed MeowZ version")?;
    if installed > latest || (installed == latest && !force) {
        return Ok(CoreUpgradeReport { upgraded: false });
    }

    let target = &bundled.target;
    let stem = format!("meowz-{tag}-{target}");
    let archive_name = format!("{stem}.{}", if cfg!(windows) { "zip" } else { "tar.gz" });
    let url = format!("{DOWNLOAD_ROOT}/{tag}/{archive_name}");
    let manifest = download(
        &client,
        &format!("{url}.sha256"),
        MAX_MANIFEST_BYTES,
        Duration::from_secs(20),
    )
    .await?;
    let expected = archive_checksum(std::str::from_utf8(&manifest)?, &archive_name)?;
    let archive = download(&client, &url, MAX_ARCHIVE_BYTES, Duration::from_secs(180)).await?;
    ensure!(
        sha256(&archive) == expected,
        "MeowZ archive failed SHA-256 verification"
    );

    let selection = tokio::task::spawn_blocking(move || -> Result<sidecar::Selection> {
        let binary = extract_binary(&archive, &stem)?;
        let selection = sidecar::Selection {
            bundled_sha256: bundled.core_sha256,
            tag,
            binary_sha256: sha256(&binary),
        };
        cache_executable(&selection, &binary)?;
        Ok(selection)
    })
    .await??;
    let previous = sidecar::active_update();
    let result = activate_update(manager, &selection, previous.as_ref()).await;
    let selected = sidecar::active_update();
    if selected
        .as_ref()
        .is_some_and(|active| active.binary_sha256 == selection.binary_sha256)
    {
        Handle::refresh_clash();
        if let Some(previous) = previous.filter(|old| old.binary_sha256 != selection.binary_sha256) {
            remove_cached_binary(&previous);
        }
    } else {
        remove_cached_binary(&selection);
    }
    result.map(|()| CoreUpgradeReport { upgraded: true })
}

async fn ensure_sidecar_update_supported(manager: &CoreManager) -> Result<()> {
    ensure!(
        *manager.get_running_mode() == RunningMode::Sidecar
            && Config::verge().await.latest_arc().enable_tun_mode != Some(true)
            && !tauri_plugin_clash_verge_sysinfo::is_current_app_handle_admin(Handle::app_handle()),
        "In-app MeowZ updates require the running, unprivileged sidecar. Update the app package to replace the service core."
    );
    Ok(())
}

async fn download(client: &reqwest::Client, url: &str, limit: usize, timeout: Duration) -> Result<Vec<u8>> {
    let mut response = client.get(url).timeout(timeout).send().await?.error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= limit.saturating_sub(bytes.len()),
            "MeowZ download exceeded its size limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn extract_binary(archive: &[u8], stem: &str) -> Result<Vec<u8>> {
    #[cfg(windows)]
    {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive))?;
        let entry = zip.by_name(&format!("{stem}/meowz.exe"))?;
        ensure!(entry.is_file() && !entry.is_symlink(), "invalid MeowZ executable entry");
        read_executable(entry, MAX_ARCHIVE_BYTES as u64)
    }
    #[cfg(not(windows))]
    {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        let binary = std::path::PathBuf::from(stem).join("meowz");
        for entry in tar.entries()? {
            let entry = entry?;
            if entry.path()?.as_ref() == binary {
                ensure!(entry.header().entry_type().is_file(), "invalid MeowZ executable entry");
                return read_executable(entry, MAX_ARCHIVE_BYTES as u64);
            }
        }
        anyhow::bail!("MeowZ release archive has no engine executable")
    }
}

fn read_executable(entry: impl std::io::Read, limit: u64) -> Result<Vec<u8>> {
    let mut binary = Vec::new();
    entry.take(limit + 1).read_to_end(&mut binary)?;
    ensure!(
        !binary.is_empty() && binary.len() as u64 <= limit,
        "invalid MeowZ executable size"
    );
    Ok(binary)
}

fn cache_executable(selection: &sidecar::Selection, binary: &[u8]) -> Result<()> {
    let path = selection.binary()?;
    let parent = path.parent().context("MeowZ update path has no parent")?;
    std::fs::create_dir_all(parent)?;
    if std::fs::read(&path).is_ok_and(|existing| existing == binary) {
        return Ok(());
    }
    let staged = tempfile::NamedTempFile::new_in(parent)?;
    std::fs::write(staged.path(), binary)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        staged
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    Ok(())
}

fn remove_cached_binary(selection: &sidecar::Selection) {
    if let Ok(binary) = selection.binary() {
        let _ = std::fs::remove_file(&binary);
        if let Some(parent) = binary.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

async fn activate_update(
    manager: &CoreManager,
    selection: &sidecar::Selection,
    previous: Option<&sidecar::Selection>,
) -> Result<()> {
    let _writes = Config::lock_config_write().await;
    ensure!(
        manager.try_start_config_update(),
        "configuration update is already running"
    );
    let _update = DropGuard::new((), |()| manager.finish_config_update());
    let _operation = crate::core::runstate::RUN_STATE.begin_operation()?;
    let _lifecycle = manager.lifecycle_lock.lock().await;
    ensure_sidecar_update_supported(manager).await?;
    let generation = manager.current_core_readiness_generation();
    ensure!(generation.is_some(), "the current MeowZ sidecar is not ready");

    let yaml = Config::sidecar_runtime_config_yaml().await?;
    let config = tempfile::NamedTempFile::new_in(sidecar::update_directory()?)?;
    tokio::fs::write(config.path(), yaml.as_bytes()).await?;
    let binary = selection.binary()?;
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(&binary)
            .kill_on_drop(true)
            .arg("--version")
            .output(),
    )
    .await
    .context("MeowZ version check timed out")??;
    let version = format!("meowz {}", selection.tag.trim_start_matches('v'));
    ensure!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == version,
        "downloaded MeowZ reported an unexpected version"
    );
    CoreConfigValidator::validate_update_candidate(&binary, dirs::path_to_str(config.path())?).await?;
    sidecar::write_selection(Some(selection))?;

    let Err(error) = manager.restart_core_with_lifecycle_locked(true).await else {
        return Ok(());
    };
    let current_generation = manager.current_core_readiness_generation();
    // Readiness is authoritative even if the later OS proxy restore failed.
    if current_generation.is_some() && current_generation != generation {
        return Err(error);
    }
    sidecar::write_selection(previous)
        .with_context(|| format!("MeowZ update failed ({error:#}); restoring selection failed"))?;
    if current_generation.is_none() {
        manager
            .restart_core_with_lifecycle_locked(true)
            .await
            .with_context(|| format!("MeowZ update failed ({error:#}); restarting the previous core failed"))?;
    }
    Err(error.context("MeowZ update failed; the previous core was restored"))
}
