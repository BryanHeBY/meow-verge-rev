use crate::core::auth::{AuthenticatedOwner, ServiceError, hash_session_token};
use crate::core::logger::set_or_update_writer;
use crate::core::manager::CORE_MANAGER;
use crate::core::paths::service_paths;
use crate::core::state::set_core_lifecycle_state;
use crate::{ClashConfig, OwnerIdentity, ServiceErrorCode, ServiceLifecycleState, WriterConfig};
use anyhow::{Context, Result};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::Mutex;
use tracing::{info, warn};

static DESIRED_STATE_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
static LIVE_DESIRED_STATE: parking_lot::RwLock<Option<(String, DesiredState)>> = parking_lot::RwLock::new(None);
static STATE_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DesiredState {
    pub core_should_be_running: bool,
    pub last_clash_config: Option<ClashConfig>,
    pub last_writer_config: Option<WriterConfig>,
    pub generation: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub persistence_error: Option<String>,
    #[cfg(target_os = "linux")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_scoped_tun_off: Option<PendingScopedTunOff>,
    #[cfg(target_os = "linux")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    applied_scoped_tun_off_owner: Option<u64>,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PendingScopedTunOff {
    owner_generation: u64,
    desired_generation: u64,
    pid: u32,
    started_at: u64,
    executable_inode: (u64, u64),
}

