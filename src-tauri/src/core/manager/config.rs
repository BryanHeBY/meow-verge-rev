use super::{CoreManager, PROFILE_SELECTIONS_PENDING_COMMIT, RunningMode};
use crate::core::notify::NoticeStatus;
use crate::core::service::StageRequest;
use crate::{
    config::{Config, IProfiles, MixedPort, profiles::save_profiles, runtime::IRuntime},
    constants::timing,
    core::{
        handle,
        validate::{CoreConfigValidator, ValidationOutcome, ValidationSkipReason},
    },
    utils::dirs,
};
use anyhow::{Result, anyhow};
use clash_verge_draft::DraftTransaction;
use clash_verge_logging::{Type, logging};
use clash_verge_service_ipc::StageRuntimeOutcome;
use serde_yaml_ng::{Mapping, Value};
use std::{
    collections::HashSet,
    mem::DropGuard,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tauri_plugin_mihomo::Error as ControllerError;
use tristr::alias::String;

/// A staging result separated from the policy that acts on it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StageAttempt {
    Unsupported,
    /// Restarting would present the same rejected bundle.
    RefusedTheBundle(String),
    /// A new service session may resolve this refusal.
    RefusedForAnotherReason(String),
    /// The service may have staged the bundle without delivering its reply.
    Unanswered(String),
    Answered(StageRuntimeOutcome),
}

#[derive(Debug, PartialEq, Eq)]
enum ConfigApplication {
    ReloadFrom(String),
    ReplaceCore,
    Fail(String),
}

pub(crate) struct ConfigUpdateGuard<'a>(&'a CoreManager);

impl Drop for ConfigUpdateGuard<'_> {
    fn drop(&mut self) {
        self.0.finish_config_update();
    }
}

/// Avoids replacing a working core only when the service staged successfully or rejected the
/// bundle itself; session-level failures may be repaired by replacement.
fn plan_config_application(attempt: &StageAttempt) -> ConfigApplication {
    match attempt {
        StageAttempt::Answered(StageRuntimeOutcome::Staged { config_path }) => {
            ConfigApplication::ReloadFrom(config_path.into())
        }
        StageAttempt::Answered(StageRuntimeOutcome::RestartRequired { reason }) => {
            logging!(
                info,
                Type::Core,
                "Service declined to stage the runtime ({reason:?}); replacing the core instead"
            );
            ConfigApplication::ReplaceCore
        }
        StageAttempt::RefusedTheBundle(message) => ConfigApplication::Fail(message.clone()),
        StageAttempt::RefusedForAnotherReason(message) => {
            logging!(
                warn,
                Type::Core,
                "Service refused to stage the runtime ({message}); replacing the core instead"
            );
            ConfigApplication::ReplaceCore
        }
        StageAttempt::Unanswered(error) => {
            logging!(
                warn,
                Type::Core,
                "Failed to stage the service runtime, replacing the core instead: {error}"
            );
            ConfigApplication::ReplaceCore
        }
        StageAttempt::Unsupported => ConfigApplication::ReplaceCore,
    }
}

async fn ask_to_stage(path: &std::path::Path) -> StageAttempt {
    match crate::core::service::stage_runtime_by_service(path).await {
        Ok(StageRequest::Answered(outcome)) => StageAttempt::Answered(outcome),
        Ok(StageRequest::Refused { code, message }) => {
            let message = message.into();
            if StageRequest::is_about_the_bundle(code) {
                StageAttempt::RefusedTheBundle(message)
            } else {
                StageAttempt::RefusedForAnotherReason(message)
            }
        }
        Err(err) => StageAttempt::Unanswered(format!("{err:#}").into()),
    }
}

/// Confirms one silent request because the service may commit before its reply is lost.
/// Re-staging an already committed bundle is idempotent and bounded by `confirm_within`.
#[tracing::instrument(skip_all, level = "debug", fields(confirm_within = ?confirm_within, asks = 1))]
async fn stage_with_confirmation<Ask, Fut>(confirm_within: Duration, ask: Ask) -> StageAttempt
where
    Ask: Fn() -> Fut,
    Fut: std::future::Future<Output = StageAttempt>,
{
    let first = match ask().await {
        StageAttempt::Unanswered(first) => first,
        answered => return answered,
    };
    logging!(
        warn,
        Type::Core,
        "Staging did not answer ({first}); asking once more before replacing the core"
    );
    tracing::Span::current().record("asks", 2);
    match tokio::time::timeout(confirm_within, ask()).await {
        Ok(StageAttempt::Unanswered(again)) => {
            StageAttempt::Unanswered(format!("{first}; asked again: {again}").into())
        }
        Ok(answered) => answered,
        Err(_) => StageAttempt::Unanswered(format!("{first}; the second ask did not answer either").into()),
    }
}

