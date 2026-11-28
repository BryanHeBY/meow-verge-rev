use crate::config::{Config, IVerge};
use anyhow::Result;
use clash_verge_draft::SharedDraft;
use serde_yaml_ng::Mapping;
use tokio::sync::MutexGuard;

pub async fn patch_clash(patch: &Mapping) -> Result<()> {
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
    validate_verge_patch_capabilities(patch)?;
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

fn validate_verge_patch_capabilities(patch: &IVerge) -> Result<()> {
    if patch.verge_tproxy_enabled == Some(true) {
        anyhow::bail!("Managed TProxy requires a privileged service, which Meow Verge Rev does not include");
    }
    if patch.enable_tun_mode == Some(true) && !crate::core::service::privileged_service_supported() {
        anyhow::bail!(crate::core::service::PRIVILEGED_SERVICE_UNAVAILABLE);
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

    #[test]
    fn generic_verge_patch_rejects_only_enabling_managed_tproxy() -> anyhow::Result<()> {
        for flag in [None, Some(false)] {
            validate_verge_patch_capabilities(&IVerge {
                verge_tproxy_enabled: flag,
                ..IVerge::default()
            })?;
        }
        let error = validate_verge_patch_capabilities(&IVerge {
            verge_tproxy_enabled: Some(true),
            ..IVerge::default()
        })
        .err()
        .ok_or_else(|| anyhow::anyhow!("the unsupported enable request was accepted"))?;
        assert!(error.to_string().contains("Managed TProxy"));
        Ok(())
    }
}
