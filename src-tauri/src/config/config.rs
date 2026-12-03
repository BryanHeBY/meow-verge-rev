use super::{IClashTemp, IProfiles, IVerge, MixedPort, mihomo_yaml};
use crate::core::notify::NoticeStatus;
use crate::{
    config::{
        prfitem::{build_merge_profile, build_script_profile},
        profiles::{append_to_profile_index, load_profiles, save_profiles},
        runtime::IRuntime,
    },
    constants::{files, timing},
    core::{
        CoreManager,
        handle::{self, Handle},
        listener::MIXED_PORT_KEY,
        tray,
        validate::CoreConfigValidator,
    },
    enhance,
    process::AsyncHandler,
    utils::{dirs, help},
};
use anyhow::{Result, anyhow};
use backon::{ExponentialBuilder, Retryable as _};
use clash_verge_draft::Draft;
use clash_verge_logging::{Type, logging, logging_error};
use clash_verge_runtime_bundle::resolve_provider_path_conflicts;
use serde_yaml_ng::{Mapping, Value};
use std::{collections::HashSet, path::PathBuf};
use tokio::sync::{Mutex, MutexGuard, OnceCell};
use tokio::time::sleep;
use tristr::alias::String;

pub(crate) struct Config {
    clash_config: Draft<IClashTemp>,
    verge_config: Draft<IVerge>,
    profiles_config: Draft<IProfiles>,
    runtime_config: Draft<IRuntime>,
}

static CONFIG_WRITE_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RuntimeExport {
    Sidecar,
    TrustedServiceTun,
}

type RuntimeYamlCache = Option<((u64, RuntimeExport), std::sync::Arc<std::string::String>)>;
static RUNTIME_YAML_CACHE: parking_lot::Mutex<RuntimeYamlCache> = parking_lot::Mutex::new(None);

const TUN_SERVICE_REQUIRED: &str = "TUN requires the trusted Meow Verge service to be ready";

fn runtime_export(gui_tun: bool, service_ready: bool, sidecar: bool) -> Result<RuntimeExport> {
    if !gui_tun {
        return Ok(RuntimeExport::Sidecar);
    }
    if service_ready && !sidecar {
        return Ok(RuntimeExport::TrustedServiceTun);
    }
    anyhow::bail!(TUN_SERVICE_REQUIRED);
}

/// The GUI owns the authenticated loopback controller. Imported profiles and
/// overrides cannot open another control transport or request privileged TUN.
fn meow_sidecar_config(config: &Mapping) -> Result<Mapping> {
    meow_runtime_mapping(config, RuntimeExport::Sidecar)
}