#[cfg(target_os = "linux")]
impl DesiredState {
    pub(super) fn boot_rearm_allowed(&self) -> bool {
        self.core_should_be_running && self.pending_scoped_tun_off.is_none()
    }
    pub(super) fn scoped_tun_off_is_authoritative(&self, active: &ActiveOwnerState) -> bool {
        !self.core_should_be_running
            && self.pending_scoped_tun_off.is_none()
            && self.persistence_error.is_none()
            && self.applied_scoped_tun_off_owner == Some(active.generation)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveOwnerState {
    pub owner_key: String,
    pub identity: OwnerIdentity,
    pub app_data_root: String,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub session_token_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_request_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_proxy_outcome: Option<crate::ProxyApplyOutcome>,
    #[cfg(target_os = "macos")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_receipt: Option<sysproxy::PrivilegedProxyReceipt>,
}

pub(super) async fn ensure_owner_read_fence(expected: Option<&ActiveOwnerState>) -> Result<()> {
    let current = load_active_owner().await?;
    let unchanged = match (expected, current.as_ref()) {
        (None, None) => true,
        (Some(expected), Some(current)) => {
            expected.owner_key == current.owner_key
                && expected.generation == current.generation
                && expected.session_token_hash == current.session_token_hash
        }
        _ => false,
    };
    anyhow::ensure!(unchanged, "active owner session changed while collecting the response");
    Ok(())
}

#[cfg(test)]
impl From<&AuthenticatedOwner> for ActiveOwnerState {
    fn from(owner: &AuthenticatedOwner) -> Self {
        Self {
            owner_key: owner.key.clone(),
            identity: owner.identity.clone(),
            app_data_root: owner.app_data_root.to_string_lossy().into_owned(),
            generation: 0,
            session_token_hash: String::new(),
            start_request_hash: None,
            start_proxy_outcome: None,
            #[cfg(target_os = "macos")]
            proxy_receipt: None,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct OwnerGenerationState {
    generation: u64,
}

pub async fn load_owner_desired_state(owner_key: &str) -> Result<DesiredState> {
    if let Some((key, state)) = LIVE_DESIRED_STATE.read().as_ref()
        && key == owner_key
    {
        return Ok(state.clone());
    }
    let path = service_paths()?.for_owner_key(owner_key).desired_state_path();
    Ok(read_owner_desired_state_resilient(&path).await)
}

pub async fn persist_owner_core_started(owner: &AuthenticatedOwner, config: &ClashConfig) -> Result<DesiredState> {
    update_owner_desired_state(&owner.key, |state| {
        state.core_should_be_running = true;
        #[cfg(target_os = "linux")]
        {
            // An explicit new start supersedes the old scoped attempt.
            state.pending_scoped_tun_off = None;
            state.applied_scoped_tun_off_owner = None;
        }
        state.last_clash_config = Some(config.clone());
        state.last_writer_config = Some(config.log_config.clone());
    })
    .await
}

pub async fn persist_owner_core_stopped(owner: &AuthenticatedOwner) -> Result<DesiredState> {
    persist_owner_core_stopped_by_key(&owner.key).await
}

pub async fn persist_owner_core_stopped_by_key(owner_key: &str) -> Result<DesiredState> {
    update_owner_desired_state(owner_key, |state| {
        state.core_should_be_running = false;
        #[cfg(target_os = "linux")]
        {
            state.pending_scoped_tun_off = None;
            state.applied_scoped_tun_off_owner = None;
        }
    })
    .await
}

pub async fn persist_owner_writer_config(owner: &AuthenticatedOwner, config: &WriterConfig) -> Result<DesiredState> {
    update_owner_desired_state(&owner.key, |state| {
        state.last_writer_config = Some(config.clone());
        if let Some(clash_config) = state.last_clash_config.as_mut() {
            clash_config.log_config = config.clone();
        }
    })
    .await
}

pub async fn load_active_owner() -> Result<Option<ActiveOwnerState>> {
    let path = service_paths()?.active_owner_path();
    secure_state_file_if_exists(&path)?;
    match tokio::fs::read(&path).await {
        Ok(content) => serde_json::from_slice(&content)
            .map(Some)
            .with_context(|| format!("failed to parse active owner {path:?}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read active owner {path:?}")),
    }
}

#[cfg(test)]
pub async fn persist_active_owner(owner: &AuthenticatedOwner) -> Result<ActiveOwnerState> {
    let _guard = DESIRED_STATE_LOCK.lock().await;
    let state = ActiveOwnerState::from(owner);
    write_json_atomic(&service_paths()?.active_owner_path(), &state).await?;
    Ok(state)
}

#[cfg(test)]
pub async fn commit_active_owner_session(owner: &AuthenticatedOwner, session_token: &str) -> Result<ActiveOwnerState> {
    commit_active_owner_start(owner, session_token, None).await
}

pub(super) async fn commit_active_owner_start(
    owner: &AuthenticatedOwner,
    session_token: &str,
    start_request_hash: Option<String>,
) -> Result<ActiveOwnerState> {
    let session_token_hash = hash_session_token(session_token)?;
    let _guard = DESIRED_STATE_LOCK.lock().await;
    let paths = service_paths()?;
    let generation_path = paths.owner_generation_path();
    let mut generation_state: OwnerGenerationState = read_json_or_default(&generation_path).await?;
    generation_state.generation = generation_state.generation.saturating_add(1);
    write_json_atomic(&generation_path, &generation_state).await?;

    let state = ActiveOwnerState {
        owner_key: owner.key.clone(),
        identity: owner.identity.clone(),
        app_data_root: owner.app_data_root.to_string_lossy().into_owned(),
        generation: generation_state.generation,
        session_token_hash,
        start_request_hash,
        start_proxy_outcome: None,
        #[cfg(target_os = "macos")]
        proxy_receipt: None,
    };
    write_json_atomic(&paths.active_owner_path(), &state).await?;
    Ok(state)
}

pub(super) async fn persist_start_result(
    active: &mut ActiveOwnerState,
    outcome: crate::ProxyApplyOutcome,
) -> Result<()> {
    let _guard = DESIRED_STATE_LOCK.lock().await;
    let mut current = load_active_owner()
        .await?
        .context("active owner disappeared before Start result commit")?;
    ensure_same_session(active, &current)?;
    current.start_proxy_outcome = Some(outcome);
    write_json_atomic(&service_paths()?.active_owner_path(), &current).await?;
    *active = current;
    Ok(())
}

fn ensure_same_session(expected: &ActiveOwnerState, current: &ActiveOwnerState) -> Result<()> {
    anyhow::ensure!(
        expected.owner_key == current.owner_key
            && expected.generation == current.generation
            && expected.session_token_hash == current.session_token_hash,
        "active owner session changed"
    );
    Ok(())
}

#[cfg(all(target_os = "macos", any(not(feature = "test"), test)))]
pub(super) async fn persist_proxy_receipt(
    expected: &ActiveOwnerState,
    receipt: Option<sysproxy::PrivilegedProxyReceipt>,
) -> Result<()> {
    let _guard = DESIRED_STATE_LOCK.lock().await;
    let mut current = load_active_owner()
        .await?
        .context("active owner is unavailable for proxy receipt")?;
    ensure_same_session(expected, &current)?;
    #[cfg(all(test, not(feature = "test"), feature = "client"))]
    if let Some(receipt) = receipt.as_ref() {
        crate::core::proxy::native_tests::before_proxy_write(receipt)?;
    }
    current.proxy_receipt = receipt;
    write_json_atomic(&service_paths()?.active_owner_path(), &current).await
}

pub async fn clear_active_owner() -> Result<()> {
    let _guard = DESIRED_STATE_LOCK.lock().await;
    let path = service_paths()?.active_owner_path();
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("failed to remove active owner {path:?}")),
    }
}

pub async fn restore_desired_state() -> Result<()> {
    backup_legacy_desired_states().await;

    let Some(active_owner) = load_active_owner().await? else {
        info!("No active owner to restore");
        return Ok(());
    };
    CORE_MANAGER.lock().await.restore_proxy_scope(active_owner.clone());
    let path = service_paths()?
        .for_owner_key(&active_owner.owner_key)
        .desired_state_path();
    let state = read_owner_desired_state_resilient(&path).await;
    *LIVE_DESIRED_STATE.write() = Some((active_owner.owner_key.clone(), state.clone()));

    if !state.core_should_be_running {
        CORE_MANAGER.lock().await.proxy_scope().finish().await?;
        if let Some(writer_config) = state.last_writer_config.as_ref()
            && let Err(error) = set_or_update_writer(writer_config).await
        {
            warn!("Failed to restore writer config: {error}");
        }
        info!("Desired state does not require core restore");
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    if !state.boot_rearm_allowed() {
        // An interrupted OFF cannot be acknowledged after a restart, but
        // it also must not automatically start a replacement child.
        return Ok(());
    }

    let Some(mut config) = state.last_clash_config else {
        let proxy_result = CORE_MANAGER.lock().await.proxy_scope().finish().await;
        persist_owner_core_stopped_by_key(&active_owner.owner_key).await?;
        set_core_lifecycle_state(ServiceLifecycleState::Fatal);
        proxy_result.context("missing core configuration; proxy cleanup remains pending")?;
        anyhow::bail!("desired state requests core restore but has no ClashConfig");
    };

    if let Some(writer_config) = state.last_writer_config {
        config.log_config = writer_config;
    }
    info!("Restoring core from desired state generation {}", state.generation);
    let start_result = {
        let mut manager = CORE_MANAGER.lock().await;
        manager.start_core(config, active_owner.identity.clone()).await
    };
    if let Err(error) = start_result {
        // A missing core path makes the desired state stale; retain intent for other errors.
        if core_path_is_unusable(&error) {
            let proxy_result = CORE_MANAGER.lock().await.proxy_scope().finish().await;
            warn!(
                "Persisted core path cannot be launched (missing, moved, or no longer in a \
                 location this build trusts); clearing desired core-run state to stop retrying: {error:#}"
            );
            if let Err(clear_error) = persist_owner_core_stopped_by_key(&active_owner.owner_key).await {
                warn!("Failed to clear stale desired state after not-found core path: {clear_error:#}");
            }
            set_core_lifecycle_state(if proxy_result.is_ok() {
                ServiceLifecycleState::Running
            } else {
                ServiceLifecycleState::Fatal
            });
            return proxy_result.context("unusable core stopped; proxy cleanup remains pending");
        }
        set_core_lifecycle_state(ServiceLifecycleState::Fatal);
        return Err(error);
    }
    Ok(())
}

/// Clears intent only for core-path validation errors, including metadata/ACL failures.
/// An unrelated `NotFound`, such as a missing volatile IPC directory, must retain intent.
fn core_path_is_unusable(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<ServiceError>().is_some_and(|service_error| {
            matches!(
                service_error.code,
                ServiceErrorCode::InvalidInstallLocation | ServiceErrorCode::InvalidRuntimeAsset
            )
        })
    })
}

async fn backup_legacy_desired_states() {
    let paths = match service_paths() {
        Ok(paths) => paths,
        Err(error) => {
            warn!("Could not locate legacy desired state for backup: {error}");
            return;
        }
    };
    let legacy_files = vec![paths.desired_state_path().to_path_buf()];
    #[cfg(target_os = "macos")]
    let legacy_files = legacy_files
        .into_iter()
        .chain([
            std::path::PathBuf::from("/var/lib/meow-verge-service/desired-state.json"),
            std::path::PathBuf::from("/var/root/.local/state/meow-verge-service/desired-state.json"),
        ])
        .collect::<Vec<_>>();

    for legacy in legacy_files {
        match backup_legacy_state_file(&legacy).await {
            Ok(Some(backup)) => info!("Backed up legacy desired-state {:?} -> {:?}", legacy, backup),
            Ok(None) => {}
            Err(error) => warn!("Failed to back up legacy desired-state {:?}: {}", legacy, error),
        }
    }
}

async fn backup_legacy_state_file(path: &std::path::Path) -> Result<Option<std::path::PathBuf>> {
    match tokio::fs::try_exists(path).await {
        Ok(false) => return Ok(None),
        Ok(true) => {}
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect legacy state {path:?}"));
        }
    }

    let backup = path.with_extension("json.legacy.bak");
    tokio::fs::rename(path, &backup)
        .await
        .with_context(|| format!("failed to back up legacy state {path:?} to {backup:?}"))?;
    Ok(Some(backup))
}

async fn update_owner_desired_state(owner_key: &str, update: impl FnOnce(&mut DesiredState)) -> Result<DesiredState> {
    let _guard = DESIRED_STATE_LOCK.lock().await;
    let path = service_paths()?.for_owner_key(owner_key).desired_state_path();
    let mut state = load_owner_desired_state(owner_key).await?;
    update(&mut state);
    state.generation = state.generation.saturating_add(1);
    state.updated_at = unix_timestamp_secs();
    state.persistence_error = None;
    let mut pending = state.clone();
    pending.persistence_error = Some("Recovery state persistence is pending".to_owned());
    *LIVE_DESIRED_STATE.write() = Some((owner_key.to_owned(), pending));
    if let Err(error) = write_json_atomic(&path, &state).await {
        state.persistence_error = Some(format!("{error:#}"));
        warn!(
            "Failed to persist owner desired state {:?}; continuing with live core state: {error:#}",
            path
        );
    }
    *LIVE_DESIRED_STATE.write() = Some((owner_key.to_owned(), state.clone()));
    Ok(state)
}

/// Records a boot inhibit for the authenticated owner without changing the owner lease.
/// The IPC transaction must hold the owner lifecycle lock and settle the old launch
/// before calling this function. An error is not an applied acknowledgement.
#[cfg(target_os = "linux")]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "used by the staged offline intent transaction, not exposed over IPC yet"
    )
)]
pub(super) async fn persist_boot_inhibit(active: &ActiveOwnerState, expected_generation: u64) -> Result<DesiredState> {
    let _guard = DESIRED_STATE_LOCK.lock().await;
    ensure_owner_read_fence(Some(active)).await?;
    let path = service_paths()?.for_owner_key(&active.owner_key).desired_state_path();
    let mut state = load_owner_desired_state(&active.owner_key).await?;
    anyhow::ensure!(
        state.generation == expected_generation,
        "boot desired generation changed"
    );
    anyhow::ensure!(state.core_should_be_running, "no saved core boot intent is active");
    anyhow::ensure!(state.persistence_error.is_none(), "existing boot intent is not durable");
    state.generation = state
        .generation
        .checked_add(1)
        .context("boot desired generation exhausted")?;
    state.core_should_be_running = false;
    state.updated_at = unix_timestamp_secs();
    write_json_atomic(&path, &state).await?;
    let directory = path.parent().context("boot desired state has no parent directory")?;
    // The file contents are synced by write_json_atomic; the rename also has
    // to survive a crash before the caller can acknowledge the inhibit.
    // In particular, a sync error after rename still means no acknowledgement;
    // the settled old attempt must not be rearmed while commit is uncertain.
    tokio::fs::File::open(directory).await?.sync_all().await?;
    *LIVE_DESIRED_STATE.write() = Some((active.owner_key.clone(), state.clone()));
    Ok(state)
}