// Ordinary proxy inbounds are startup-only in the pinned kernel. A successful
// controller reload can echo new YAML without replacing the old sockets.
fn lan_binding_requires_restart(old: Option<&Mapping>, new: Option<&Mapping>) -> bool {
    fn exposed_address(config: Option<&Mapping>) -> (bool, Option<&Value>) {
        let enabled = config.and_then(|map| map.get("allow-lan")).and_then(Value::as_bool) == Some(true);
        (
            enabled,
            config.filter(|_| enabled).and_then(|map| map.get("bind-address")),
        )
    }
    exposed_address(old) != exposed_address(new)
}

/// Recovery must not reuse the app's stored merge template or a subscription.
fn startup_fallback(port: u16) -> Result<(IRuntime, std::string::String)> {
    let mut fallback = Mapping::new();
    let port = if port == 0 {
        crate::constants::network::ports::DEFAULT_MIXED
    } else {
        port
    };
    fallback.insert("mixed-port".into(), port.into());
    fallback.insert("allow-lan".into(), false.into());
    fallback.insert("mode".into(), "rule".into());
    fallback.insert("rules".into(), Value::Sequence(vec!["MATCH,DIRECT".into()]));
    // SidecarControl supplies the authenticated localhost controller via CLI.
    let fallback = Config::sanitize_sidecar_mapping(&fallback)?;
    let yaml = Config::serialize_sidecar_mapping(&fallback)?;
    Ok((
        IRuntime {
            config: Some(fallback),
            dns_override: None,
            exists_keys: HashSet::new(),
            chain_logs: Default::default(),
        },
        yaml,
    ))
}

impl CoreManager {
    pub(crate) fn claim_config_update(
        &self,
        _config_write: &tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<ConfigUpdateGuard<'_>> {
        if !self.try_start_config_update() {
            anyhow::bail!("configuration update is already running");
        }
        Ok(ConfigUpdateGuard(self))
    }

    pub(crate) async fn update_config_in_patch(&self, _update: &ConfigUpdateGuard<'_>) -> Result<()> {
        if handle::Handle::global().is_exiting() {
            anyhow::bail!("application is exiting");
        }
        self.set_last_update(Instant::now());
        Config::generate().await?;
        let outcome = self.validate_and_apply_draft().await?;
        if outcome.is_valid() {
            Ok(())
        } else {
            Err(anyhow!("{outcome}"))
        }
    }

    pub async fn use_default_config(&self, status: NoticeStatus, message: &str) -> Result<()> {
        let (config, yaml) = startup_fallback(MixedPort::desired().await)?;
        // Do not publish a draft if persisting the same sanitized bytes fails.
        Config::write_runtime_file(&yaml).await?;
        Config::runtime().await.edit_draft(|draft| *draft = config);
        handle::Handle::notice(status, message);
        Ok(())
    }

    pub async fn update_config_forced(&self) -> Result<ValidationOutcome> {
        self.update_config_with_force(true).await
    }

    #[tracing::instrument(skip_all, level = "info", fields(force))]
    pub async fn update_config_with_force(&self, force: bool) -> Result<ValidationOutcome> {
        if handle::Handle::global().is_exiting() {
            return Ok(ValidationOutcome::Skipped {
                reason: ValidationSkipReason::Exiting,
            });
        }

        if !self.try_start_config_update() {
            logging!(debug, Type::Core, "Configuration update is already running");
            return Ok(ValidationOutcome::Busy);
        }
        let _config_update = DropGuard::new((), |()| {
            self.finish_config_update();
        });

        if !force && !self.should_update_config() {
            logging!(debug, Type::Core, "Skipping config update due to debounce");
            return Ok(ValidationOutcome::Skipped {
                reason: ValidationSkipReason::Debounced,
            });
        }

        if force {
            self.set_last_update(Instant::now());
        }

        self.perform_config_update(None).await
    }

