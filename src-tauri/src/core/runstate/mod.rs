//! The single answer to how the Core runs and what backs it.
//!
//! Core lifecycle stays in `CoreManager`; this module owns its state, service health, pending
//! actions, and the privileged-operation lock. Reads differ only in freshness.

mod env;
mod health;
mod owner;
mod probe;

use std::{
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use arc_swap::ArcSwap;
use clash_verge_logging::{Type, logging};
use parking_lot::Mutex;
use tokio::sync::Notify;

#[cfg(test)]
pub use env::FakeEnv;
pub use env::{RealEnv, RunStateEnv};
pub use health::{PendingAction, RunState, RunStateView, ServiceHealth};
pub use owner::{OwnerRecoveryReason, OwnerSample, OwnerStep, OwnerWatch};
pub use probe::{CORE_REJECTED_PREFIX, ServiceVersionCheck, ServiceVersionReply, classify_service_version_reply};

use crate::core::manager::RunningMode;
use health::StoredService;
use probe::{CurrentServiceProbe, classify_service_health, probe_outcome};

/// The process-wide Run State, observing the real machine.
pub static RUN_STATE: LazyLock<RunStateStore<RealEnv>> = LazyLock::new(|| RunStateStore::new(RealEnv));

/// Distinguishes silence from a reply that updated Service health with a rejection.
#[derive(Debug)]
pub enum ReadyWaitError {
    /// No readable reply within the attempts budget.
    Unreachable(anyhow::Error),
    /// The Service answered and we rejected the answer; health records why.
    Rejected(anyhow::Error),
}

impl std::fmt::Display for ReadyWaitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(error) | Self::Rejected(error) => write!(formatter, "{error:#}"),
        }
    }
}

/// Service state and revisions share one lock so observations cannot overtake their version bump.
#[derive(Debug, Default)]
struct VersionedService {
    service: StoredService,
    generation: u64,
    observation: u64,
}

impl VersionedService {
    const fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.observation = self.observation.wrapping_add(1);
    }

    const fn next_observation(&mut self) -> u64 {
        self.observation = self.observation.wrapping_add(1);
        self.observation
    }
}

#[derive(Debug)]
struct RuntimeConnection {
    mode: Arc<RunningMode>,
    ready_generation: Option<u64>,
}

#[derive(Debug, Default)]
struct BootObservationSlot {
    epoch: u64,
    #[cfg(target_os = "linux")]
    mutations: usize,
    sample: Option<super::boot_observation::BootCoreObservation>,
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BootObservationAdmission {
    Absent,
    Suppressed,
    Published,
}

#[cfg(target_os = "linux")]
pub(super) struct BootObservationMutation<'a, E: RunStateEnv> {
    store: &'a RunStateStore<E>,
    epoch: u64,
}

#[cfg(target_os = "linux")]
impl<E: RunStateEnv> BootObservationMutation<'_, E> {
    pub(super) const fn epoch(&self) -> u64 {
        self.epoch
    }
}

#[cfg(target_os = "linux")]
impl<E: RunStateEnv> Drop for BootObservationMutation<'_, E> {
    fn drop(&mut self) {
        use super::boot_observation::BootCorePhase;

        let resume_epoch = {
            let mut slot = self.store.boot_observation.lock();
            slot.mutations -= 1;
            // The last release may be an older action. Resume the slot's current
            // epoch, never the epoch stored by that dropping action.
            (slot.mutations == 0
                && slot
                    .sample
                    .is_some_and(|sample| sample.phase != BootCorePhase::Unavailable))
            .then_some(slot.epoch)
        };
        if let Some(epoch) = resume_epoch {
            self.store.env.resume_boot_observation(epoch);
        }
    }
}

/// Holds the Run State and the effects needed to keep it current.
#[derive(Debug)]
pub struct RunStateStore<E: RunStateEnv> {
    env: E,
    service: Mutex<VersionedService>,
    runtime: ArcSwap<RuntimeConnection>,
    boot_observation: Mutex<BootObservationSlot>,
    operation_running: AtomicBool,
    operation_done: Notify,
}