fn meow_runtime_mapping(config: &Mapping, export: RuntimeExport) -> Result<Mapping> {
    let mut result = config.clone();
    for key in [
        "external-controller",
        "external-controller-unix",
        "external-controller-pipe",
        "external-controller-tls",
        "external-controller-cors",
        "external-controller-routing-mark",
        "external-ui",
        "external-ui-url",
        "external-ui-name",
        "secret",
    ] {
        result.remove(key);
    }
    if result
        .get("tun")
        .and_then(Value::as_mapping)
        .and_then(|tun| tun.get("enable"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        if export != RuntimeExport::TrustedServiceTun {
            anyhow::bail!(TUN_SERVICE_REQUIRED);
        }
    } else {
        if export == RuntimeExport::TrustedServiceTun {
            anyhow::bail!("Trusted TUN setting was not present in the generated configuration");
        }
        result.remove("tun");
    }
    if let Some(listeners) = result.get("listeners").and_then(Value::as_sequence) {
        for listener in listeners {
            match listener.get("type").and_then(Value::as_str) {
                Some(kind) if kind.eq_ignore_ascii_case("tun") => {
                    anyhow::bail!("Named TUN listeners are not supported by the MeowZ Verge Reg sidecar");
                }
                Some(kind) if kind.eq_ignore_ascii_case("tproxy") => {
                    anyhow::bail!("Named TProxy listeners are not supported by the MeowZ Verge Reg sidecar");
                }
                _ => {}
            }
        }
    }
    if result
        .get("tproxy-port")
        .is_some_and(|port| !port.is_null() && port.as_u64() != Some(0) && port.as_str() != Some("0"))
    {
        anyhow::bail!("Managed TProxy is not supported by MeowZ Verge Reg");
    }
    Ok(result)
}

fn runtime_yaml_from_cache(
    config: &Mapping,
    gui_tun: bool,
    service_ready: bool,
    sidecar: bool,
    cache: &parking_lot::Mutex<RuntimeYamlCache>,
) -> Result<std::sync::Arc<std::string::String>> {
    // Recompute authority even when the merged mapping is identical to the
    // previous export: successful service bytes are not permission.
    let export = runtime_export(gui_tun, service_ready, sidecar)?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(config, &mut hasher);
    let key = (std::hash::Hasher::finish(&hasher), export);
    if let Some((cached_key, cached)) = cache.lock().as_ref()
        && *cached_key == key
    {
        return Ok(std::sync::Arc::clone(cached));
    }
    let yaml = std::sync::Arc::new(mihomo_yaml::serialize(&meow_runtime_mapping(config, export)?)?);
    *cache.lock() = Some((key, std::sync::Arc::clone(&yaml)));
    Ok(yaml)
}

impl Config {
    async fn global() -> &'static Self {
        static CONFIG: OnceCell<Config> = OnceCell::const_new();
        CONFIG
            .get_or_init(|| async {
                Self {
                    clash_config: Draft::new(IClashTemp::new().await),
                    verge_config: Draft::new(IVerge::new().await),
                    profiles_config: Draft::new(load_profiles().await),
                    runtime_config: Draft::new(IRuntime::default()),
                }
            })
            .await
    }

    pub async fn clash() -> Draft<IClashTemp> {
        Self::global().await.clash_config.clone()
    }

    pub async fn verge() -> Draft<IVerge> {
        Self::global().await.verge_config.clone()
    }

    pub async fn profiles() -> Draft<IProfiles> {
        Self::global().await.profiles_config.clone()
    }

    pub async fn runtime() -> Draft<IRuntime> {
        Self::global().await.runtime_config.clone()
    }

    /// Serializes transactions sharing configuration draft layers.
    pub(crate) async fn lock_config_write() -> MutexGuard<'static, ()> {
        CONFIG_WRITE_LOCK.lock().await
    }

    pub(crate) fn try_lock_config_write() -> Result<MutexGuard<'static, ()>> {
        CONFIG_WRITE_LOCK
            .try_lock()
            .map_err(|_| anyhow!("configuration update is already running"))
    }

    pub async fn init_config_before_window() -> Result<()> {
        Self::ensure_default_profile_items().await?;

        let verge = Self::verge().await.latest_arc();
        clash_verge_i18n::sync_locale(verge.language.as_deref());

        Ok(())
    }

    pub(crate) async fn disable_tun_and_persist() -> Result<()> {
        let verge = Self::verge().await;
        verge.edit_draft(|draft| {
            draft.enable_tun_mode = Some(false);
        });
        verge.apply();
        verge.data_arc().save_file().await?;
        Handle::refresh_verge();
        let _ = tray::Tray::global().update_menu().await;
        Ok(())
    }

    pub async fn init_runtime_config() -> Result<()> {
        let fallback_applied = match Self::resolve_startup_mixed_port().await {
            Ok(applied) => applied,
            Err(error) => {
                Self::block_startup_core(&error);
                return Err(error);
            }
        };
        let validation_result = if fallback_applied {
            None
        } else {
            Self::generate_and_validate().await?
        };

        if let Some((msg_type, msg_content)) = validation_result {
            sleep(timing::STARTUP_ERROR_DELAY).await;
            handle::Handle::notice(msg_type, msg_content.as_str());
        }

        Self::runtime().await.apply();
        logging_error!(Type::Config, Self::sync_dns_override().await);

        Ok(())
    }

    async fn ensure_default_profile_items() -> Result<()> {
        let profiles = Self::profiles().await;
        if profiles.latest_arc().items.is_none() {
            logging!(
                warn,
                Type::Config,
                "Profile items 无法加载，跳过默认项初始化以保留现有配置文件"
            );
            return Ok(());
        }

        if profiles.latest_arc().get_item("Merge").is_err() {
            let merge_item = &mut build_merge_profile(Some("Merge".into()));
            append_to_profile_index(&profiles, merge_item).await?;
        }
        if profiles.latest_arc().get_item("Script").is_err() {
            let script_item = &mut build_script_profile(Some("Script".into()));
            append_to_profile_index(&profiles, script_item).await?;
        }
        Ok(())
    }

    async fn generate_and_validate() -> Result<Option<(NoticeStatus, String)>> {
        if let Err(err) = Self::generate().await {
            let error_msg: String = err.to_string().into();
            logging!(error, Type::Config, "生成运行时配置失败: {}", error_msg);
            CoreManager::global()
                .use_default_config(NoticeStatus::ConfigValidateBootError, &error_msg)
                .await?;
            return Ok(Some((NoticeStatus::ConfigValidateBootError, error_msg)));
        }
        logging!(debug, Type::Config, "生成运行时配置成功");

        // Keep rejected bytes out of the run file; validation uses its own check file.
        let config_result = Self::runtime_config_yaml().await;

        if let Ok(yaml) = &config_result {
            logging!(debug, Type::Config, "开始验证配置");

            match CoreConfigValidator::global().validate_config_outcome_with(yaml).await {
                Ok(outcome) if outcome.is_valid() => {
                    Self::write_runtime_file(yaml).await?;
                    logging!(debug, Type::Config, "配置验证成功");
                    Ok(None)
                }
                Ok(outcome) => {
                    let error_msg: String = outcome.to_string().into();
                    logging!(
                        warn,
                        Type::Config,
                        "[首次启动] 配置验证未通过，使用默认最小配置启动: {}",
                        error_msg
                    );
                    CoreManager::global()
                        .use_default_config(NoticeStatus::ConfigValidateBootError, &error_msg)
                        .await?;
                    Ok(Some((NoticeStatus::ConfigValidateBootError, error_msg)))
                }
                Err(err) => {
                    logging!(warn, Type::Config, "验证过程执行失败: {err:#}");
                    CoreManager::global()
                        .use_default_config(NoticeStatus::ConfigValidateProcessTerminated, "")
                        .await?;
                    Ok(Some((NoticeStatus::ConfigValidateProcessTerminated, String::new())))
                }
            }
        } else {
            let error_msg = config_result.err().map_or_default(|err| err.to_string());
            logging!(warn, Type::Config, "生成配置文件失败，使用默认配置: {error_msg}");
            CoreManager::global()
                .use_default_config(NoticeStatus::ConfigValidateError, "")
                .await?;
            Ok(Some((NoticeStatus::ConfigValidateError, String::new())))
        }
    }

    pub async fn generate_file() -> Result<PathBuf> {
        let yaml = Self::runtime_config_yaml().await?;
        Self::write_runtime_file(&yaml).await
    }

    pub(crate) fn sanitize_sidecar_mapping(config: &Mapping) -> Result<Mapping> {
        meow_sidecar_config(config)
    }

    pub(crate) fn serialize_sidecar_mapping(config: &Mapping) -> Result<std::string::String> {
        Ok(serde_yaml_ng::to_string(&Self::sanitize_sidecar_mapping(config)?)?)
    }

    pub(crate) fn trusted_tun_service_ready() -> bool {
        let state = crate::core::runstate::RUN_STATE.state();
        crate::core::service::privileged_service_supported()
            && state.service_usable()
            && state.pending.is_none()
            && !state.sidecar_allowed
    }

    pub(crate) async fn runtime_config_yaml() -> Result<std::sync::Arc<std::string::String>> {
        Self::runtime_config_yaml_for(false).await
    }

    pub(crate) async fn sidecar_runtime_config_yaml() -> Result<std::sync::Arc<std::string::String>> {
        Self::runtime_config_yaml_for(true).await
    }

    async fn runtime_config_yaml_for(sidecar: bool) -> Result<std::sync::Arc<std::string::String>> {
        let gui_tun = Self::verge().await.latest_arc().enable_tun_mode == Some(true);
        let service_ready = Self::trusted_tun_service_ready();
        let runtime = Self::runtime().await;
        AsyncHandler::spawn_blocking(move || {
            let runtime_lastest = runtime.latest_arc();
            let runtime_data = runtime.data_arc();
            let config = runtime_lastest
                .config
                .as_ref()
                .or_else(|| runtime_data.config.as_ref())
                .ok_or_else(|| anyhow!("failed to generate runtime config, might need to restart application"))?;
            runtime_yaml_from_cache(config, gui_tun, service_ready, sidecar, &RUNTIME_YAML_CACHE)
        })
        .await
        .map_err(|join| anyhow!("runtime serialization task failed: {join}"))?
    }

    pub(crate) async fn write_runtime_file(yaml: &str) -> Result<PathBuf> {
        let path = dirs::app_home_dir()?.join(files::RUNTIME_CONFIG);
        help::save_yaml_str(&path, yaml, Some("# Generated by MeowZ Verge Reg")).await?;
        Ok(path)
    }

    pub async fn generate() -> Result<()> {
        let profiles = Self::profiles().await.latest_arc();
        Self::generate_with_profiles(&profiles).await
    }

    pub(crate) async fn generate_with_profiles(profiles: &IProfiles) -> Result<()> {
        let (mut config, exists_keys, logs, dns_override) = enhance::render_runtime_config(profiles).await?;

        resolve_provider_path_conflicts(&mut config, &dirs::app_home_dir()?)?;
        sanitize_tunnels_proxy(&mut config);
        // Apply only to generated core config so the saved choice survives the next launch.
        if let Some(port) = MixedPort::session_fallback() {
            config.insert(MIXED_PORT_KEY.into(), port.into());
        }

        Self::runtime().await.edit_draft(|d| {
            *d = IRuntime {
                config: Some(config),
                dns_override: Some(dns_override),
                exists_keys,
                chain_logs: logs,
            }
        });

        Ok(())
    }

    pub async fn verify_config_initialization() {
        if Self::startup_core_block_reason().is_some() {
            return;
        }

        let backoff = ExponentialBuilder::default()
            .with_min_delay(std::time::Duration::from_millis(100))
            .with_max_delay(std::time::Duration::from_secs(2))
            .with_factor(2.0)
            .with_max_times(10);

        if let Err(e) = (|| async {
            if Self::runtime().await.latest_arc().config.is_some() {
                return Ok::<(), anyhow::Error>(());
            }
            Self::generate().await
        })
        .retry(backoff)
        .await
        {
            logging!(error, Type::Setup, "Config init verification failed: {e:#}");
        }
    }

    /// Commits drafts during exit/restart/shutdown so user changes are not lost.
    pub async fn apply_all_and_save_file() {
        logging!(debug, Type::Config, "save all draft data");
        let save_clash_task = AsyncHandler::spawn(|| async {
            let clash = Self::clash().await;
            clash.apply();
            logging_error!(Type::Config, clash.data_arc().save_config().await);
        });

        let save_verge_task = AsyncHandler::spawn(|| async {
            let verge = Self::verge().await;
            verge.apply();
            logging_error!(Type::Config, verge.data_arc().save_file().await);
        });

        let save_profiles_task = AsyncHandler::spawn(|| async {
            let _profile_write = super::profiles::PROFILE_WRITE_LOCK.lock().await;
            let profiles = Self::profiles().await;
            profiles.apply();
            logging_error!(Type::Config, save_profiles(&profiles.data_arc()).await);
        });

        let _ = tokio::join!(save_clash_task, save_verge_task, save_profiles_task);
        logging!(info, Type::Config, "save all draft data finished");
    }
}