    #[tracing::instrument(skip_all, level = "info", fields(profile = ?candidate.current, outcome = tracing::field::Empty))]
    pub(crate) async fn update_config_forced_with_profiles(
        &self,
        candidate: &IProfiles,
        rollback: &IProfiles,
    ) -> Result<std::result::Result<ConfigUpdateGuard<'_>, ValidationOutcome>> {
        if handle::Handle::global().is_exiting() {
            return Ok(Err(ValidationOutcome::Skipped {
                reason: ValidationSkipReason::Exiting,
            }));
        }
        if !self.try_start_config_update() {
            return Ok(Err(ValidationOutcome::Busy));
        }
        let guard = ConfigUpdateGuard(self);
        self.set_last_update(Instant::now());
        crate::config::profiles::supersede_selected_activation();

        let outcome = match PROFILE_SELECTIONS_PENDING_COMMIT
            .scope(true, self.perform_config_update(Some(candidate)))
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::Span::current().record("outcome", "rolled_back");
                self.restore_profile_config(rollback).await?;
                return Err(error);
            }
        };
        if !outcome.is_valid() {
            tracing::Span::current().record("outcome", "invalid");
            crate::config::profiles::restore_selected_nodes().await;
            return Ok(Err(outcome));
        }
        match save_profiles(candidate).await {
            Ok(()) => {
                tracing::Span::current().record("outcome", "committed");
                Ok(Ok(guard))
            }
            Err(error) => {
                tracing::Span::current().record("outcome", "save_rolled_back");
                self.restore_profile_config(rollback).await?;
                Err(error)
            }
        }
    }

    async fn restore_profile_config(&self, profiles: &IProfiles) -> Result<()> {
        let outcome = self.perform_config_update(Some(profiles)).await?;
        if outcome.is_valid() {
            crate::config::profiles::restore_selected_nodes().await;
            handle::Handle::refresh_clash();
            Ok(())
        } else {
            Err(anyhow!("failed to restore previous Core configuration: {outcome}"))
        }
    }

    pub async fn update_config_checked(&self) -> Result<()> {
        let outcome = self.update_config_forced().await?;
        if outcome.is_valid() {
            Ok(())
        } else {
            Err(anyhow!("{outcome}"))
        }
    }

    fn should_update_config(&self) -> bool {
        let now = Instant::now();
        let last = self.get_last_update();

        if let Some(last_time) = last
            && now.duration_since(*last_time) < timing::CONFIG_UPDATE_DEBOUNCE
        {
            return false;
        }

        self.set_last_update(now);
        true
    }

    async fn perform_config_update(&self, profiles: Option<&IProfiles>) -> Result<ValidationOutcome> {
        let runtime = Config::runtime().await;
        let transaction = DraftTransaction::begin(vec![&runtime])?;

        let generate = match profiles {
            Some(profiles) => Config::generate_with_profiles(profiles).await,
            None => Config::generate().await,
        };
        if let Err(err) = generate {
            let message: String = err.to_string().into();
            return Ok(ValidationOutcome::invalid_from_message(message));
        }

        self.validate_and_apply(transaction).await
    }

    pub(crate) async fn update_runtime_config<F>(&self, f: F) -> Result<ValidationOutcome>
    where
        F: FnOnce(&mut IRuntime),
    {
        if !self.try_start_config_update() {
            logging!(debug, Type::Core, "Configuration update is already running");
            return Ok(ValidationOutcome::Busy);
        }
        let _config_update = DropGuard::new((), |()| {
            self.finish_config_update();
        });

        let runtime = Config::runtime().await;
        let transaction = DraftTransaction::begin(vec![&runtime])?;
        runtime.edit_draft(f);
        self.validate_and_apply(transaction).await
    }

    /// Commits the applied runtime even if restoring the system proxy subsequently fails.
    async fn validate_and_apply(&self, transaction: DraftTransaction<'_>) -> Result<ValidationOutcome> {
        let runtime = Config::runtime().await;
        let original_runtime = runtime.data_arc();
        let outcome = match self.validate_and_apply_draft().await {
            Ok(outcome) => outcome,
            Err(error) => {
                transaction.rollback();
                if !Arc::ptr_eq(&original_runtime, &runtime.data_arc()) {
                    handle::Handle::refresh_clash();
                }
                return Err(error);
            }
        };
        if outcome.is_valid() {
            transaction.commit();
        }
        Ok(outcome)
    }

    async fn validate_and_apply_draft(&self) -> Result<ValidationOutcome> {
        // One serialization feeds check and run files; the core never applies unvalidated bytes.
        let apply_in_service = matches!(*self.get_running_mode(), RunningMode::Service);
        let yaml = if apply_in_service {
            Config::runtime_config_yaml().await?
        } else {
            Config::sidecar_runtime_config_yaml().await?
        };
        let outcome = CoreConfigValidator::global()
            .validate_config_outcome_with(&yaml)
            .await?;
        if !outcome.is_valid() {
            return Ok(outcome);
        }

        let runtime = Config::runtime().await;
        let previous = self.current_core_readiness_generation();
        let requires_lan_restart = !matches!(*self.get_running_mode(), RunningMode::NotRunning)
            && lan_binding_requires_restart(runtime.data_arc().config.as_ref(), runtime.latest_arc().config.as_ref());
        let run_path = Config::write_runtime_file(&yaml).await?;
        let result = self
            .apply_config(run_path, apply_in_service, requires_lan_restart)
            .await;
        self.retain_applied_runtime(&runtime, previous, &result);
        result?;
        // Under the lifecycle lock, so a stop for exit waits for this write instead of outrunning it.
        #[cfg(target_os = "macos")]
        {
            let _lifecycle = self.lifecycle_lock.lock().await;
            crate::utils::resolve::dns::sync_public_dns().await;
        }
        Ok(ValidationOutcome::Valid)
    }

    fn retain_applied_runtime(
        &self,
        runtime: &clash_verge_draft::Draft<IRuntime>,
        previous: Option<u64>,
        result: &Result<()>,
    ) {
        if result.is_ok()
            || self
                .current_core_readiness_generation()
                .is_some_and(|current| Some(current) != previous)
        {
            runtime.apply();
        }
    }

    /// Applies a generated configuration through the active core owner.
    async fn apply_config(&self, path: PathBuf, exported_for_service: bool, requires_lan_restart: bool) -> Result<()> {
        if exported_for_service {
            let _lifecycle = self.lifecycle_lock.lock().await;
            if !matches!(*self.get_running_mode(), RunningMode::Service) {
                return Err(anyhow!("core mode changed while applying service configuration"));
            }
            if Config::verge().await.latest_arc().enable_tun_mode == Some(true) && !Config::trusted_tun_service_ready()
            {
                anyhow::bail!("TUN requires the trusted Meow Verge service to be ready");
            }
            return self.apply_config_by_service(&path, requires_lan_restart).await;
        }

        if matches!(*self.get_running_mode(), RunningMode::Service) {
            anyhow::bail!("core mode changed while applying sidecar configuration");
        }
        if requires_lan_restart {
            return self.restart_core_during_config_update().await;
        }
        let path = dirs::path_to_str(&path)?;
        self.reload_or_restart(path).await
    }

    /// Applies through the service, replacing the core when in-place staging is unavailable.
    /// Caller must hold `lifecycle_lock`.
    #[tracing::instrument(skip_all, level = "info", fields(path = %path.display(), outcome = tracing::field::Empty))]
    async fn apply_config_by_service(&self, path: &std::path::Path, requires_lan_restart: bool) -> Result<()> {
        // Service-side verified Start checks the executable before stopping
        // the incumbent. Never stage + controller PUT to enable Linux TUN.
        if crate::core::service::requires_verified_tun(path).await? {
            self.start_core_by_service_with_config(path).await?;
            tracing::Span::current().record("outcome", "verified-replacement");
            return self.apply_proxy_after_start().await;
        }
        if requires_lan_restart {
            // Keep the owned service path and the existing proxy-restoration
            // sequence; do not treat a staged controller ACK as a TCP rebind.
            return self.replace_service_core_with_config(path).await;
        }
        match plan_config_application(&self.attempt_staging(path).await) {
            ConfigApplication::Fail(message) => {
                // Replacement would hand the service the same rejected bundle.
                logging!(
                    warn,
                    Type::Core,
                    "Service refused the runtime, leaving the core running: {message}"
                );
                return Err(anyhow!("{message}"));
            }
            ConfigApplication::ReloadFrom(staged) => match self.reload_config(&staged).await {
                Ok(()) => {
                    tracing::Span::current().record("outcome", "staged");
                    crate::core::service::request_runtime_provider_sync(timing::RUNTIME_PROVIDER_SYNC_DELAY);
                    return Ok(());
                }
                Err(err) => logging!(
                    warn,
                    Type::Core,
                    "Failed to reload the staged service runtime, replacing the core instead: {err}"
                ),
            },
            ConfigApplication::ReplaceCore => {}
        }

        self.replace_service_core_with_config(path).await?;
        tracing::Span::current().record("outcome", "replaced");
        Ok(())
    }

    async fn attempt_staging(&self, path: &std::path::Path) -> StageAttempt {
        if !crate::core::service::active_service_supports_runtime_staging() {
            return StageAttempt::Unsupported;
        }
        stage_with_confirmation(timing::STAGE_CONFIRM_TIMEOUT, || ask_to_stage(path)).await
    }

    /// Reload the Core from `path`, and replace the Core if it will not take it.
    #[tracing::instrument(skip_all, level = "info", fields(outcome = tracing::field::Empty))]
    async fn reload_or_restart(&self, path: &str) -> Result<()> {
        let Err(err) = self.reload_config(path).await else {
            tracing::Span::current().record("outcome", "reloaded");
            return Ok(());
        };

        logging!(
            warn,
            Type::Core,
            "Failed to apply configuration through the Meow controller; restart the core to apply it: {err}"
        );
        match self.restart_core_during_config_update().await {
            Ok(_) => {
                tracing::Span::current().record("outcome", "restarted");
                Ok(())
            }
            Err(err) => {
                logging!(error, Type::Core, "Failed to restart core: {err:#}");
                Err(err.context("failed to apply the configuration"))
            }
        }
    }

    async fn reload_config(&self, path: &str) -> Result<(), ControllerError> {
        handle::Handle::mihomo().reload_config(true, path).await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn lan_policy_restarts_on_effective_enable_disable_and_custom_address_change() -> anyhow::Result<()> {
        use super::lan_binding_requires_restart as requires_restart;
        let off = serde_yaml_ng::from_str("{allow-lan: false, bind-address: '127.0.0.1'}")?;
        let disabled_address = serde_yaml_ng::from_str("{allow-lan: false, bind-address: '*'}")?;
        let enabled = serde_yaml_ng::from_str("{allow-lan: true, bind-address: '*'}")?;
        let custom = serde_yaml_ng::from_str("{allow-lan: true, bind-address: '192.0.2.1'}")?;
        assert!(!requires_restart(None, Some(&off)));
        assert!(!requires_restart(Some(&off), Some(&disabled_address)));
        assert!(!requires_restart(Some(&enabled), Some(&enabled)));
        assert!(requires_restart(Some(&off), Some(&enabled)));
        assert!(requires_restart(Some(&enabled), Some(&off)));
        assert!(requires_restart(Some(&enabled), Some(&custom)));
        Ok(())
    }
    use super::{ConfigApplication, StageAttempt, StageRequest, plan_config_application, stage_with_confirmation};
    use clash_verge_service_ipc::{StageRejection, StageRuntimeOutcome};
    use std::{cell::Cell, time::Duration};

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_startup_fallback_round_trips_without_privileged_or_external_surfaces() -> anyhow::Result<()> {
        use crate::config::{Config, IClashTemp};
        use serde_yaml_ng::Mapping;

        assert!(IClashTemp::template().0.contains_key("tproxy-port"));
        assert!(Config::serialize_sidecar_mapping(&IClashTemp::template().0).is_err());
        let (runtime, immediate_yaml) = super::startup_fallback(17890)?;
        let draft = runtime
            .config
            .ok_or_else(|| anyhow::anyhow!("missing fallback draft"))?;
        let restarted_yaml = Config::serialize_sidecar_mapping(&draft)?;
        assert_eq!(immediate_yaml, restarted_yaml);
        let persisted: Mapping = serde_yaml_ng::from_str(&immediate_yaml)?;
        assert_eq!(persisted, draft);
        assert_eq!(persisted.len(), 4);
        assert_eq!(persisted["mixed-port"].as_u64(), Some(17890));
        assert_eq!(persisted["allow-lan"].as_bool(), Some(false));
        assert_eq!(persisted["mode"].as_str(), Some("rule"));
        assert_eq!(persisted["rules"][0].as_str(), Some("MATCH,DIRECT"));
        assert!(runtime.dns_override.is_none());

        for selected in [0, IClashTemp::template().get_mixed_port()] {
            let (_, yaml) = super::startup_fallback(selected)?;
            let fallback: Mapping = serde_yaml_ng::from_str(&yaml)?;
            assert_eq!(fallback["mixed-port"].as_u64(), Some(7890));
            assert_eq!(fallback.len(), 4);
        }
        let (_, yaml) = super::startup_fallback(7897)?;
        let explicit: Mapping = serde_yaml_ng::from_str(&yaml)?;
        assert_eq!(explicit["mixed-port"].as_u64(), Some(7897));
        Ok(())
    }

    #[test]
    fn a_ready_replacement_keeps_the_applied_runtime_when_proxy_restore_fails() -> anyhow::Result<()> {
        use crate::{config::runtime::IRuntime, core::CoreManager};
        use clash_verge_draft::{Draft, DraftTransaction};

        for replaced in [false, true] {
            let manager = CoreManager::default();
            manager.mark_core_ready();
            let previous = manager.current_core_readiness_generation();
            let runtime = Draft::new(IRuntime::default());
            let transaction = DraftTransaction::begin(vec![&runtime])?;
            runtime.edit_draft(|draft| {
                draft.exists_keys.insert("replacement".into());
            });
            if replaced {
                manager.mark_core_ready();
            }
            let result = Err(anyhow::anyhow!("system proxy restore failed"));
            manager.retain_applied_runtime(&runtime, previous, &result);
            transaction.rollback();
            assert_eq!(runtime.data_arc().exists_keys.contains("replacement"), replaced);
        }
        Ok(())
    }

    const CONFIRM_WITHIN: Duration = Duration::from_secs(5);

    fn staged() -> StageAttempt {
        StageAttempt::Answered(StageRuntimeOutcome::Staged {
            config_path: "/service/runtime.generation-1/config.yaml".to_owned(),
        })
    }

    /// Exhaustively maps every service rejection into the policy under test.
    fn declined(reason: StageRejection) -> StageAttempt {
        match &reason {
            StageRejection::CoreNotRunning
            | StageRejection::CorePathChanged
            | StageRejection::RuntimeUnwritable { .. }
            | StageRejection::CoreRestarted
            | StageRejection::VerifiedCoreRequiresReplacement => {}
        }
        StageAttempt::Answered(StageRuntimeOutcome::RestartRequired { reason })
    }

    #[test]
    fn a_service_that_declined_makes_the_core_be_replaced() {
        for reason in [
            StageRejection::CoreNotRunning,
            StageRejection::CorePathChanged,
            StageRejection::RuntimeUnwritable {
                detail: "held open".to_owned(),
            },
            // A watchdog restart mid-staging can leave a generation that no manifest describes.
            StageRejection::CoreRestarted,
        ] {
            assert_eq!(
                plan_config_application(&declined(reason.clone())),
                ConfigApplication::ReplaceCore,
                "declining is an outcome, not an error: {reason:?} must fall back, not fail"
            );
        }
    }

    #[test]
    fn a_service_too_old_to_stage_makes_the_core_be_replaced() {
        assert_eq!(
            plan_config_application(&StageAttempt::Unsupported),
            ConfigApplication::ReplaceCore,
            "an installed service without staging must keep working, not demand a reinstall"
        );
    }

    #[test]
    fn a_refusal_about_the_bundle_leaves_the_core_alone() {
        // Keep the working core when replacement would present the same rejected bundle.
        assert_eq!(
            plan_config_application(&StageAttempt::RefusedTheBundle("runtime asset is unavailable".into())),
            ConfigApplication::Fail("runtime asset is unavailable".into())
        );
    }

    #[test]
    fn a_refusal_about_anything_else_still_replaces_the_core() {
        // A new session can repair stale ownership and clear the inherited system proxy.
        assert_eq!(
            plan_config_application(&StageAttempt::RefusedForAnotherReason("owner session is stale".into())),
            ConfigApplication::ReplaceCore
        );
    }

    #[test]
    fn only_bundle_codes_count_as_a_refusal_of_the_bundle() {
        use clash_verge_service_ipc::ServiceErrorCode;

        assert!(StageRequest::is_about_the_bundle(
            ServiceErrorCode::InvalidRuntimeAsset as u16
        ));
        assert!(StageRequest::is_about_the_bundle(
            ServiceErrorCode::InvalidInstallLocation as u16
        ));
        for other in [
            ServiceErrorCode::StaleOwnerSession,
            ServiceErrorCode::UnauthorizedOwner,
            ServiceErrorCode::ProtocolMismatch,
            ServiceErrorCode::NotActive,
        ] {
            assert!(
                !StageRequest::is_about_the_bundle(other as u16),
                "{other:?} says nothing about the bundle, so starting must still be tried"
            );
        }
    }

    #[tokio::test]
    async fn an_answer_is_taken_at_its_word_and_not_asked_for_twice() {
        // Do not pay for a confirmation after a conclusive answer.
        for answer in [
            staged(),
            StageAttempt::Answered(StageRuntimeOutcome::RestartRequired {
                reason: StageRejection::CoreNotRunning,
            }),
            StageAttempt::RefusedTheBundle("runtime asset is unavailable".into()),
            StageAttempt::RefusedForAnotherReason("owner session is stale".into()),
        ] {
            let asks = Cell::new(0);
            let outcome = stage_with_confirmation(CONFIRM_WITHIN, || {
                asks.set(asks.get() + 1);
                std::future::ready(answer.clone())
            })
            .await;

            assert_eq!(outcome, answer);
            assert_eq!(asks.get(), 1, "{answer:?} was answered, so asking again buys nothing");
        }
    }

    #[tokio::test]
    async fn silence_is_resolved_by_asking_again_rather_than_assumed() {
        // Confirm a committed generation whose first reply was lost.
        let asks = Cell::new(0);
        let outcome = stage_with_confirmation(CONFIRM_WITHIN, || {
            asks.set(asks.get() + 1);
            std::future::ready(match asks.get() {
                1 => StageAttempt::Unanswered("connection reset".into()),
                _ => staged(),
            })
        })
        .await;

        assert_eq!(
            outcome,
            staged(),
            "the second answer must decide, not the first silence"
        );
        assert_eq!(asks.get(), 2);
        assert_eq!(
            plan_config_application(&outcome),
            ConfigApplication::ReloadFrom("/service/runtime.generation-1/config.yaml".into()),
            "resolving the silence is only worth doing if it changes what happens next"
        );
    }

    #[tokio::test]
    async fn a_second_silence_still_replaces_the_core() {
        let asks = Cell::new(0);
        let outcome = stage_with_confirmation(CONFIRM_WITHIN, || {
            asks.set(asks.get() + 1);
            std::future::ready(StageAttempt::Unanswered("connection reset".into()))
        })
        .await;

        assert_eq!(asks.get(), 2, "asking a third time would just be a retry loop");
        assert_eq!(plan_config_application(&outcome), ConfigApplication::ReplaceCore);
        assert!(
            matches!(&outcome, StageAttempt::Unanswered(detail)
                if detail.contains("connection reset") && detail.contains("asked again")),
            "two silences must stay unanswered and record that both were tried, got {outcome:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_ask_that_keeps_working_is_not_waited_out() {
        // Do not wait indefinitely for a service still copying assets.
        let asks = Cell::new(0);
        let started = tokio::time::Instant::now();
        let outcome = stage_with_confirmation(CONFIRM_WITHIN, || async {
            asks.set(asks.get() + 1);
            match asks.get() {
                1 => StageAttempt::Unanswered("deadline has elapsed".into()),
                _ => std::future::pending().await,
            }
        })
        .await;

        assert_eq!(plan_config_application(&outcome), ConfigApplication::ReplaceCore);
        assert_eq!(
            started.elapsed(),
            CONFIRM_WITHIN,
            "the caller must be released at the deadline, not at the service's convenience"
        );
    }
}