impl<E: RunStateEnv> RunStateStore<E> {
    pub fn new(env: E) -> Self {
        Self {
            env,
            service: Mutex::new(VersionedService::default()),
            runtime: ArcSwap::from_pointee(RuntimeConnection {
                mode: Arc::new(RunningMode::NotRunning),
                ready_generation: None,
            }),
            boot_observation: Mutex::new(BootObservationSlot::default()),
            operation_running: AtomicBool::new(false),
            operation_done: Notify::new(),
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn boot_observation_epoch(&self) -> Option<u64> {
        let current = self.boot_observation.lock();
        (current.mutations == 0
            && current.sample.is_none()
            && matches!(*self.runtime.load().mode, RunningMode::NotRunning))
        .then_some(current.epoch)
    }

    /// Explicit actions suspend observation while attempting ownership. Only
    /// actual owned publication retires the service's observed lease.
    #[cfg(target_os = "linux")]
    pub(super) fn begin_boot_observation_mutation(&self, supersede: bool) -> Option<BootObservationMutation<'_, E>> {
        let mut current = self.boot_observation.lock();
        if !supersede && current.sample.is_some() {
            return None;
        }
        current.epoch = current.epoch.wrapping_add(1);
        current.mutations += 1;
        Some(BootObservationMutation {
            store: self,
            epoch: current.epoch,
        })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn boot_observation(&self, epoch: u64) -> Option<super::boot_observation::BootCoreObservation> {
        let current = self.boot_observation.lock();
        if current.epoch == epoch && current.mutations == 0 {
            current.sample
        } else {
            None
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn has_unowned_boot_observation(&self) -> bool {
        let boot = self.boot_observation.lock();
        boot.sample.is_some() && matches!(*self.runtime.load().mode, RunningMode::NotRunning)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn begin_boot_observation(
        &self,
        epoch: u64,
        observation: Option<super::boot_observation::BootCoreObservation>,
    ) -> BootObservationAdmission {
        let mut current = self.boot_observation.lock();
        if current.epoch != epoch
            || current.mutations != 0
            || current.sample.is_some()
            || !matches!(*self.runtime.load().mode, RunningMode::NotRunning)
        {
            return BootObservationAdmission::Suppressed;
        }
        let Some(sample) = observation else {
            return BootObservationAdmission::Absent;
        };
        current.sample = Some(sample);
        drop(current);
        self.announce();
        BootObservationAdmission::Published
    }

    #[cfg(all(target_os = "linux", test))]
    fn update_boot_observation(
        &self,
        epoch: u64,
        expected: super::boot_observation::BootCoreObservation,
        phase: super::boot_observation::BootCorePhase,
    ) {
        self.publish_boot_observation_update(
            epoch,
            super::boot_observation::BootCoreObservation {
                phase,
                tun_verified: false,
                scoped_off_offer: None,
                ..expected
            },
        );
    }

    #[cfg(target_os = "linux")]
    pub(super) fn publish_boot_observation_update(
        &self,
        epoch: u64,
        update: super::boot_observation::BootCoreObservation,
    ) {
        let mut current = self.boot_observation.lock();
        if current.epoch == epoch
            && current.mutations == 0
            && let Some(sample) = current.sample.as_mut().filter(|sample| sample.same_lease(update))
            && *sample != update
        {
            *sample = update;
            drop(current);
            self.announce();
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn clear_boot_tun_verification(
        &self,
        epoch: u64,
        expected: super::boot_observation::BootCoreObservation,
    ) {
        if let Some(sample) = self
            .boot_observation(epoch)
            .filter(|sample| sample.same_lease(expected) && (sample.tun_verified || sample.scoped_off_offer.is_some()))
        {
            self.publish_boot_observation_update(
                epoch,
                super::boot_observation::BootCoreObservation {
                    tun_verified: false,
                    scoped_off_offer: None,
                    ..sample
                },
            );
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn retire_boot_observation_after_scoped_off(
        &self,
        epoch: u64,
        expected: super::boot_observation::BootCoreObservation,
    ) {
        let changed = {
            let mut slot = self.boot_observation.lock();
            if slot.epoch == epoch
                && slot.mutations == 0
                && slot.sample.is_some_and(|current| current.same_lease(expected))
            {
                slot.sample = None;
                slot.epoch = slot.epoch.wrapping_add(1);
                true
            } else {
                false
            }
        };
        if changed {
            self.announce();
        }
    }

    /// The last known Run State, without waiting and without probing.
    /// It reports when a privileged operation may make the snapshot stale.
    pub fn state(&self) -> RunState {
        let service = self.service.lock().service.clone();
        self.snapshot(service)
    }

    /// Returns one snapshot taken after any operation visible in that snapshot has settled.
    pub async fn settled(&self) -> RunState {
        loop {
            let notified = self.operation_done.notified();
            tokio::pin!(notified);
            // Register before reading; `notify_waiters` leaves no permit for late waiters.
            notified.as_mut().enable();

            let state = self.state();
            if !state.op_in_flight {
                return state;
            }
            notified.await;
        }
    }

    /// Records readable replies; transport failures preserve the last confirmed health.
    pub async fn probe(&self) -> Result<RunState> {
        let reply = self
            .env
            .probe_service_version()
            .await
            .context("service readiness probe failed")?;
        self.record_reply(&reply)
    }

    /// Retries transport failures but stops at the first readable reply, including a rejection.
    pub async fn await_ready(&self, attempts: usize, interval: Duration) -> Result<RunState, ReadyWaitError> {
        use crate::utils::retry::{RetryError, RetryPolicy, retry};
        let attempts = std::num::NonZeroUsize::new(attempts).ok_or_else(|| {
            ReadyWaitError::Unreachable(anyhow::anyhow!(
                "service readiness wait was configured with no attempts"
            ))
        })?;
        retry(RetryPolicy::fixed(attempts, interval), |_| async {
            match self.env.probe_service_version().await {
                Ok(reply) => self
                    .record_reply(&reply)
                    .map_err(|error| RetryError::Stop(ReadyWaitError::Rejected(error))),
                Err(error) => Err(RetryError::Retry(ReadyWaitError::Unreachable(error))),
            }
        })
        .await
    }

    fn record_reply(&self, reply: &ServiceVersionReply) -> Result<RunState> {
        match classify_service_version_reply(reply) {
            ServiceVersionCheck::Ready => {
                self.observe(ServiceHealth::Ready);
                Ok(self.state())
            }
            ServiceVersionCheck::CoreUnavailable(error) => {
                self.observe(ServiceHealth::Unavailable(error.clone()));
                bail!(error)
            }
            ServiceVersionCheck::NeedsReinstall(error) => {
                self.observe(ServiceHealth::VersionMismatch);
                bail!(error)
            }
        }
    }

    /// Detects health from platform evidence and then live IPC; unknown evidence is not absence.
    pub async fn detect_service_health(&self) -> ServiceHealth {
        if !self.env.supports_service() {
            return ServiceHealth::Unavailable(super::service::PRIVILEGED_SERVICE_UNAVAILABLE.to_owned());
        }

        let has_marker = match self.env.trusted_install_evidence().await {
            Ok(exists) => exists,
            Err(error) => {
                logging!(
                    warn,
                    Type::Service,
                    "failed to inspect trusted service evidence: {error:#}"
                );
                return ServiceHealth::Unavailable(format!("service detection failed: {error:#}"));
            }
        };

        if !has_marker {
            return classify_service_health(CurrentServiceProbe::Missing, false, "");
        }

        match self.env.probe_service_version().await {
            Ok(reply) => match classify_service_version_reply(&reply) {
                ServiceVersionCheck::CoreUnavailable(reason) => ServiceHealth::Unavailable(reason),
                _ => classify_service_health(probe_outcome(&reply), has_marker, ""),
            },
            Err(error) => {
                logging!(warn, Type::Service, "current service IPC is unavailable: {error:#}");
                classify_service_health(
                    CurrentServiceProbe::Unavailable,
                    has_marker,
                    &format!("service detection failed: {error:#}"),
                )
            }
        }
    }

    /// Records detected health unless a newer observation arrived during I/O.
    pub async fn observe_current_health(&self) -> ServiceHealth {
        let reservation = self.reserve_health_observation();
        let health = self.detect_service_health().await;
        self.commit_reserved_observation(health, reservation)
    }

    fn reserve_health_observation(&self) -> u64 {
        self.service.lock().next_observation()
    }

    /// Commits only the latest reserved observation.
    fn commit_reserved_observation(&self, health: ServiceHealth, reservation: u64) -> ServiceHealth {
        let mut state = self.service.lock();
        if state.observation != reservation {
            let newer = state.service.health.clone();
            drop(state);
            logging!(
                debug,
                Type::Service,
                "discarding a stale service reading of {health:?}; {newer:?} arrived while it ran"
            );
            return newer;
        }
        if state.service.health == health && state.service.pending.is_none() && !state.service.sidecar_allowed {
            return health;
        }
        state.service.observe(health.clone());
        state.generation = state.generation.wrapping_add(1);
        drop(state);
        self.announce();
        health
    }

    pub fn observe(&self, health: ServiceHealth) {
        let mut state = self.service.lock();
        if state.service.health == health && state.service.pending.is_none() && !state.service.sidecar_allowed {
            // Reassertion is invisible but must invalidate an older health probe.
            state.next_observation();
            return;
        }
        state.service.observe(health);
        state.bump();
        drop(state);
        self.announce();
    }

    /// Records an action and returns the Sidecar allowance it displaced for possible rollback.
    pub fn request_action(&self, action: PendingAction) -> bool {
        let mut state = self.service.lock();
        let displaced = state.service.sidecar_allowed;
        if state.service.pending == Some(action) && !displaced {
            // Reassertion must prevent an older probe from retiring the request.
            state.next_observation();
            return displaced;
        }
        state.service.request(action);
        state.bump();
        drop(state);
        self.announce();
        displaced
    }

    /// Accepts Sidecar when it is the predetermined outcome rather than a fallback.
    pub fn accept_sidecar(&self) {
        let mut state = self.service.lock();
        if state.service.sidecar_allowed && state.service.pending.is_none() {
            // Reassertion must prevent an older probe from clearing the allowance.
            state.next_observation();
            return;
        }
        state.service.allow_sidecar();
        state.bump();
        drop(state);
        self.announce();
    }

    /// Atomically restores an allowance unless Sidecar is already allowed or the Service is ready.
    pub fn restore_sidecar_allowance(&self) -> bool {
        let mut state = self.service.lock();
        if state.service.sidecar_allowed {
            // Reassertion must prevent an older probe from clearing the allowance.
            state.next_observation();
            return false;
        }
        if matches!(state.service.health, ServiceHealth::Ready) {
            // Cached Ready health does not invalidate an in-flight probe.
            return false;
        }
        state.service.allow_sidecar();
        state.bump();
        drop(state);
        self.announce();
        true
    }

    /// Revokes a failed Sidecar allowance without changing Service health.
    pub fn withdraw_sidecar_allowance(&self) -> bool {
        let mut state = self.service.lock();
        if !state.service.sidecar_allowed {
            return false;
        }
        state.service.sidecar_allowed = false;
        state.bump();
        drop(state);
        self.announce();
        true
    }

    /// Accepts Sidecar only while the Service is unusable and no conflicting operation is active.
    pub fn allow_sidecar_for_session(&self) -> Result<()> {
        let mut state = self.service.lock();
        if self.operation_running.load(Ordering::Acquire) {
            bail!("service operation already running");
        }
        let permitted = match (state.service.pending, state.service.sidecar_allowed) {
            (Some(PendingAction::Install), _) => true,
            (Some(_), _) | (None, true) => false,
            (None, false) => matches!(
                state.service.health,
                ServiceHealth::NotInstalled | ServiceHealth::VersionMismatch | ServiceHealth::Unavailable(_)
            ),
        };
        if !permitted {
            bail!("sidecar cannot be allowed from service state {:?}", state.service);
        }
        state.service.allow_sidecar();
        state.bump();
        drop(state);
        self.announce();
        Ok(())
    }

    #[cfg(target_os = "windows")]
    pub fn allow_sidecar_after_service_refusal(&self, reason: String) -> Result<()> {
        let mut state = self.service.lock();
        if self.operation_running.load(Ordering::Acquire) || state.service.pending.is_some() {
            bail!("cannot fall back while a service operation is pending");
        }
        // Publish the refusal and allowance together so it never asks the UI for a repair.
        state.service.health = ServiceHealth::Unavailable(reason);
        state.service.allow_sidecar();
        state.bump();
        drop(state);
        self.announce();
        Ok(())
    }

    /// Requests installation only for a confirmed absent Service.
    pub fn require_install_for_session(&self) -> Result<()> {
        let mut state = self.service.lock();
        if self.operation_running.load(Ordering::Acquire) {
            bail!("service operation already running");
        }
        if state.service.pending.is_none()
            && !state.service.sidecar_allowed
            && state.service.health == ServiceHealth::NotInstalled
        {
            state.service.request(PendingAction::Install);
            state.bump();
        } else if state.service.pending == Some(PendingAction::Install) {
            // Reassertion must prevent an older probe from clearing the install request.
            state.next_observation();
        }
        drop(state);
        self.announce();
        Ok(())
    }

    /// Runs an operation, recording uninstall success or re-probing after failure.
    pub async fn perform(&self, action: PendingAction) -> Result<()> {
        let outcome = self.env.run_privileged(action);
        match &outcome {
            Ok(()) if matches!(action, PendingAction::Uninstall) => self.observe(ServiceHealth::NotInstalled),
            Ok(()) => {}
            Err(error) => {
                let health = self.observe_current_health().await;
                logging!(
                    warn,
                    Type::Service,
                    "privileged service action {action:?} did not complete ({error:#}); service is {health:?}"
                );
            }
        }
        outcome
    }

    /// The Running Mode, shared so hot callers such as the tray do not allocate.
    pub fn mode_arc(&self) -> Arc<RunningMode> {
        Arc::clone(&self.runtime.load().mode)
    }

    #[cfg(test)]
    pub fn core_started(&self, mode: RunningMode) {
        self.core_started_with_readiness(mode, None);
    }

    pub fn core_started_with_readiness(&self, mode: RunningMode, generation: Option<u64>) {
        self.enter_mode(mode, generation.filter(|_| mode != RunningMode::NotRunning));
    }

    pub fn core_stopped(&self) {
        self.enter_mode(RunningMode::NotRunning, None);
    }

    /// Revoke only the matching published transport, never a newer session.
    pub fn revoke_core_connection(&self, generation: u64) {
        let previous = self.runtime.rcu(|state| {
            if state.ready_generation == Some(generation) {
                Arc::new(RuntimeConnection {
                    mode: Arc::clone(&state.mode),
                    ready_generation: None,
                })
            } else {
                Arc::clone(state)
            }
        });
        if previous.ready_generation == Some(generation) {
            self.announce();
        }
    }

    /// Closes PAC during a start or handover without changing the last running mode.
    /// Every call must be paired with [`Self::core_start_settled`].
    pub fn core_starting(&self) {
        self.env.set_pac_available(false);
    }

    /// Idempotently re-derives PAC availability after a start attempt settles.
    pub fn core_start_settled(&self) {
        let running = !matches!(*self.runtime.load().mode, RunningMode::NotRunning);
        self.env.set_pac_available(running);
    }

    /// Moves to `mode`, closing PAC before the transition and reopening it only afterward.
    fn enter_mode(&self, mode: RunningMode, ready_generation: Option<u64>) {
        let running = !matches!(mode, RunningMode::NotRunning);
        if !running {
            self.env.set_pac_available(false);
        }
        {
            // Boot observations and owned runtime publication must not cross.
            // In particular an in-flight status reply cannot republish after a start/stop.
            let mut boot = self.boot_observation.lock();
            if running || !matches!(*self.runtime.load().mode, RunningMode::NotRunning) {
                boot.epoch = boot.epoch.wrapping_add(1);
                boot.sample = None;
            }
            self.runtime.store(Arc::new(RuntimeConnection {
                mode: Arc::new(mode),
                ready_generation,
            }));
            drop(boot);
        }
        if running {
            self.env.set_pac_available(true);
        }
        self.announce();
    }

    /// Claim the privileged-operation slot, releasing it when the guard drops.
    ///
    /// Only one privileged operation may be in flight; [`Self::settled`] waits on this.
    pub fn begin_operation(&self) -> Result<OperationGuard<'_, E>> {
        let mut state = self.service.lock();
        if self.operation_running.swap(true, Ordering::AcqRel) {
            bail!("service operation already running");
        }
        state.bump();
        drop(state);
        self.announce();
        Ok(OperationGuard { store: self })
    }

    #[cfg(test)]
    pub fn operation_in_flight(&self) -> bool {
        self.operation_running.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub const fn env(&self) -> &E {
        &self.env
    }

    #[cfg(test)]
    pub fn generation_count(&self) -> u64 {
        self.service.lock().generation
    }

    /// Publishes after dropping the state lock so observers may safely read it back.
    fn announce(&self) {
        self.env.publish(&self.state());
    }

    fn snapshot(&self, service: StoredService) -> RunState {
        let (runtime, boot_sample) = {
            let boot = self.boot_observation.lock();
            (self.runtime.load(), boot.sample)
        };
        RunState {
            health: service.health,
            pending: service.pending,
            sidecar_allowed: service.sidecar_allowed,
            mode: *runtime.mode,
            core_connection_generation: runtime.ready_generation,
            boot_core_phase: boot_sample.map(|sample| sample.phase),
            service_tun_observed: boot_sample.is_some_and(|sample| sample.tun_verified),
            scoped_offline_tun_offer: boot_sample
                .filter(|sample| sample.phase == super::boot_observation::BootCorePhase::Recovering)
                .and_then(|sample| sample.scoped_off_offer),
            is_admin: self.env.is_elevated(),
            op_in_flight: self.operation_running.load(Ordering::Acquire),
        }
    }
}

/// Releases the privileged-operation slot and wakes everything waiting in [`RunStateStore::settled`].
#[derive(Debug)]
pub struct OperationGuard<'a, E: RunStateEnv> {
    store: &'a RunStateStore<E>,
}

impl<E: RunStateEnv> Drop for OperationGuard<'_, E> {
    fn drop(&mut self) {
        self.store.operation_running.store(false, Ordering::Release);
        self.store.operation_done.notify_waiters();
        self.store.announce();
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, reason = "tests assert by panicking")]
mod tests {
    use super::*;
    use env::FakeEnv;

    fn with_env(env: FakeEnv) -> RunStateStore<FakeEnv> {
        RunStateStore::new(env)
    }

    fn ready_reply() -> ServiceVersionReply {
        ServiceVersionReply {
            core: Some(clash_verge_service_ipc::CoreAvailability::Ready),
            code: 0,
            message: "ok".to_owned(),
            protocol: Some(clash_verge_service_ipc::ProtocolInfo::current()),
        }
    }

    #[tokio::test]
    async fn a_reading_nothing_overtook_is_recorded() {
        let store = with_env(FakeEnv::service_ready(FakeEnv::new()));

        let health = store.observe_current_health().await;

        assert_eq!(health, ServiceHealth::Ready);
        assert_eq!(store.state().health, ServiceHealth::Ready);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn borrowed_service_boot_status_never_confers_readiness_or_pac() {
        use super::super::boot_observation::{BootCoreObservation, BootCorePhase};

        let store = RunStateStore::new(FakeEnv::service_ready(FakeEnv::new()));
        store.observe(ServiceHealth::Ready);
        let sample = BootCoreObservation {
            generation: 4,
            desired_generation: 6,
            phase: BootCorePhase::Recovering,
            tun_verified: false,
            scoped_off_offer: None,
        };
        let epoch = store.boot_observation_epoch().expect("idle observation");
        assert_eq!(
            store.begin_boot_observation(epoch, Some(sample)),
            BootObservationAdmission::Published
        );
        assert_eq!(store.state().to_view().boot_core_phase, Some(BootCorePhase::Recovering));
        assert_eq!(store.state().mode, RunningMode::NotRunning);
        assert!(!store.state().tun_is_app_active(true));
        assert!(store.state().core_connection_generation.is_none());
        assert_ne!(store.env().pac_available(), Some(true));
        store.update_boot_observation(
            epoch,
            BootCoreObservation {
                desired_generation: 7,
                ..sample
            },
            BootCorePhase::RecoveredUnmanaged,
        );
        assert_eq!(store.state().boot_core_phase, Some(BootCorePhase::Recovering));
        store.update_boot_observation(epoch, sample, BootCorePhase::RecoveredUnmanaged);
        assert_eq!(store.state().boot_core_phase, Some(BootCorePhase::RecoveredUnmanaged));
        assert!(!store.state().tun_is_app_active(true));
        assert!(!store.state().tun_is_visible_in_tray(true));
        store.publish_boot_observation_update(
            epoch,
            BootCoreObservation {
                phase: BootCorePhase::RecoveredUnmanaged,
                tun_verified: true,
                scoped_off_offer: None,
                ..sample
            },
        );
        let viewed = store.state();
        assert!(viewed.tun_is_visible_in_tray(true));
        assert_eq!(viewed.to_view().service_tun_observed, Some(true));
        assert!(!viewed.tun_is_app_active(true));
        assert!(viewed.core_connection_generation.is_none());
        assert_ne!(store.env().pac_available(), Some(true));
        store.clear_boot_tun_verification(epoch, sample);
        assert!(!store.state().tun_is_visible_in_tray(true));
        assert_eq!(store.state().to_view().service_tun_observed, None);

        store.core_started_with_readiness(RunningMode::Service, Some(9));
        // These replies belong to reads issued before this owned lifecycle.
        store.update_boot_observation(epoch, sample, BootCorePhase::Unavailable);
        assert_eq!(
            store.begin_boot_observation(epoch, Some(sample)),
            BootObservationAdmission::Suppressed
        );
        assert!(store.state().boot_core_phase.is_none());
        assert!(store.state().tun_is_app_active(true));

        store.core_stopped();
        assert_eq!(
            store.begin_boot_observation(epoch, Some(sample)),
            BootObservationAdmission::Suppressed
        );
        let fresh = store.boot_observation_epoch().expect("idle after owned stop");
        assert_eq!(
            store.begin_boot_observation(fresh, Some(sample)),
            BootObservationAdmission::Published
        );
        store.update_boot_observation(epoch, sample, BootCorePhase::Unavailable);
        assert_eq!(store.state().boot_core_phase, Some(BootCorePhase::Recovering));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owned_restart_readiness_invalidates_tray_without_changing_tun_preference() {
        let store = RunStateStore::new(FakeEnv::service_ready(FakeEnv::new()));
        assert_eq!(store.state().tray_icon_stamp(), (None, false));
        store.observe(ServiceHealth::Ready);
        assert_eq!(store.state().tray_icon_stamp(), (None, false));

        store.core_started_with_readiness(RunningMode::Service, None);
        assert_eq!(store.state().tray_icon_stamp(), (None, false));
        store.core_started_with_readiness(RunningMode::Service, Some(9));
        assert_eq!(store.state().tray_icon_stamp(), (Some(9), true));
        store.core_started_with_readiness(RunningMode::Service, Some(10));
        assert_eq!(store.state().tray_icon_stamp(), (Some(10), true));
        store.revoke_core_connection(10);
        assert_eq!(store.state().tray_icon_stamp(), (None, false));
        assert!(
            store
                .env()
                .published()
                .iter()
                .any(|state| state.tray_icon_stamp() == (Some(10), true))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn boot_status_delayed_across_start_admission_or_unowned_explicit_stop_cannot_auto_start() {
        use super::super::boot_observation::{BootCoreObservation, BootCorePhase};

        let store = RunStateStore::new(FakeEnv::new());
        let sample = BootCoreObservation {
            generation: 4,
            desired_generation: 6,
            phase: BootCorePhase::Recovering,
            tun_verified: false,
            scoped_off_offer: None,
        };
        let pre_start = store.boot_observation_epoch().expect("idle before Start");
        {
            let _start = store.begin_boot_observation_mutation(false).expect("start admission");
            assert!(
                store.boot_observation_epoch().is_none(),
                "no read admitted during Start"
            );
            assert_eq!(
                store.begin_boot_observation(pre_start, Some(sample)),
                BootObservationAdmission::Suppressed
            );
            assert_eq!(
                store.begin_boot_observation(pre_start, None),
                BootObservationAdmission::Suppressed
            );
        }
        let pre_stop = store.boot_observation_epoch().expect("idle before Stop");
        assert_eq!(
            store.begin_boot_observation(pre_stop, None),
            BootObservationAdmission::Absent
        );
        assert_eq!(
            store.begin_boot_observation(pre_stop, Some(sample)),
            BootObservationAdmission::Published
        );
        assert!(
            store.begin_boot_observation_mutation(false).is_none(),
            "legacy Start preserves a live observer"
        );
        let stop_epoch = {
            let stop = store
                .begin_boot_observation_mutation(true)
                .expect("explicit Stop admission");
            assert!(store.has_unowned_boot_observation());
            assert!(store.boot_observation(stop.epoch()).is_none());
            assert!(store.boot_observation_epoch().is_none());
            stop.epoch()
        };
        assert_eq!(store.state().mode, RunningMode::NotRunning);
        assert_eq!(store.boot_observation(stop_epoch), Some(sample));
        assert_eq!(
            store.begin_boot_observation(pre_stop, None),
            BootObservationAdmission::Suppressed
        );
        assert_eq!(
            store.begin_boot_observation(pre_stop, Some(sample)),
            BootObservationAdmission::Suppressed
        );
        assert!(
            store.boot_observation_epoch().is_none(),
            "the app still observes the daemon's core"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_explicit_restart_keeps_observed_lease_until_owned_core_is_published() {
        use super::super::boot_observation::{BootCoreObservation, BootCorePhase};

        let store = RunStateStore::new(FakeEnv::new());
        let sample = BootCoreObservation {
            generation: 8,
            desired_generation: 2,
            phase: BootCorePhase::Recovering,
            tun_verified: false,
            scoped_off_offer: None,
        };
        let epoch = store.boot_observation_epoch().expect("idle before observation");
        assert_eq!(
            store.begin_boot_observation(epoch, Some(sample)),
            BootObservationAdmission::Published
        );
        let explicit = store
            .begin_boot_observation_mutation(true)
            .expect("explicit Restart admission");
        let restart_epoch = explicit.epoch();
        assert!(store.has_unowned_boot_observation());
        assert!(store.boot_observation(restart_epoch).is_none());
        store.core_stopped(); // A local rollback cannot stop a daemon-owned core.
        drop(explicit);
        assert_eq!(store.boot_observation(restart_epoch), Some(sample));
        store.update_boot_observation(epoch, sample, BootCorePhase::Unavailable);
        assert_eq!(store.state().boot_core_phase, Some(BootCorePhase::Recovering));
        store.core_started_with_readiness(RunningMode::Service, Some(9));
        assert!(!store.has_unowned_boot_observation());
        assert!(store.state().boot_core_phase.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn boot_resume_once_after_out_of_order_drop_and_cancelled_mutation() {
        use super::super::boot_observation::{BootCoreObservation, BootCorePhase};
        use std::task::{Context, Poll, Waker};

        let store = RunStateStore::new(FakeEnv::new());
        let sample = BootCoreObservation {
            generation: 7,
            desired_generation: 4,
            phase: BootCorePhase::Recovering,
            tun_verified: false,
            scoped_off_offer: None,
        };
        let idle = store.boot_observation_epoch().expect("idle observation");
        assert_eq!(
            store.begin_boot_observation(idle, Some(sample)),
            BootObservationAdmission::Published
        );

        let older = store.begin_boot_observation_mutation(true).expect("older action");
        let newer = store.begin_boot_observation_mutation(true).expect("newer action");
        let newer_epoch = newer.epoch();
        drop(newer);
        assert!(store.env().resumed_boot_epochs().is_empty());
        assert!(store.boot_observation(newer_epoch).is_none());
        drop(older);
        assert_eq!(store.env().resumed_boot_epochs(), [newer_epoch]);
        assert_eq!(store.boot_observation(newer_epoch), Some(sample));

        let mut cancelled = Box::pin(async {
            let _guard = store.begin_boot_observation_mutation(true).expect("in-flight action");
            std::future::pending::<()>().await;
        });
        assert_eq!(
            cancelled.as_mut().poll(&mut Context::from_waker(Waker::noop())),
            Poll::Pending
        );
        assert_eq!(store.env().resumed_boot_epochs(), [newer_epoch]);
        drop(cancelled);
        let resumed = store.env().resumed_boot_epochs();
        assert_eq!(resumed.len(), 2);
        assert_ne!(resumed[0], resumed[1]);
        assert_eq!(store.boot_observation(resumed[1]), Some(sample));

        let owned = store.begin_boot_observation_mutation(true).expect("successful action");
        store.core_started_with_readiness(RunningMode::Service, Some(12));
        drop(owned);
        assert_eq!(store.env().resumed_boot_epochs(), resumed);
    }

    #[test]
    fn connection_generation_is_revoked_without_retiring_a_later_core() {
        let store = RunStateStore::new(FakeEnv::default());
        assert_eq!(store.state().to_view().core_connection_generation, None);
        store.core_started_with_readiness(RunningMode::Service, Some(1));
        assert_eq!(store.state().to_view().core_connection_generation.as_deref(), Some("1"));
        store.core_started_with_readiness(RunningMode::Service, Some(3));
        store.revoke_core_connection(1);
        assert_eq!(store.state().to_view().core_connection_generation.as_deref(), Some("3"));
        store.revoke_core_connection(3);
        assert_eq!(store.state().to_view().core_connection_generation, None);
        store.core_started_with_readiness(RunningMode::Sidecar, Some(5));
        assert_eq!(store.state().to_view().core_connection_generation.as_deref(), Some("5"));
        store.core_stopped();
        assert_eq!(store.state().to_view().core_connection_generation, None);
    }

    #[test]
    fn a_reading_overtaken_by_a_changed_observation_is_discarded() {
        // A slower earlier probe must not overwrite a newer Ready observation.
        let store = with_env(FakeEnv::new());
        let reservation = store.reserve_health_observation();
        store.observe(ServiceHealth::Ready);

        let recorded = store.commit_reserved_observation(ServiceHealth::NotInstalled, reservation);

        assert_eq!(recorded, ServiceHealth::Ready, "the newer observation is reported back");
        assert_eq!(store.state().health, ServiceHealth::Ready, "and it is what stands");
    }

    #[test]
    fn a_reading_overtaken_by_an_unchanged_observation_is_also_discarded() {
        // Even an unchanged "still Ready" observation must invalidate an older probe.
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);
        let reservation = store.reserve_health_observation();
        let generation = store.generation_count();

        store.observe(ServiceHealth::Ready);
        assert_eq!(store.generation_count(), generation, "nothing visible changed");

        let recorded = store.commit_reserved_observation(ServiceHealth::NotInstalled, reservation);

        assert_eq!(recorded, ServiceHealth::Ready);
        assert_eq!(store.state().health, ServiceHealth::Ready);
    }

    #[test]
    fn a_reading_overtaken_by_an_already_satisfied_sidecar_restore_is_discarded() {
        // Reasserting an existing allowance must stop an older probe from clearing it.
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::VersionMismatch);
        store.accept_sidecar();
        let reservation = store.reserve_health_observation();

        assert!(!store.restore_sidecar_allowance(), "the allowance is already there");

        store.commit_reserved_observation(ServiceHealth::VersionMismatch, reservation);

        assert!(store.state().sidecar_allowed, "the confirmed allowance survives");
        assert!(!store.state().service_needs_attention());
    }

    #[test]
    fn re_requesting_the_same_action_changes_nothing_visible_but_still_orders() {
        // The same request leaves `generation` unchanged but must invalidate an older probe.
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::NotInstalled);
        store.require_install_for_session().expect("absent service");
        let generation = store.generation_count();
        let reservation = store.reserve_health_observation();

        assert!(
            !store.request_action(PendingAction::Install),
            "no Sidecar allowance was displaced"
        );
        assert_eq!(store.generation_count(), generation, "nothing visible changed");

        store.commit_reserved_observation(ServiceHealth::NotInstalled, reservation);

        assert_eq!(store.state().pending, Some(PendingAction::Install));
    }

    #[test]
    fn a_reading_overtaken_by_an_already_pending_install_is_discarded() {
        // Requiring an existing install request must stop an older probe from clearing it.
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::NotInstalled);
        store.require_install_for_session().expect("absent service");
        let reservation = store.reserve_health_observation();

        store.require_install_for_session().expect("already requested");

        store.commit_reserved_observation(ServiceHealth::NotInstalled, reservation);

        assert_eq!(store.state().pending, Some(PendingAction::Install));
        assert!(store.state().service_needs_attention());
    }

    #[test]
    fn a_later_reading_supersedes_one_that_is_still_running() {
        // The last probe started wins regardless of completion order.
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);
        let first = store.reserve_health_observation();
        let second = store.reserve_health_observation();

        assert_eq!(
            store.commit_reserved_observation(ServiceHealth::NotInstalled, first),
            ServiceHealth::Ready,
            "the earlier reading is already superseded"
        );
        assert_eq!(
            store.commit_reserved_observation(ServiceHealth::VersionMismatch, second),
            ServiceHealth::VersionMismatch
        );
        assert_eq!(store.state().health, ServiceHealth::VersionMismatch);
    }

    #[test]
    fn withdrawing_a_sidecar_allowance_says_nothing_about_the_service() {
        // A failed Sidecar startup must not change Service health.
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::NotInstalled);
        store.accept_sidecar();

        assert!(store.withdraw_sidecar_allowance());

        assert!(!store.state().sidecar_allowed);
        assert_eq!(store.state().health, ServiceHealth::NotInstalled, "health is untouched");
        assert!(
            !store.state().service_needs_attention(),
            "an absent Service still asks nothing"
        );
    }

    #[test]
    fn withdrawing_an_allowance_that_was_never_granted_changes_nothing() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::NotInstalled);
        let generation = store.generation_count();

        assert!(!store.withdraw_sidecar_allowance());

        assert_eq!(store.generation_count(), generation);
    }

    #[test]
    fn a_fresh_store_knows_nothing() {
        let store = with_env(FakeEnv::new());
        let state = store.state();

        assert_eq!(state.health, ServiceHealth::Unknown);
        assert_eq!(state.pending, None);
        assert!(!state.sidecar_allowed);
        assert_eq!(state.mode, RunningMode::NotRunning);
        assert!(!state.is_admin);
        assert!(!state.op_in_flight);
        assert!(!state.service_usable());
    }

    #[test]
    fn elevation_comes_from_the_environment() {
        assert!(with_env(FakeEnv::new().elevated()).state().is_admin);
        assert!(!with_env(FakeEnv::new()).state().is_admin);
    }

    #[test]
    fn repeated_identical_observations_do_not_bump_the_generation() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);
        let generation = store.generation_count();

        store.observe(ServiceHealth::Ready);

        assert_eq!(store.generation_count(), generation);
    }

    #[test]
    fn observing_clears_a_pending_request() {
        let store = with_env(FakeEnv::new());
        store.request_action(PendingAction::Install);
        store.observe(ServiceHealth::Ready);

        let state = store.state();
        assert_eq!(state.pending, None);
        assert!(state.service_usable());
    }

    #[test]
    fn an_in_flight_operation_makes_a_ready_service_unusable() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);
        assert!(store.state().service_usable());

        let guard = store.begin_operation().expect("slot should be free");
        assert!(store.state().service_ready());
        assert!(!store.state().service_usable());

        drop(guard);
        assert!(store.state().service_usable());
    }

    #[test]
    fn only_one_privileged_operation_runs_at_a_time() {
        let store = with_env(FakeEnv::new());
        let guard = store.begin_operation().expect("slot should be free");

        assert!(store.begin_operation().is_err());

        drop(guard);
        assert!(store.begin_operation().is_ok());
    }

    #[test]
    fn sidecar_may_be_allowed_when_the_service_is_absent_or_broken() {
        for health in [
            ServiceHealth::NotInstalled,
            ServiceHealth::VersionMismatch,
            ServiceHealth::Unavailable("boom".to_owned()),
        ] {
            let store = with_env(FakeEnv::new());
            store.observe(health.clone());

            store
                .allow_sidecar_for_session()
                .unwrap_or_else(|error| panic!("{health:?} should permit sidecar: {error}"));
            assert!(store.state().sidecar_allowed);
        }
    }

    #[test]
    fn sidecar_may_be_allowed_after_an_install_was_requested() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::NotInstalled);
        store.require_install_for_session().expect("install may be required");
        assert_eq!(store.state().pending, Some(PendingAction::Install));

        store.allow_sidecar_for_session().expect("install may be abandoned");

        let state = store.state();
        assert!(state.sidecar_allowed);
        assert_eq!(state.pending, None);
    }

    #[test]
    fn sidecar_is_refused_when_the_service_is_usable_or_unknown() {
        for health in [ServiceHealth::Unknown, ServiceHealth::Ready] {
            let store = with_env(FakeEnv::new());
            store.observe(health.clone());

            assert!(
                store.allow_sidecar_for_session().is_err(),
                "{health:?} should refuse sidecar"
            );
        }
    }

    #[test]
    fn sidecar_is_refused_during_a_privileged_operation() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::NotInstalled);
        let _guard = store.begin_operation().expect("slot should be free");