fn sanitize_tunnels_proxy(config: &mut Mapping) {
    if !config
        .get("tunnels")
        .and_then(|v| v.as_sequence())
        .is_some_and(|t| tunnels_need_validation(t))
    {
        return;
    }

    let mut valid: HashSet<String> = HashSet::with_capacity(64);
    collect_names(config, "proxies", &mut valid);
    collect_names(config, "proxy-groups", &mut valid);

    valid.insert("DIRECT".into());
    valid.insert("REJECT".into());

    let Some(tunnels) = config.get_mut("tunnels").and_then(|v| v.as_sequence_mut()) else {
        return;
    };

    for item in tunnels {
        let Some(tunnel) = item.as_mapping_mut() else { continue };

        let Some(proxy_name) = tunnel.get("proxy").and_then(|v| v.as_str()) else {
            continue;
        };

        if proxy_name == "DIRECT" || proxy_name == "REJECT" {
            continue;
        }

        if !valid.contains(proxy_name) {
            tunnel.remove("proxy");
        }
    }
}

fn tunnels_need_validation(tunnels: &[Value]) -> bool {
    tunnels.iter().any(|item| {
        item.as_mapping()
            .and_then(|t| t.get("proxy"))
            .and_then(|p| p.as_str())
            .is_some_and(|name| name != "DIRECT" && name != "REJECT")
    })
}