#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "typed transaction awaits guarded watchdog integration")]
fn marker_from_target(target: &crate::core::manager::retained_stop::ExpectedChild) -> Result<PendingScopedTunOff> {
    Ok(PendingScopedTunOff {
        owner_generation: target.launch.owner_generation,
        desired_generation: target.launch.desired_generation,
        pid: target.pid,
        started_at: target.process.started_at,
        executable_inode: target.process.executable_inode.context("owned child inode required")?,
    })
}

#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "typed transaction awaits guarded watchdog integration")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ScopedPersistenceFault {
    None,
    #[cfg(test)]
    BeforeWrite,
    #[cfg(test)]
    BeforeDirectorySync,
}

// Lifecycle lock must be held by the authenticated service transaction.
// Storage independently checks the same active owner plus durable generation.
#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "typed transaction awaits guarded watchdog integration")]
pub(super) async fn stage_scoped_tun_off(
    active: &ActiveOwnerState,
    target: &crate::core::manager::retained_stop::ExpectedChild,
    fault: ScopedPersistenceFault,
) -> Result<()> {
    let _guard = DESIRED_STATE_LOCK.lock().await;
    ensure_owner_read_fence(Some(active)).await?;
    let marker = marker_from_target(target)?;
    let mut state = load_owner_desired_state(&active.owner_key).await?;
    anyhow::ensure!(
        target.launch.owner_key == active.owner_key
            && state.boot_rearm_allowed()
            && state.persistence_error.is_none()
            && marker.owner_generation == active.generation
            && marker.desired_generation == state.generation
            && marker.pid != 0
            && marker.started_at != 0
            && marker.executable_inode.1 != 0,
        "scoped TUN OFF admission no longer matches durable intent"
    );
    state.pending_scoped_tun_off = Some(marker);
    persist_scoped_tun_off_state(active, state, fault).await
}