        assert!(store.allow_sidecar_for_session().is_err());
    }

    #[test]
    fn requiring_an_install_only_applies_to_an_absent_service() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::NotInstalled);
        store.require_install_for_session().expect("absent service");
        assert_eq!(store.state().pending, Some(PendingAction::Install));

        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);
        store.require_install_for_session().expect("no-op, not an error");
        assert_eq!(store.state().pending, None);
    }

    #[test]
    fn requiring_an_install_is_refused_during_a_privileged_operation() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::NotInstalled);
        let _guard = store.begin_operation().expect("slot should be free");

        assert!(store.require_install_for_session().is_err());
    }

    #[tokio::test]
    async fn settled_waits_for_an_operation_to_finish() {
        let store = Arc::new(with_env(FakeEnv::new()));
        store.observe(ServiceHealth::NotInstalled);
        let guard = store.begin_operation().expect("slot should be free");

        let waiter = {
            let store = Arc::clone(&store);
            tokio::spawn(async move { store.settled().await })
        };

        // The waiter cannot have finished while the operation is in flight.
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());

        store.observe(ServiceHealth::Ready);
        drop(guard);

        let settled = waiter.await.expect("waiter should not panic");
        assert!(settled.service_usable());
        assert!(!settled.op_in_flight);
    }

    // Multi-threaded on purpose, so operations really do start and finish underneath the reader.
    // This is a guard, not a reproducer: the window it protects against was narrow enough that
    // reverting the fix did not fail this test in six runs. What makes the invariant hold is
    // that `settled` reads the slot once, inside the snapshot it returns; this fails if someone
    // reintroduces a separate check before it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_settled_snapshot_never_describes_an_operation_in_flight() {
        let store = Arc::new(with_env(FakeEnv::new()));
        store.observe(ServiceHealth::Ready);

        for _ in 0..64 {
            let claimer = {
                let store = Arc::clone(&store);
                tokio::spawn(async move {
                    let guard = store.begin_operation();
                    tokio::task::yield_now().await;
                    drop(guard);
                })
            };

            let settled = store.settled().await;
            assert!(!settled.op_in_flight, "a settled snapshot describes a settled state");

            claimer.await.expect("the claimer should not panic");
        }
    }

    #[tokio::test]
    async fn probing_a_ready_service_records_it() {
        let store = with_env(FakeEnv::new().service_ready());

        let state = store.probe().await.expect("a ready service should probe cleanly");

        assert!(state.service_usable());
        assert_eq!(store.state().health, ServiceHealth::Ready);
    }

    #[tokio::test]
    async fn probing_an_incompatible_service_records_a_version_mismatch() {
        let store = with_env(FakeEnv::new().service_version_mismatch());

        let error = store.probe().await.expect_err("an incompatible service should fail");

        assert!(
            error.to_string().contains("protocol mismatch"),
            "error should explain the mismatch: {error}"
        );
        assert_eq!(store.state().health, ServiceHealth::VersionMismatch);
    }

    #[tokio::test]
    async fn awaiting_readiness_retries_a_silent_service_then_accepts_its_reply() {
        let store = with_env(FakeEnv::new().replying(vec![Err("ipc path not ready".to_owned()), Ok(ready_reply())]));

        let state = store
            .await_ready(2, Duration::ZERO)
            .await
            .expect("the second attempt should succeed");

        assert!(state.service_usable());
        assert_eq!(store.env.probe_count(), 2, "the first attempt should have been retried");
    }

    #[tokio::test]
    async fn awaiting_readiness_gives_up_after_the_last_attempt() {
        let store = with_env(FakeEnv::new().service_unreachable());
        store.observe(ServiceHealth::Ready);

        let error = store
            .await_ready(3, Duration::ZERO)
            .await
            .expect_err("a silent service should never become ready");

        assert!(matches!(error, ReadyWaitError::Unreachable(_)));
        assert_eq!(store.env.probe_count(), 3, "every attempt should have been used");
        assert_eq!(
            store.state().health,
            ServiceHealth::Ready,
            "silence is the caller's to interpret, not an observation"
        );
    }

    #[tokio::test]
    async fn awaiting_readiness_stops_at_the_first_readable_reply() {
        // Retrying an incompatible version would only delay telling the user to reinstall.
        let store = with_env(FakeEnv::new().service_version_mismatch());

        let error = store
            .await_ready(20, Duration::ZERO)
            .await
            .expect_err("an incompatible service is not ready");

        assert!(matches!(error, ReadyWaitError::Rejected(_)));
        assert_eq!(store.env.probe_count(), 1, "a readable reply ends the wait");
        assert_eq!(store.state().health, ServiceHealth::VersionMismatch);
    }

    #[tokio::test]
    async fn awaiting_readiness_with_no_attempts_is_unreachable_not_ready() {
        let store = with_env(FakeEnv::new().service_ready());

        let error = store
            .await_ready(0, Duration::ZERO)
            .await
            .expect_err("no attempts cannot confirm anything");

        assert!(matches!(error, ReadyWaitError::Unreachable(_)));
        assert_eq!(store.env.probe_count(), 0);
    }

    #[tokio::test]
    async fn a_transport_failure_does_not_overwrite_confirmed_health() {
        // A Service that is restarting must not be downgraded to "unavailable" on one
        // missed probe — the last confirmed observation stands until we hear otherwise.
        let store = with_env(FakeEnv::new().service_unreachable());
        store.observe(ServiceHealth::Ready);

        let error = store.probe().await.expect_err("an unreachable service should fail");

        assert!(
            error.to_string().contains("service readiness probe failed"),
            "error should name the failed probe: {error}"
        );
        assert_eq!(store.state().health, ServiceHealth::Ready);
    }

    #[tokio::test]
    async fn detection_without_platform_evidence_is_not_installed() {
        let store = with_env(FakeEnv::new().with_evidence(false));

        assert_eq!(store.detect_service_health().await, ServiceHealth::NotInstalled);
    }

    #[tokio::test]
    async fn detection_skips_the_probe_when_there_is_no_evidence() {
        let env = FakeEnv::new().with_evidence(false);
        let store = with_env(env);

        store.detect_service_health().await;

        assert_eq!(store.env.probe_count(), 0, "no evidence means nothing to probe");
    }

    #[tokio::test]
    async fn detection_reports_a_registered_but_unreachable_service_as_unavailable() {
        let store = with_env(FakeEnv::new().service_unreachable());

        let health = store.detect_service_health().await;

        assert!(
            matches!(health, ServiceHealth::Unavailable(_)),
            "registered but silent is unavailable, not absent: {health:?}"
        );
    }

    #[tokio::test]
    async fn detection_treats_an_uninspectable_registry_as_unavailable() {
        let store = with_env(FakeEnv::new().evidence_unavailable());

        let health = store.detect_service_health().await;

        assert!(
            matches!(health, ServiceHealth::Unavailable(_)),
            "an uninspectable registry must not be reported as absent: {health:?}"
        );
    }

    #[tokio::test]
    async fn detection_reports_a_healthy_service_as_ready() {
        let store = with_env(FakeEnv::new().service_ready());

        assert_eq!(store.detect_service_health().await, ServiceHealth::Ready);
    }

    #[test]
    fn running_mode_round_trips() {
        let store = with_env(FakeEnv::new());
        assert_eq!(*store.mode_arc(), RunningMode::NotRunning);

        store.core_started(RunningMode::Service);

        assert_eq!(*store.mode_arc(), RunningMode::Service);
        assert_eq!(store.state().mode, RunningMode::Service);
    }

    #[test]
    fn starting_the_core_opens_pac_and_mirrors_the_mode() {
        for mode in [RunningMode::Service, RunningMode::Sidecar] {
            let store = with_env(FakeEnv::new());

            store.core_started(mode);

            assert_eq!(store.env.pac_available(), Some(true), "{mode} should open PAC");
            assert_eq!(store.env.published_modes(), vec![mode]);
        }
    }

    #[test]
    fn stopping_the_core_closes_pac_and_mirrors_the_mode() {
        let store = with_env(FakeEnv::new());
        store.core_started(RunningMode::Sidecar);

        store.core_stopped();

        assert_eq!(store.state().mode, RunningMode::NotRunning);
        assert_eq!(store.env.pac_available(), Some(false));
        assert_eq!(
            store.env.published_modes(),
            vec![RunningMode::Sidecar, RunningMode::NotRunning]
        );
    }

    #[test]
    fn a_start_attempt_closes_pac_without_disturbing_the_mode() {
        // A handover must not hand out a PAC script for a proxy port between owners, but the
        // Core we are replacing is still the one that is running.
        let store = with_env(FakeEnv::new());
        store.core_started(RunningMode::Sidecar);

        store.core_starting();

        assert_eq!(store.env.pac_available(), Some(false));
        assert_eq!(store.state().mode, RunningMode::Sidecar);
        assert_eq!(
            store.env.published_modes(),
            vec![RunningMode::Sidecar],
            "a start attempt is not a mode change"
        );
    }

    #[test]
    fn an_abandoned_start_attempt_reopens_pac_for_the_core_that_kept_running() {
        // The regression this pins: a proxy-port candidate rejected before anything was
        // stopped. `core_starting` closed PAC, the Running Mode never moved, and so nothing
        // would ever re-derive PAC — the Core kept serving while its PAC endpoint stayed shut.
        for mode in [RunningMode::Service, RunningMode::Sidecar] {
            let store = with_env(FakeEnv::new());
            store.core_started(mode);
            store.core_starting();
            assert_eq!(store.env.pac_available(), Some(false));

            store.core_start_settled();

            assert_eq!(store.env.pac_available(), Some(true), "{mode} kept serving");
            assert_eq!(store.state().mode, mode, "an abandoned start is not a mode change");
        }
    }

    #[test]
    fn a_settled_start_leaves_pac_shut_when_no_core_is_running() {
        let store = with_env(FakeEnv::new());
        store.core_starting();

        store.core_start_settled();

        assert_eq!(store.env.pac_available(), Some(false));
    }

    #[test]
    fn settling_a_start_is_idempotent_and_never_contradicts_the_mode() {
        // Callers pair this with `core_starting` via a guard that runs on every path, so it
        // also runs after a start that already opened PAC itself.
        let store = with_env(FakeEnv::new());
        store.core_starting();
        store.core_started(RunningMode::Service);

        store.core_start_settled();
        store.core_start_settled();

        assert_eq!(store.env.pac_available(), Some(true));
    }

    #[test]
    fn pac_availability_can_never_disagree_with_the_running_mode() {
        let store = with_env(FakeEnv::new());

        for mode in [
            RunningMode::Sidecar,
            RunningMode::NotRunning,
            RunningMode::Service,
            RunningMode::NotRunning,
        ] {
            store.core_started(mode);

            let running = !matches!(mode, RunningMode::NotRunning);
            assert_eq!(store.env.pac_available(), Some(running), "mode {mode}");
            assert_eq!(store.state().mode, mode);
        }
    }

    #[test]
    fn every_change_is_published_not_just_mode_changes() {
        // The frontend is pushed to rather than polling, so a health change it would otherwise
        // wait up to a poll interval to notice has to be announced too.
        let store = with_env(FakeEnv::new());

        store.observe(ServiceHealth::NotInstalled);
        store.require_install_for_session().expect("absent service");
        store.core_started(RunningMode::Sidecar);

        let published = store.env.published();
        assert_eq!(published.len(), 3, "each change announces exactly once");
        assert_eq!(published[0].health, ServiceHealth::NotInstalled);
        assert_eq!(published[1].pending, Some(PendingAction::Install));
        assert_eq!(published[2].mode, RunningMode::Sidecar);
    }

    #[test]
    fn a_no_op_change_announces_nothing() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);
        let published = store.env.published().len();

        store.observe(ServiceHealth::Ready);

        assert_eq!(store.env.published().len(), published);
    }

    #[test]
    fn starting_and_finishing_an_operation_are_both_published() {
        // op_in_flight is part of the snapshot, so the frontend must learn when it clears.
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);
        let baseline = store.env.published().len();

        let guard = store.begin_operation().expect("slot should be free");
        drop(guard);

        let published = store.env.published();
        assert_eq!(published.len(), baseline + 2);
        assert!(published[baseline].op_in_flight, "the claim is announced");
        assert!(!published[baseline + 1].op_in_flight, "so is the release");
    }

    #[test]
    fn service_health_survives_the_core_stopping() {
        // Stopping the Core says nothing about whether the Service is installed.
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);
        store.core_started(RunningMode::Service);

        store.core_stopped();

        assert_eq!(store.state().health, ServiceHealth::Ready);
    }

    #[test]
    fn tun_is_capable_when_elevated_even_with_no_service() {
        let store = with_env(FakeEnv::new().elevated());
        store.observe(ServiceHealth::NotInstalled);

        assert!(store.state().tun_capable());
    }

    #[test]
    fn tun_is_capable_via_a_ready_service_without_elevation() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);

        assert!(store.state().tun_capable());
    }

    #[test]
    fn tun_is_not_capable_mid_operation_without_elevation() {
        let store = with_env(FakeEnv::new());
        store.observe(ServiceHealth::Ready);
        let _guard = store.begin_operation().expect("slot should be free");

        assert!(!store.state().tun_capable());
    }
}