fn collect_names(config: &Mapping, list_key: &str, out: &mut HashSet<String>) {
    let Some(Value::Sequence(seq)) = config.get(list_key) else {
        return;
    };

    for item in seq {
        let Value::Mapping(map) = item else {
            continue;
        };
        if let Some(Value::String(n)) = map.get("name")
            && !n.is_empty()
        {
            out.insert(n.into());
        }
    }
}

#[cfg(test)]
mod meow_sidecar_tests {
    use super::{
        Mapping, RuntimeExport, Value, meow_runtime_mapping, meow_sidecar_config, runtime_export,
        runtime_yaml_from_cache,
    };

    #[test]
    fn removes_other_control_transports_and_keeps_proxy_config() -> anyhow::Result<()> {
        let input: Mapping = serde_yaml_ng::from_str(
            "
mixed-port: 7897
mode: rule
external-controller: 0.0.0.0:9097
external-controller-unix: other.sock
external-controller-pipe: other-pipe
external-controller-tls: 0.0.0.0:9443
external-controller-cors: {}
secret: external
external-ui: dashboard
tun: { enable: false }
",
        )?;
        let output = meow_sidecar_config(&input)?;
        assert_eq!(
            output,
            Mapping::from_iter([
                ("mixed-port".into(), Value::from(7897)),
                ("mode".into(), Value::from("rule")),
            ])
        );
        assert!(input.contains_key("secret"));
        Ok(())
    }