#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "typed transaction awaits guarded watchdog integration")]
pub(super) async fn complete_scoped_tun_off(
    active: &ActiveOwnerState,
    receipt: &crate::core::manager::startup_progress::tun_cancel_candidate::ScopedTunOffReceipt,
    fault: ScopedPersistenceFault,
) -> Result<()> {
    let _guard = DESIRED_STATE_LOCK.lock().await;
    ensure_owner_read_fence(Some(active)).await?;
    let mut state = load_owner_desired_state(&active.owner_key).await?;
    let marker = marker_from_target(receipt.target())?;
    anyhow::ensure!(
        receipt.target().launch.owner_key == active.owner_key
            && state.pending_scoped_tun_off.as_ref() == Some(&marker)
            && state.generation == marker.desired_generation
            && active.generation == marker.owner_generation,
        "scoped TUN OFF receipt is missing or stale"
    );
    state.generation = state
        .generation
        .checked_add(1)
        .context("boot desired generation exhausted")?;
    state.core_should_be_running = false;
    state.pending_scoped_tun_off = None;
    state.applied_scoped_tun_off_owner = Some(active.generation);
    state.persistence_error = None;
    persist_scoped_tun_off_state(active, state, fault).await
}

#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "typed transaction awaits guarded watchdog integration")]
pub(super) async fn reconcile_scoped_route_won(
    active: &ActiveOwnerState,
    proof: &crate::core::manager::startup_progress::tun_cancel_candidate::ScopedTunRouteWon,
    fault: ScopedPersistenceFault,
) -> Result<()> {
    let _guard = DESIRED_STATE_LOCK.lock().await;
    ensure_owner_read_fence(Some(active)).await?;
    let mut state = load_owner_desired_state(&active.owner_key).await?;
    let target = proof.target();
    let marker = marker_from_target(target)?;
    anyhow::ensure!(
        target.launch.owner_key == active.owner_key
            && active.generation == marker.owner_generation
            && state.generation == marker.desired_generation
            && state.core_should_be_running
            && state.pending_scoped_tun_off.as_ref() == Some(&marker),
        "route-won proof is missing or stale"
    );
    // Clear only our exact transient fence; the existing desired ON intent
    // and generation remain unchanged. Do not disturb live ownership.
    state.pending_scoped_tun_off = None;
    state.persistence_error = None;
    persist_scoped_tun_off_state(active, state, fault).await
}

#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "typed transaction awaits guarded watchdog integration")]
async fn persist_scoped_tun_off_state(
    active: &ActiveOwnerState,
    mut state: DesiredState,
    fault: ScopedPersistenceFault,
) -> Result<()> {
    let path = service_paths()?.for_owner_key(&active.owner_key).desired_state_path();
    state.updated_at = unix_timestamp_secs();
    // Also fence this process if rename succeeds but the directory sync
    // fails. Durability failure must never authorize a command or report OFF.
    let mut fail_closed = load_owner_desired_state(&active.owner_key).await?;
    if fail_closed.pending_scoped_tun_off.is_none() {
        fail_closed.pending_scoped_tun_off = state.pending_scoped_tun_off.clone();
    }
    fail_closed.persistence_error = Some("Scoped TUN OFF durability uncertain".into());
    *LIVE_DESIRED_STATE.write() = Some((active.owner_key.clone(), fail_closed));
    #[cfg(not(test))]
    let ScopedPersistenceFault::None = fault;
    #[cfg(test)]
    anyhow::ensure!(fault != ScopedPersistenceFault::BeforeWrite, "injected pre-write error");
    write_json_atomic(&path, &state).await?;
    #[cfg(test)]
    anyhow::ensure!(
        fault != ScopedPersistenceFault::BeforeDirectorySync,
        "injected post-rename error"
    );
    tokio::fs::File::open(path.parent().context("desired state has no parent directory")?)
        .await?
        .sync_all()
        .await?;
    *LIVE_DESIRED_STATE.write() = Some((active.owner_key.clone(), state));
    Ok(())
}

// Desired state is best-effort; authorization state remains strict.
async fn read_owner_desired_state_resilient(path: &std::path::Path) -> DesiredState {
    if let Err(error) = secure_state_file_if_exists(path) {
        warn!(
            "Owner desired state {:?} cannot be secured; ignoring the persisted recovery hint: {error:#}",
            path
        );
        return DesiredState::default();
    }

    let content = match tokio::fs::read(path).await {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return DesiredState::default();
        }
        Err(error) => {
            warn!(
                "Owner desired state {:?} cannot be read; ignoring the persisted recovery hint: {error:#}",
                path
            );
            return DesiredState::default();
        }
    };

    match serde_json::from_slice(&content) {
        Ok(state) => state,
        Err(parse_error) => {
            match quarantine_corrupt_owner_desired_state(path).await {
                Ok(backup) => warn!(
                    "Quarantined corrupt owner desired state {:?} at {:?}: {}",
                    path, backup, parse_error
                ),
                Err(quarantine_error) => warn!(
                    "Owner desired state {:?} is corrupt and could not be quarantined: {}; quarantine failed: {quarantine_error:#}",
                    path, parse_error
                ),
            }
            DesiredState::default()
        }
    }
}

async fn quarantine_corrupt_owner_desired_state(path: &std::path::Path) -> Result<std::path::PathBuf> {
    let backup = sibling_state_path(path, "corrupt");
    tokio::fs::rename(path, &backup)
        .await
        .with_context(|| format!("failed to quarantine corrupt state {path:?} at {backup:?}"))?;
    Ok(backup)
}

async fn read_json_or_default<T>(path: &std::path::Path) -> Result<T>
where
    T: for<'de> Deserialize<'de> + Default,
{
    secure_state_file_if_exists(path)?;
    match tokio::fs::read(path).await {
        Ok(content) => serde_json::from_slice(&content).with_context(|| format!("failed to parse state {path:?}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("failed to read state {path:?}")),
    }
}

async fn write_json_atomic<T>(path: &std::path::Path, value: &T) -> Result<()>
where
    T: Serialize,
{
    crate::core::paths::ensure_persistent_state_layout()?;
    if let Some(parent) = path.parent() {
        crate::core::platform_security::ensure_private_service_directory(parent)?;
    }

    let temp_path = sibling_state_path(path, "tmp");
    let json = serde_json::to_vec_pretty(value)?;
    let result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .await
            .with_context(|| format!("failed to create state temp file {temp_path:?}"))?;
        file.write_all(&json)
            .await
            .with_context(|| format!("failed to write state temp file {temp_path:?}"))?;
        file.flush()
            .await
            .with_context(|| format!("failed to flush state temp file {temp_path:?}"))?;
        file.sync_all()
            .await
            .with_context(|| format!("failed to sync state temp file {temp_path:?}"))?;
        drop(file);
        secure_state_file_if_exists(&temp_path)?;
        crate::core::atomic_file::replace(&temp_path, path)
            .await
            .with_context(|| format!("failed to move state into {path:?}"))?;
        secure_state_file_if_exists(path)?;
        Ok(())
    }
    .await;

    if result.is_err()
        && let Err(cleanup_error) = tokio::fs::remove_file(&temp_path).await
        && cleanup_error.kind() != std::io::ErrorKind::NotFound
    {
        warn!("Failed to clean up state temp file {:?}: {}", temp_path, cleanup_error);
    }
    result
}

fn sibling_state_path(path: &std::path::Path, role: &str) -> std::path::PathBuf {
    let sequence = STATE_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(
        "{file_name}.{role}-{}-{timestamp}-{sequence}",
        std::process::id()
    ))
}

