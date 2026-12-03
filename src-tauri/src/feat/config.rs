use crate::config::{Config, IVerge};
use anyhow::Result;
use clash_verge_draft::SharedDraft;
use serde_yaml_ng::Mapping;
use tokio::sync::MutexGuard;

pub async fn patch_clash(patch: &Mapping) -> Result<()> {
    if patch.contains_key(crate::config::ALLOW_LAN_POLICY_KEY) {
        anyhow::bail!("the Allow LAN migration marker is internal");
    }
    if let Some(value) = patch.get("allow-lan")
        && !value.is_bool()
        && !value.is_null()
    {
        anyhow::bail!("allow-lan must be a boolean (legacy null resets to Off)");
    }
    let config_write = Config::try_lock_config_write()?;
    super::executor::apply(
        &config_write,
        super::executor::Patch::Clash(patch),
        super::effects::clash_effects(patch),
    )
    .await
}

/// Apply a patch, then reconcile TUN when its setting changes.
///
/// TUN patches do not always produce a Run State transition, so reconciliation is explicit.
pub async fn patch_verge(patch: &IVerge, not_save_file: bool) -> Result<()> {
    apply_verge_patch(patch, not_save_file).await?;
    if patch.enable_tun_mode.is_some() {
        super::reconcile_tun_availability().await;
    }
    Ok(())
}

/// An opaque UI hint does not grant write authority; the service verifies it.
#[cfg(target_os = "linux")]
pub(crate) async fn patch_scoped_offline_tun_off(patch: &IVerge, expected_offer: &str) -> Result<()> {
    {
        let _config_write = Config::lock_config_write().await;
        let only_tun_off = IVerge {
            enable_tun_mode: Some(false),
            ..IVerge::default()
        };
        anyhow::ensure!(
            serde_json::to_value(patch)? == serde_json::to_value(only_tun_off)?,
            "Offline TUN OFF must be applied on its own"
        );
        crate::core::boot_observation::disable_qualified_pending_tun(expected_offer).await?;
        Config::disable_tun_and_persist().await.map_err(|error| {
            anyhow::anyhow!("TUN is OFF in the service, but the local preference has not saved: {error:#}")
        })?;
    }
    super::reconcile_tun_availability().await;
    Ok(())
}

/// Apply a patch without post-update reconciliation.
pub(super) async fn apply_verge_patch(patch: &IVerge, not_save_file: bool) -> Result<()> {
    let config_write = Config::lock_config_write().await;
    apply_verge_patch_locked(&config_write, patch, not_save_file).await
}

/// Apply a patch with the shared configuration write lock already held.
/// Callers must pass the guard returned by [`Config::lock_config_write`].
pub(super) async fn apply_verge_patch_locked(
    _config_write: &MutexGuard<'_, ()>,
    patch: &IVerge,
    not_save_file: bool,
) -> Result<()> {
    validate_verge_patch_capabilities(patch, Config::trusted_tun_service_ready())?;
    super::executor::apply(
        _config_write,
        super::executor::Patch::Verge {
            patch,
            persist: !not_save_file,
        },
        super::effects::verge_effects(patch),
    )
    .await
}

fn validate_verge_patch_capabilities(patch: &IVerge, trusted_service_ready: bool) -> Result<()> {
    #[cfg(target_os = "linux")]
    if patch.verge_tproxy_enabled == Some(true) {
        anyhow::bail!("Managed TProxy is not supported by MeowZ Verge Reg");
    }
    if patch.enable_tun_mode == Some(true) && !trusted_service_ready {
        anyhow::bail!("TUN requires the trusted Meow Verge service to be ready");
    }
    Ok(())
}

pub async fn fetch_verge_config() -> Result<SharedDraft<IVerge>> {
    let draft = Config::verge().await;
    let data = draft.data_arc();
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::{IVerge, validate_verge_patch_capabilities};

    #[cfg(target_os = "linux")]
    #[test]
    fn generic_verge_patch_rejects_only_enabling_managed_tproxy() -> anyhow::Result<()> {
        for flag in [None, Some(false)] {
            validate_verge_patch_capabilities(
                &IVerge {
                    verge_tproxy_enabled: flag,
                    ..IVerge::default()
                },
                false,
            )?;
        }
        let error = validate_verge_patch_capabilities(
            &IVerge {
                verge_tproxy_enabled: Some(true),
                ..IVerge::default()
            },
            true,
        )
        .err()
        .ok_or_else(|| anyhow::anyhow!("the unsupported enable request was accepted"))?;
        assert!(error.to_string().contains("Managed TProxy"));
        Ok(())
    }
    #[test]
    fn actual_verge_patch_gate_requires_ready_service_only_when_enabling_tun() {
        let mut patch = IVerge {
            enable_tun_mode: Some(true),
            ..IVerge::default()
        };
        assert!(validate_verge_patch_capabilities(&patch, false).is_err());
        assert!(validate_verge_patch_capabilities(&patch, true).is_ok());
        #[cfg(any(target_os = "linux", windows))]
        assert_eq!(
            super::super::effects::verge_effects(&patch)
                .before_commit
                .into_iter()
                .next(),
            Some(super::super::effects::Effect::RestartCore),
            "pick Ready Service before applying a draft to the previous runtime owner"
        );
        patch.enable_tun_mode = Some(false);
        assert!(validate_verge_patch_capabilities(&patch, false).is_ok());
    }
}