    #[test]
    fn refuses_privileged_profile_listeners_before_start_or_reload() -> anyhow::Result<()> {
        for yaml in [
            "tun: {enable: true}",
            "listeners: [{type: TUN, name: other}]",
            "listeners: [{type: tproxy, name: other}]",
            "tproxy-port: 7895",
            "tproxy-port: '7895'",
        ] {
            let input: Mapping = serde_yaml_ng::from_str(yaml)?;
            assert!(meow_sidecar_config(&input).is_err(), "{yaml}");
        }
        Ok(())
    }
    #[test]
    fn trusted_toggle_service_loss_and_retry_keep_distinct_export_authority() -> anyhow::Result<()> {
        let input: Mapping = serde_yaml_ng::from_str(
            "tun: {enable: true, stack: system, device: fixture-tun}\nsecret: private\nexternal-controller: 0.0.0.0:9191\n",
        )?;
        let cache = parking_lot::Mutex::new(None);
        // Both orderings must cross the actual cache helper with the same input.
        assert!(runtime_yaml_from_cache(&input, true, false, false, &cache).is_err());
        let cached = runtime_yaml_from_cache(&input, true, true, false, &cache)?;
        assert!(runtime_yaml_from_cache(&input, true, false, false, &cache).is_err());
        assert!(runtime_yaml_from_cache(&input, true, true, true, &cache).is_err());
        assert!(runtime_yaml_from_cache(&input, false, true, false, &cache).is_err());
        assert_eq!(cached, runtime_yaml_from_cache(&input, true, true, false, &cache)?);
        let trusted = runtime_export(true, true, false)?;
        assert_eq!(trusted, RuntimeExport::TrustedServiceTun);
        let output = meow_runtime_mapping(&input, trusted)?;
        assert_eq!(output.get("tun"), input.get("tun"));
        assert!(!output.contains_key("secret") && !output.contains_key("external-controller"));

        // Installed/unsupported/unreachable is not equivalent to Ready, and
        // prior successful bytes cannot authorize an unprivileged fallback.
        assert!(runtime_export(true, false, false).is_err());
        assert!(runtime_export(true, true, true).is_err());
        let disabled = runtime_export(false, true, false)?;
        assert_eq!(disabled, RuntimeExport::Sidecar);
        assert_ne!((0, disabled), (0, trusted), "same YAML hash, separate cache policies");
        assert!(
            meow_runtime_mapping(&input, disabled).is_err(),
            "profile alone cannot enable TUN"
        );
        let off: Mapping = serde_yaml_ng::from_str("tun: {enable: false}\nmode: direct\n")?;
        assert!(!meow_runtime_mapping(&off, disabled)?.contains_key("tun"));
        assert_eq!(
            meow_runtime_mapping(&input, runtime_export(true, true, false)?)?,
            output
        );
        for nested in [
            "listeners: [{type: TUN}]",
            "listeners: [{type: tproxy}]",
            "tproxy-port: 7895",
        ] {
            let forbidden: Mapping = serde_yaml_ng::from_str(&format!("tun: {{enable: true}}\n{nested}"))?;
            assert!(meow_runtime_mapping(&forbidden, trusted).is_err(), "{nested}");
        }
        Ok(())
    }
}