fn secure_state_file_if_exists(path: &std::path::Path) -> Result<()> {
    crate::core::platform_security::secure_private_service_file_if_exists(path)?;
    Ok(())
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod owner_tests {

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::serial]
    async fn scoped_tun_off_crash_fence_and_matching_receipt() -> anyhow::Result<()> {
        exercise_scoped_tun_off_crash_fence(None).await
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::serial]
    #[ignore = "requires throwaway native Linux network namespace and exact core binary"]
    async fn native_scoped_tun_off_owned_child_and_durable_state() -> anyhow::Result<()> {
        use anyhow::Context as _;
        use std::{fs, os::unix::fs::MetadataExt as _, path::PathBuf};
        let outer: u64 = std::env::var("MVR_SCOPED_TUN_OUTER_NETNS")?.parse()?;
        anyhow::ensure!(
            fs::metadata("/proc/self/ns/net")?.ino() != outer,
            "refusing to run in outer network namespace"
        );
        let core = PathBuf::from(std::env::var_os("MVR_SCOPED_TUN_NATIVE_CORE").context("missing exact core path")?)
            .canonicalize()?;
        let fixture =
            PathBuf::from(std::env::var_os("MVR_SCOPED_TUN_WORK").context("missing isolated fixture directory")?)
                .canonicalize()?;
        let config = fixture.join("config.yaml");
        let socket = fixture.join("controller.sock");
        std::fs::write(
            &config,
            "log-level: info\nmode: direct\ndns:\n  enable: false\ntun:\n  enable: true\n  device: meow-wait\n  auto-route: global\n  dns-hijack: []\nrules:\n  - MATCH,DIRECT\n",
        )?;
        let mut cmd = tokio::process::Command::new(core);
        cmd.arg("-d")
            .arg(&fixture)
            .arg("-f")
            .arg(config)
            .arg("--ext-ctl-unix")
            .arg(&socket)
            .arg("--wait-for-physical-route");
        exercise_scoped_tun_off_crash_fence(Some(cmd)).await?;
        anyhow::ensure!(!socket.exists(), "cancelled child opened controller IPC");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::serial]
    async fn route_won_clears_only_its_pending_marker_and_preserves_desired_on() -> anyhow::Result<()> {
        use super::*;
        use crate::core::manager::{
            retained_stop::LaunchIdentity, startup_progress::tests::acquire_route_won_with_fixture,
        };
        use ScopedPersistenceFault::*;
        let owner = test_owner(91_504);
        let token = "75".repeat(32);
        let active = commit_active_owner_session(&owner, &token).await?;
        let session = crate::OwnerSessionProof {
            generation: active.generation,
            token,
        };
        use crate::core::server::offline_intent::reconcile_authenticated_route_won;
        let path = service_paths()?.for_owner_key(&owner.key).desired_state_path();
        write_json_atomic(
            &path,
            &DesiredState {
                core_should_be_running: true,
                generation: 19,
                ..DesiredState::default()
            },
        )
        .await?;
        let launch = LaunchIdentity {
            owner_key: owner.key.clone(),
            owner_generation: active.generation,
            desired_generation: 19,
        };
        let active_ref = &active;
        let proof = acquire_route_won_with_fixture(launch.clone(), "late-held", |target| async move {
            stage_scoped_tun_off(active_ref, &target, None).await
        })
        .await?;
        let before = read_owner_desired_state_resilient(&path).await;
        assert!(!before.boot_rearm_allowed());
        assert!(before.core_should_be_running);
        let mut stale_owner = active.clone();
        stale_owner.generation -= 1;
        let mut wrong_session = session.clone();
        wrong_session.token = "76".repeat(32);
        assert!(
            reconcile_authenticated_route_won(&owner, &wrong_session, &active, &proof, None)
                .await
                .is_err()
        );
        assert!(
            reconcile_authenticated_route_won(&owner, &session, &stale_owner, &proof, None)
                .await
                .is_err()
        );
        assert!(
            reconcile_authenticated_route_won(&owner, &session, &active, &proof, BeforeWrite)
                .await
                .is_err()
        );
        assert!(!read_owner_desired_state_resilient(&path).await.boot_rearm_allowed());
        reconcile_authenticated_route_won(&owner, &session, &active, &proof, None).await?;
        let restored = read_owner_desired_state_resilient(&path).await;
        assert!(restored.boot_rearm_allowed());
        assert_eq!(restored.generation, 19);
        assert!(
            reconcile_authenticated_route_won(&owner, &session, &active, &proof, None)
                .await
                .is_err()
        );
        let early = acquire_route_won_with_fixture(launch, "early-held", |target| async move {
            stage_scoped_tun_off(active_ref, &target, None).await
        })
        .await?;
        assert!(
            reconcile_authenticated_route_won(&owner, &session, &active, &proof, None)
                .await
                .is_err()
        );
        reconcile_authenticated_route_won(&owner, &session, &active, &early, None).await?;
        assert!(read_owner_desired_state_resilient(&path).await.boot_rearm_allowed());
        let guard = LaunchIdentity {
            owner_key: owner.key.clone(),
            owner_generation: active.generation,
            desired_generation: 19,
        };
        let uncertain = acquire_route_won_with_fixture(guard, "early-uncertain", |target| async move {
            assert!(
                stage_scoped_tun_off(active_ref, &target, BeforeDirectorySync)
                    .await
                    .is_err()
            );
            Ok(())
        })
        .await?;
        assert!(!read_owner_desired_state_resilient(&path).await.boot_rearm_allowed());
        reconcile_authenticated_route_won(&owner, &session, &active, &uncertain, None).await?;
        assert!(read_owner_desired_state_resilient(&path).await.boot_rearm_allowed());
        clear_active_owner().await?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    async fn exercise_scoped_tun_off_crash_fence(native: Option<tokio::process::Command>) -> anyhow::Result<()> {
        use super::*;
        let owner = test_owner(91_503);
        let active = commit_active_owner_session(&owner, &"74".repeat(32)).await?;
        let path = service_paths()?.for_owner_key(&owner.key).desired_state_path();
        write_json_atomic(
            &path,
            &DesiredState {
                core_should_be_running: true,
                generation: 7,
                ..DesiredState::default()
            },
        )
        .await?;
        use crate::core::manager::{
            retained_stop::LaunchIdentity, startup_progress::tests::acquire_receipt_with_fixture,
        };
        use ScopedPersistenceFault::*;
        let launch = LaunchIdentity {
            owner_key: owner.key.clone(),
            owner_generation: active.generation,
            desired_generation: 7,
        };
        let active_ref = &active;
        let path_ref = &path;
        let receipt = acquire_receipt_with_fixture(launch, native, |target| async move {
            let marker = marker_from_target(&target)?;
            let mut stale = target.clone();
            stale.launch.desired_generation = 6;
            assert!(stage_scoped_tun_off(active_ref, &stale, None).await.is_err());
            let mut other_owner = target.clone();
            other_owner.launch.owner_key.push_str("-other");
            assert!(stage_scoped_tun_off(active_ref, &other_owner, None).await.is_err());
            assert!(
                load_owner_desired_state(&active_ref.owner_key)
                    .await?
                    .boot_rearm_allowed()
            );
            stage_scoped_tun_off(active_ref, &target, None).await?;
            assert!(stage_scoped_tun_off(active_ref, &target, None).await.is_err());
            // Reload from disk, never from the optimistic cache.
            let recovered = read_owner_desired_state_resilient(path_ref).await;
            assert!(!recovered.boot_rearm_allowed());
            assert!(recovered.core_should_be_running);
            assert_eq!(recovered.pending_scoped_tun_off.as_ref(), Some(&marker));
            Ok(())
        })
        .await?;
        assert!(complete_scoped_tun_off(&active, &receipt, BeforeWrite).await.is_err());
        let prior = read_owner_desired_state_resilient(&path).await;
        assert!(prior.core_should_be_running);
        assert!(!prior.boot_rearm_allowed());
        assert!(
            complete_scoped_tun_off(&active, &receipt, BeforeDirectorySync)
                .await
                .is_err()
        );
        let live = load_owner_desired_state(&owner.key).await?;
        assert!(live.core_should_be_running);
        assert!(!live.boot_rearm_allowed());
        assert!(live.persistence_error.is_some());
        // The rename already happened, but the caller received an error.
        let after_rename = read_owner_desired_state_resilient(&path).await;
        assert!(!after_rename.core_should_be_running);
        assert_eq!(after_rename.generation, 8);
        complete_scoped_tun_off(&active, &receipt, None).await?;
        let disk = read_owner_desired_state_resilient(&path).await;
        assert!(disk.scoped_tun_off_is_authoritative(&active));
        let status = crate::core::status::service_status_snapshot(&owner).await?;
        assert_eq!(status.scoped_offline_tun_disabled, Some(true));
        let mut newer = active.clone();
        newer.generation += 1;
        assert!(!disk.scoped_tun_off_is_authoritative(&newer));

        assert!(complete_scoped_tun_off(&active, &receipt, None).await.is_err());
        clear_active_owner().await?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn missing_restore_configuration_is_not_reported_as_settling() -> anyhow::Result<()> {
        use super::*;
        let owner = test_owner(91_502);
        commit_active_owner_session(&owner, &"73".repeat(32)).await?;
        let path = service_paths()?.for_owner_key(&owner.key).desired_state_path();
        write_json_atomic(
            &path,
            &DesiredState {
                core_should_be_running: true,
                ..DesiredState::default()
            },
        )
        .await?;
        let error = tokio::time::timeout(std::time::Duration::from_secs(3), restore_desired_state())
            .await?
            .unwrap_err();
        assert!(error.to_string().contains("no ClashConfig"));
        assert!(!load_owner_desired_state(&owner.key).await?.core_should_be_running);
        let status = crate::core::status::service_status_snapshot(&owner).await?;
        assert!(!status.desired_core_should_be_running);
        assert_eq!(crate::core::state::core_lifecycle_state(), ServiceLifecycleState::Fatal);
        clear_active_owner().await?;
        set_core_lifecycle_state(ServiceLifecycleState::Running);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::serial]
    async fn proxy_receipt_commit_preserves_start_result_and_rejects_displaced_owner() -> anyhow::Result<()> {
        use super::*;
        let owner = test_owner(91_501);
        let mut active = commit_active_owner_session(&owner, &"71".repeat(32)).await?;
        let receipt = serde_json::from_value(serde_json::json!({
            "service_id": "isolated-fixture-only", "states": [vec![serde_json::Value::Null; 12]],
        }))?;
        persist_proxy_receipt(&active, Some(receipt)).await?;
        persist_start_result(&mut active, crate::ProxyApplyOutcome::Applied).await?;
        assert!(active.proxy_receipt.is_some());
        let restored = load_active_owner().await?.unwrap();
        assert_eq!(restored.proxy_receipt, active.proxy_receipt);
        let newer = commit_active_owner_session(&owner, &"72".repeat(32)).await?;
        assert!(persist_proxy_receipt(&active, None).await.is_err());
        assert_eq!(load_active_owner().await?.unwrap().generation, newer.generation);
        clear_active_owner().await?;
        Ok(())
    }
    use super::{
        backup_legacy_state_file, clear_active_owner, commit_active_owner_session, load_active_owner,
        load_owner_desired_state, persist_active_owner, persist_owner_core_started, persist_owner_core_stopped,
        write_json_atomic,
    };
    use crate::core::auth::AuthenticatedOwner;
    use crate::{ClashConfig, CoreConfig, OwnerIdentity};
    use serial_test::serial;

    fn test_owner(uid: u32) -> AuthenticatedOwner {
        AuthenticatedOwner {
            key: uid.to_string(),
            identity: OwnerIdentity::Unix { uid, gid: 20 },
            app_data_root: std::env::temp_dir(),
        }
    }

    #[tokio::test]
    #[serial]
    async fn unusable_restored_core_does_not_reserve_execution() -> anyhow::Result<()> {
        let owner = test_owner(90_019);
        let directory = std::env::temp_dir().join(format!("missing-core-restore-{}", std::process::id()));
        std::fs::create_dir_all(&directory)?;
        let config = ClashConfig {
            core_config: CoreConfig {
                expected_core_sha256: None,
                core_path: "/missing/verge-meow".into(),
                core_ipc_path: directory.join("core.sock").to_string_lossy().into_owned(),
                ..Default::default()
            },
            log_config: Default::default(),
        };
        persist_owner_core_started(&owner, &config).await?;
        persist_active_owner(&owner).await?;
        assert!(crate::core::installation::inspect(&[], false).await?.core_busy);
        tokio::time::timeout(std::time::Duration::from_secs(3), super::restore_desired_state()).await??;
        let status = crate::core::installation::inspect(&[], false).await?;
        let occupied = status.core_busy;
        assert!(status.service_sha256.is_empty());
        clear_active_owner().await?;
        std::fs::remove_dir_all(directory)?;
        assert!(!occupied, "a failed restore with no core must permit Sidecar handoff");
        Ok(())
    }

    #[tokio::test]
    #[serial]
    async fn owner_read_fence_rejects_a_b_a_session_changes() -> anyhow::Result<()> {
        let a = test_owner(93_101);
        let b = test_owner(93_102);
        let first = commit_active_owner_session(&a, &"91".repeat(32)).await?;
        super::ensure_owner_read_fence(Some(&first)).await?;
        commit_active_owner_session(&b, &"92".repeat(32)).await?;
        assert!(super::ensure_owner_read_fence(Some(&first)).await.is_err());
        let last = commit_active_owner_session(&a, &"93".repeat(32)).await?;
        assert!(super::ensure_owner_read_fence(Some(&first)).await.is_err());
        super::ensure_owner_read_fence(Some(&last)).await?;
        clear_active_owner().await?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial]
    async fn boot_inhibit_durably_advances_and_preserves_the_lease() -> anyhow::Result<()> {
        let owner = test_owner(93_201);
        let token = "8a".repeat(32);
        let active = commit_active_owner_session(&owner, &token).await?;
        let initial = persist_owner_core_started(&owner, &ClashConfig::default()).await?;
        assert!(
            super::persist_boot_inhibit(&active, initial.generation + 1)
                .await
                .is_err()
        );
        let mut stale_lease = active.clone();
        stale_lease.generation -= 1;
        assert!(
            super::persist_boot_inhibit(&stale_lease, initial.generation)
                .await
                .is_err()
        );
        let updated = super::persist_boot_inhibit(&active, initial.generation).await?;
        let path = crate::service_paths()?.for_owner_key(&owner.key).desired_state_path();
        let disk: super::DesiredState = serde_json::from_slice(&std::fs::read(path)?)?;
        assert_eq!(disk.generation, initial.generation + 1);
        assert_eq!(updated.generation, disk.generation);
        assert!(!disk.core_should_be_running);
        assert!(disk.last_clash_config.is_some());
        assert_eq!(load_active_owner().await?, Some(active));
        clear_active_owner().await?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial]
    async fn unwritable_boot_inhibit_does_not_publish_or_acknowledge() -> anyhow::Result<()> {
        let owner = test_owner(93_202);
        let active = commit_active_owner_session(&owner, &"8b".repeat(32)).await?;
        let initial = persist_owner_core_started(&owner, &ClashConfig::default()).await?;
        let path = crate::service_paths()?.for_owner_key(&owner.key).desired_state_path();
        let before = std::fs::read(&path)?;
        std::fs::remove_file(&path)?;
        std::fs::create_dir(&path)?;
        assert!(super::persist_boot_inhibit(&active, initial.generation).await.is_err());
        let live = load_owner_desired_state(&owner.key).await?;
        assert_eq!(live.generation, initial.generation);
        assert!(live.core_should_be_running);
        assert_eq!(load_active_owner().await?, Some(active));
        std::fs::remove_dir(&path)?;
        std::fs::write(&path, before)?;
        clear_active_owner().await?;
        Ok(())
    }

    #[tokio::test]
    async fn desired_state_is_scoped_by_owner_key() -> anyhow::Result<()> {
        let owner_a = test_owner(90_001);
        let owner_b = test_owner(90_002);
        let config = ClashConfig {
            core_config: CoreConfig {
                expected_core_sha256: None,
                core_path: "/tmp/mock-core-a".to_string(),
                ..Default::default()
            },
            log_config: Default::default(),
        };

        persist_owner_core_started(&owner_a, &config).await?;
        persist_owner_core_stopped(&owner_b).await?;

        assert!(load_owner_desired_state(&owner_a.key).await?.core_should_be_running);
        assert!(!load_owner_desired_state(&owner_b.key).await?.core_should_be_running);
        Ok(())
    }

    #[tokio::test]
    #[serial]
    async fn active_owner_can_be_atomically_replaced_and_cleared() -> anyhow::Result<()> {
        let owner_a = test_owner(90_003);
        let owner_b = test_owner(90_004);

        persist_active_owner(&owner_a).await?;
        assert_eq!(
            load_active_owner()
                .await?
                .as_ref()
                .map(|state| state.owner_key.as_str()),
            Some("90003")
        );

        persist_active_owner(&owner_b).await?;
        assert_eq!(
            load_active_owner()
                .await?
                .as_ref()
                .map(|state| state.owner_key.as_str()),
            Some("90004")
        );

        clear_active_owner().await?;
        assert!(load_active_owner().await?.is_none());
        Ok(())
    }

    #[tokio::test]
    #[serial]
    async fn owner_generation_survives_active_owner_clear() -> anyhow::Result<()> {
        clear_active_owner().await?;
        let owner = test_owner(90_005);
        let first_token = "33".repeat(32);
        let first = commit_active_owner_session(&owner, &first_token).await?;

        assert_ne!(first.session_token_hash, first_token);
        assert!(
            !tokio::fs::read_to_string(crate::service_paths()?.active_owner_path())
                .await?
                .contains(&first_token)
        );

        clear_active_owner().await?;
        let second = commit_active_owner_session(&owner, &"44".repeat(32)).await?;

        assert!(second.generation > first.generation);
        clear_active_owner().await?;
        Ok(())
    }

    #[tokio::test]
    #[serial]
    async fn legacy_active_owner_defaults_session_fields() -> anyhow::Result<()> {
        clear_active_owner().await?;
        let owner = test_owner(90_006);
        let legacy_state = serde_json::json!({
            "owner_key": owner.key,
            "identity": owner.identity,
            "app_data_root": owner.app_data_root.to_string_lossy(),
        });
        write_json_atomic(&crate::service_paths()?.active_owner_path(), &legacy_state).await?;

        let active = load_active_owner().await?.expect("legacy owner should load");

        assert_eq!(active.generation, 0);
        assert!(active.session_token_hash.is_empty());
        clear_active_owner().await?;
        Ok(())
    }

    #[tokio::test]
    #[serial]
    async fn session_commit_rejects_non_lowercase_hex_tokens() -> anyhow::Result<()> {
        clear_active_owner().await?;
        let owner = test_owner(90_007);

        for invalid in ["55".repeat(31), "AA".repeat(32), "gg".repeat(32)] {
            assert!(commit_active_owner_session(&owner, &invalid).await.is_err());
        }
        assert!(load_active_owner().await?.is_none());
        Ok(())
    }

    #[tokio::test]
    #[serial]
    async fn corrupt_owner_desired_state_is_quarantined_and_rebuilt() -> anyhow::Result<()> {
        let owner = test_owner(90_008);
        let owner_root = crate::service_paths()?.for_owner_key(&owner.key).root().to_path_buf();
        let _ = std::fs::remove_dir_all(&owner_root);
        std::fs::create_dir_all(&owner_root)?;
        let path = owner_root.join("desired-state.json");
        let damaged = b"\0damaged-json";
        std::fs::write(&path, damaged)?;

        let state = persist_owner_core_started(&owner, &ClashConfig::default()).await?;

        assert!(state.core_should_be_running);
        assert!(load_owner_desired_state(&owner.key).await?.core_should_be_running);
        let backups = std::fs::read_dir(&owner_root)?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("desired-state.json.corrupt-"))
            })
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0])?, damaged);
        std::fs::remove_dir_all(owner_root)?;
        Ok(())
    }

    #[tokio::test]
    #[serial]
    async fn corrupt_owner_desired_state_load_returns_safe_default() -> anyhow::Result<()> {
        let owner = test_owner(90_010);
        let owner_root = crate::service_paths()?.for_owner_key(&owner.key).root().to_path_buf();
        let _ = std::fs::remove_dir_all(&owner_root);
        std::fs::create_dir_all(&owner_root)?;
        let path = owner_root.join("desired-state.json");
        let damaged = b"\0damaged-before-restore";
        std::fs::write(&path, damaged)?;

        let state = load_owner_desired_state(&owner.key).await?;

        assert!(!state.core_should_be_running);
        assert!(state.last_clash_config.is_none());
        assert!(!path.exists());
        let backup = std::fs::read_dir(&owner_root)?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("desired-state.json.corrupt-"))
            })
            .ok_or_else(|| anyhow::anyhow!("corrupt desired state was not quarantined"))?;
        assert_eq!(std::fs::read(backup)?, damaged);
        std::fs::remove_dir_all(owner_root)?;
        Ok(())
    }

    #[tokio::test]
    #[serial]
    async fn unavailable_owner_desired_state_does_not_reject_live_state_change() -> anyhow::Result<()> {
        let owner = test_owner(90_009);
        let owner_root = crate::service_paths()?.for_owner_key(&owner.key).root().to_path_buf();
        let _ = std::fs::remove_dir_all(&owner_root);
        std::fs::create_dir_all(owner_root.join("desired-state.json"))?;

        let state = persist_owner_core_started(&owner, &ClashConfig::default()).await?;

        assert!(state.core_should_be_running);
        assert!(owner_root.join("desired-state.json").is_dir());
        assert!(state.persistence_error.is_some());
        let live = load_owner_desired_state(&owner.key).await?;
        assert!(live.core_should_be_running);
        assert!(live.persistence_error.is_some());
        std::fs::remove_dir_all(owner_root)?;
        Ok(())
    }

    #[tokio::test]
    async fn legacy_global_state_is_backed_up_without_becoming_owner_state() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("legacy-desired-state-backup-{}", std::process::id()));
        let legacy = root.join("desired-state.json");
        let backup = root.join("desired-state.json.legacy.bak");
        std::fs::create_dir_all(&root)?;
        std::fs::write(&legacy, br#"{"core_should_be_running":true}"#)?;

        backup_legacy_state_file(&legacy).await?;

        assert!(!legacy.exists());
        assert_eq!(std::fs::read(&backup)?, br#"{"core_should_be_running":true}"#);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}

#[cfg(test)]
mod core_path_recovery_tests {
    use super::core_path_is_unusable;
    use crate::ServiceErrorCode;
    use crate::core::auth::ServiceError;

    #[test]
    fn a_rejected_core_location_clears_the_desired_state_instead_of_wedging_startup() {
        let error = anyhow::Error::new(ServiceError::new(
            ServiceErrorCode::InvalidInstallLocation,
            "core path is outside /Applications",
        ))
        .context("failed to start core");

        assert!(core_path_is_unusable(&error));
    }

    #[test]
    fn a_vanished_core_binary_is_still_treated_as_unusable() {
        let error = anyhow::Error::new(ServiceError::new(
            ServiceErrorCode::InvalidRuntimeAsset,
            "core is unavailable: No such file or directory (os error 2)",
        ));

        assert!(core_path_is_unusable(&error));
    }

    #[test]
    fn a_missing_volatile_ipc_directory_no_longer_wipes_a_good_desired_state() {
        let error = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::NotFound))
            .context("failed to open core IPC directory");

        assert!(!core_path_is_unusable(&error));
    }

    #[test]
    fn an_unrelated_start_failure_retains_the_desired_state() {
        let error = anyhow::anyhow!("core IPC socket did not appear");

        assert!(!core_path_is_unusable(&error));
    }
}
