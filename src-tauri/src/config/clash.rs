use crate::constants::{network, tun as tun_const};
use crate::utils::dirs::{path_to_str, sidecar_ipc_path};
use crate::utils::{dirs, help};
use anyhow::Result;
use clash_verge_logging::{Type, logging};
use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};
use std::{
    borrow::Cow,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    str::FromStr as _,
};

#[derive(Default, Debug, Clone)]
pub struct IClashTemp(pub Mapping);

impl IClashTemp {
    pub async fn new() -> Self {
        let clash_path_result = dirs::clash_path();
        let map_result = if let Ok(path) = &clash_path_result {
            help::read_mapping(path).await
        } else {
            Err(anyhow::anyhow!("Failed to get clash path"))
        };

        match map_result {
            Ok(mut map) => {
                // A stored legacy value was treated as Off unless it was a boolean true.
                // Keep that safety property until the user explicitly chooses inheritance.
                normalize_saved_allow_lan(&mut map);

                let template_map = Self::template().0;
                for (key, value) in template_map.into_iter() {
                    if !map.contains_key(&key) {
                        map.insert(key, value);
                    }
                }

                // 确保 secret 字段存在且不为空
                if let Some(val) = map.get_mut("secret")
                    && let Value::String(s) = val
                    && s.is_empty()
                {
                    *s = "set-your-secret".into();
                }

                Self(Self::guard(map))
            }
            Err(err) => {
                logging!(
                    error,
                    Type::Config,
                    "failed to load clash config, using template: {err:#}"
                );
                let mut fallback = Self::template();
                let truly_absent = if let Ok(path) = &clash_path_result {
                    matches!(tokio::fs::try_exists(path).await, Ok(false))
                } else {
                    false
                };
                if !truly_absent {
                    // A broken or unreadable old settings file is not permission to expose ports.
                    fallback.0.insert("allow-lan".into(), false.into());
                }
                fallback
            }
        }
    }

    pub fn template() -> Self {
        let mut map = Mapping::new();
        map.insert(ALLOW_LAN_POLICY_KEY.into(), true.into());
        let mut tun_config = Mapping::new();
        let mut cors_map = Mapping::new();

        tun_config.insert("enable".into(), false.into());
        tun_config.insert("stack".into(), tun_const::DEFAULT_STACK.into());
        tun_config.insert("auto-route".into(), true.into());
        tun_config.insert("strict-route".into(), false.into());
        tun_config.insert("auto-detect-interface".into(), true.into());
        tun_config.insert("dns-hijack".into(), tun_const::DNS_HIJACK.into());

        #[cfg(not(target_os = "windows"))]
        map.insert("redir-port".into(), network::ports::DEFAULT_REDIR.into());
        #[cfg(target_os = "linux")]
        map.insert("tproxy-port".into(), network::ports::DEFAULT_TPROXY.into());

        map.insert("mixed-port".into(), network::ports::DEFAULT_MIXED.into());
        map.insert("socks-port".into(), network::ports::DEFAULT_SOCKS.into());
        map.insert("port".into(), network::ports::DEFAULT_HTTP.into());
        map.insert("log-level".into(), "info".into());
        map.insert("ipv6".into(), true.into());
        map.insert("mode".into(), "rule".into());
        map.insert(
            "external-controller".into(),
            network::DEFAULT_EXTERNAL_CONTROLLER.into(),
        );
        #[cfg(unix)]
        map.insert(
            "external-controller-unix".into(),
            Self::guard_external_controller_ipc().into(),
        );
        #[cfg(windows)]
        map.insert(
            "external-controller-pipe".into(),
            Self::guard_external_controller_ipc().into(),
        );
        map.insert("tun".into(), tun_config.into());
        cors_map.insert("allow-private-network".into(), true.into());
        cors_map.insert(
            "allow-origins".into(),
            vec![
                "tauri://localhost",
                "http://tauri.localhost",
                // Only enable this in dev mode
                #[cfg(debug_assertions)]
                "http://localhost:3000",
                "https://yacd.metacubex.one",
                "https://metacubex.github.io",
                "https://board.zash.run.place",
            ]
            .into(),
        );
        map.insert("secret".into(), "set-your-secret".into());
        map.insert("external-controller-cors".into(), cors_map.into());
        map.insert("unified-delay".into(), true.into());
        Self(map)
    }

    fn guard(mut config: Mapping) -> Mapping {
        #[cfg(not(target_os = "windows"))]
        let redir_port = Self::guard_redir_port(&config);
        #[cfg(target_os = "linux")]
        let tproxy_port = Self::guard_tproxy_port(&config);
        let mixed_port = Self::guard_mixed_port(&config);
        let socks_port = Self::guard_socks_port(&config);
        let port = Self::guard_port(&config);
        let ctrl = Self::guard_server_ctrl(&config);
        #[cfg(unix)]
        let external_controller_unix = Self::guard_external_controller_ipc();
        #[cfg(windows)]
        let external_controller_pipe = Self::guard_external_controller_ipc();

        #[cfg(not(target_os = "windows"))]
        config.insert("redir-port".into(), redir_port.into());
        #[cfg(target_os = "linux")]
        config.insert("tproxy-port".into(), tproxy_port.into());
        config.insert("mixed-port".into(), mixed_port.into());
        config.insert("socks-port".into(), socks_port.into());
        config.insert("port".into(), port.into());
        config.insert("external-controller".into(), ctrl.into());

        #[cfg(unix)]
        config.insert("external-controller-unix".into(), external_controller_unix.into());
        #[cfg(windows)]
        config.insert("external-controller-pipe".into(), external_controller_pipe.into());
        config
    }

    pub fn patch_config(&mut self, patch: &Mapping) {
        for (key, value) in patch.iter() {
            // The TUN editor only sends changed GUI fields. Merge them into
            // the saved config, not the runtime projection of the profile.
            if key.as_str() == Some("allow-lan") && value.is_null() {
                // A reset removes the override from the saved document.
                self.0.remove(key);
            } else if key.as_str() == Some("tun")
                && let Some(Value::Mapping(saved)) = self.0.get_mut(key)
                && let Value::Mapping(changes) = value
            {
                saved.extend(changes.clone());
            } else {
                self.0.insert(key.to_owned(), value.to_owned());
            }
        }
    }

    pub async fn save_config(&self) -> Result<()> {
        help::save_yaml(&dirs::clash_path()?, &self.0, Some("# Generated by Meow Verge Rev")).await
    }

    pub fn get_mixed_port(&self) -> u16 {
        Self::guard_mixed_port(&self.0)
    }

    pub fn get_client_info(&self) -> ClashInfo {
        let config = &self.0;

        ClashInfo {
            allow_lan_override: allow_lan_override(config),
            allow_lan_effective: None,
            mixed_port: Self::guard_mixed_port(config),
            socks_port: Self::guard_socks_port(config),
            port: Self::guard_port(config),
            server: Self::guard_client_ctrl(config),
            secret: config.get("secret").and_then(|value| match value {
                Value::String(val_str) => Some(val_str.clone()),
                Value::Bool(val_bool) => Some(val_bool.to_string()),
                Value::Number(val_num) => Some(val_num.to_string()),
                _ => None,
            }),
        }
    }

    /// 容错读取当前代理模式。
    ///
    /// 仅从已保存的 clash 配置 Mapping 中提取 `mode` 字段，不依赖 mihomo `/configs`
    /// 的严格 `BaseConfig` 反序列化，因此即使核心返回的字段与插件结构体不匹配也能取到。
    pub fn get_mode(&self) -> Option<String> {
        self.0.get("mode").and_then(|value| match value {
            Value::String(val_str) => Some(val_str.clone()),
            _ => None,
        })
    }
    fn guard_port_value(config: &Mapping, key: &str, default: u16) -> u16 {
        let mut port = config
            .get(key)
            .and_then(|value| match value {
                Value::String(val_str) => val_str.parse().ok(),
                Value::Number(val_num) => val_num.as_u64().map(|u| u as u16),
                _ => None,
            })
            .unwrap_or(default);
        if port == 0 {
            port = default;
        }
        port
    }

    #[cfg(not(target_os = "windows"))]
    fn guard_redir_port(config: &Mapping) -> u16 {
        Self::guard_port_value(config, "redir-port", network::ports::DEFAULT_REDIR)
    }

    #[cfg(target_os = "linux")]
    fn guard_tproxy_port(config: &Mapping) -> u16 {
        Self::guard_port_value(config, "tproxy-port", network::ports::DEFAULT_TPROXY)
    }

    fn guard_mixed_port(config: &Mapping) -> u16 {
        Self::guard_port_value(config, "mixed-port", network::ports::DEFAULT_MIXED)
    }

    fn guard_socks_port(config: &Mapping) -> u16 {
        Self::guard_port_value(config, "socks-port", network::ports::DEFAULT_SOCKS)
    }

    fn guard_port(config: &Mapping) -> u16 {
        Self::guard_port_value(config, "port", network::ports::DEFAULT_HTTP)
    }

    pub(super) fn guard_server_ctrl(config: &Mapping) -> String {
        config
            .get("external-controller")
            .and_then(|value| match value.as_str() {
                Some(val_str) => {
                    let val_str = val_str.trim();

                    let val = match val_str.starts_with(':') {
                        true => Cow::Owned(format!("127.0.0.1{val_str}")),
                        false => Cow::Borrowed(val_str),
                    };

                    SocketAddr::from_str(&val).ok().map(|s| s.to_string())
                }
                None => None,
            })
            .unwrap_or_else(|| "127.0.0.1:9097".into())
    }

    fn guard_client_ctrl(config: &Mapping) -> String {
        let value = Self::guard_server_ctrl(config);
        match SocketAddr::from_str(value.as_str()) {
            Ok(mut socket) => {
                if socket.ip().is_unspecified() {
                    socket.set_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
                }
                socket.to_string()
            }
            Err(_) => "127.0.0.1:9097".into(),
        }
    }

    pub(crate) fn guard_external_controller_ipc() -> String {
        // 总是使用当前的 IPC 路径，确保配置文件与运行时路径一致
        sidecar_ipc_path()
            .ok()
            .and_then(|path| path_to_str(&path).ok().map(|s| s.into()))
            .unwrap_or_else(|| {
                logging!(error, Type::Config, "Failed to get IPC path");
                crate::constants::network::DEFAULT_EXTERNAL_CONTROLLER.into()
            })
    }
}

// This belongs only to clash.yaml, never to generated/forwarded core YAML.
pub(crate) const ALLOW_LAN_POLICY_KEY: &str = "x-mvr-allow-lan-policy-v1";

pub(crate) fn allow_lan_override(saved: &Mapping) -> Option<bool> {
    // Presence of an old malformed value remains a conservative explicit Off.
    saved.get("allow-lan").map(|value| value.as_bool().unwrap_or(false))
}

pub(crate) fn effective_allow_lan(profile: &Mapping, saved: &Mapping) -> bool {
    allow_lan_override(saved).unwrap_or_else(|| profile.get("allow-lan").and_then(Value::as_bool).unwrap_or(false))
}

fn normalize_saved_allow_lan(saved: &mut Mapping) {
    let knows_inheritance = saved.get(ALLOW_LAN_POLICY_KEY).and_then(Value::as_bool) == Some(true);
    if !knows_inheritance && !saved.contains_key("allow-lan") {
        // Old files without the key were also read as Off by the old template.
        // Preserve that on upgrade so a profile cannot open LAN unexpectedly.
        saved.insert("allow-lan".into(), false.into());
    }
    if let Some(value) = saved.get_mut("allow-lan")
        && !value.is_bool()
    {
        *value = false.into();
    }
    saved.insert(ALLOW_LAN_POLICY_KEY.into(), true.into());
}

#[derive(Default, Debug, Clone, Deserialize, Serialize, PartialEq, Eq, specta::Type)]
pub struct ClashInfo {
    pub allow_lan_override: Option<bool>,
    pub allow_lan_effective: Option<bool>,
    /// clash core port
    pub mixed_port: u16,
    pub socks_port: u16,
    pub port: u16,
    /// same as `external-controller`
    pub server: String,
    /// clash secret
    pub secret: Option<String>,
}

#[test]
fn test_clash_info() {
    fn get_case<T: Into<Value>, D: Into<Value>>(mp: T, ec: D) -> ClashInfo {
        let mut map = Mapping::new();
        map.insert("mixed-port".into(), mp.into());
        map.insert("external-controller".into(), ec.into());

        IClashTemp(IClashTemp::guard(map)).get_client_info()
    }

    fn get_result<S: Into<String>>(port: u16, server: S) -> ClashInfo {
        ClashInfo {
            allow_lan_override: None,
            allow_lan_effective: None,
            mixed_port: port,
            socks_port: 7898,
            port: 7899,
            server: server.into(),
            secret: None,
        }
    }

    assert_eq!(
        IClashTemp(IClashTemp::guard(Mapping::new())).get_client_info(),
        get_result(7890, "127.0.0.1:9097")
    );

    assert_eq!(get_case("", ""), get_result(7890, "127.0.0.1:9097"));
    assert_eq!(IClashTemp::template().get_mixed_port(), 7890);
    assert_eq!(crate::config::IVerge::template().verge_mixed_port, Some(7890));
    assert_eq!(get_case(7897, ""), get_result(7897, "127.0.0.1:9097"));

    assert_eq!(get_case(65537, ""), get_result(1, "127.0.0.1:9097"));

    assert_eq!(get_case(8888, "127.0.0.1:8888"), get_result(8888, "127.0.0.1:8888"));

    assert_eq!(get_case(8888, "   :98888 "), get_result(8888, "127.0.0.1:9097"));

    assert_eq!(get_case(8888, "0.0.0.0:8080  "), get_result(8888, "127.0.0.1:8080"));

    assert_eq!(get_case(8888, "0.0.0.0:8080"), get_result(8888, "127.0.0.1:8080"));

    assert_eq!(get_case(8888, "[::]:8080"), get_result(8888, "127.0.0.1:8080"));

    assert_eq!(get_case(8888, "192.168.1.1:8080"), get_result(8888, "192.168.1.1:8080"));

    assert_eq!(get_case(8888, "192.168.1.1:80800"), get_result(8888, "127.0.0.1:9097"));
}

#[derive(Default, Debug, Clone, Deserialize, Serialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub struct IClashExternalControllerCors {
    pub allow_origins: Option<Vec<String>>,
    pub allow_private_network: Option<bool>,
}

#[derive(Default, Debug, Clone, Deserialize, Serialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub struct IClash {
    pub mixed_port: Option<u16>,
    pub allow_lan: Option<bool>,
    pub log_level: Option<String>,
    pub ipv6: Option<bool>,
    pub mode: Option<String>,
    pub external_controller: Option<String>,
    pub secret: Option<String>,
    pub dns: Option<IClashDNS>,
    pub tun: Option<IClashTUN>,
    pub interface_name: Option<String>,
    pub external_controller_cors: Option<IClashExternalControllerCors>,
}

#[derive(Default, Debug, Clone, Deserialize, Serialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub struct IClashTUN {
    pub enable: Option<bool>,
    pub stack: Option<String>,
    pub auto_route: Option<bool>,
    pub auto_detect_interface: Option<bool>,
    pub dns_hijack: Option<Vec<String>>,
}

#[derive(Default, Debug, Clone, Deserialize, Serialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub struct IClashDNS {
    pub enable: Option<bool>,
    pub listen: Option<String>,
    pub default_nameserver: Option<Vec<String>>,
    pub enhanced_mode: Option<String>,
    pub fake_ip_range: Option<String>,
    pub fake_ip_range6: Option<String>,
    pub use_hosts: Option<bool>,
    pub fake_ip_filter: Option<Vec<String>>,
    pub nameserver: Option<Vec<String>>,
    pub fallback: Option<Vec<String>>,
    pub fallback_filter: Option<IClashFallbackFilter>,
    pub nameserver_policy: Option<Vec<String>>,
}

#[derive(Default, Debug, Clone, Deserialize, Serialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub struct IClashFallbackFilter {
    pub geoip: Option<bool>,
    pub geoip_code: Option<String>,
    pub ipcidr: Option<Vec<String>>,
    pub domain: Option<Vec<String>>,
}

#[cfg(test)]
mod tun_editor_patch_tests {
    use super::*;

    #[test]
    fn sparse_tun_patch_preserves_saved_extensions_and_explicit_nulls() -> anyhow::Result<()> {
        let mut clash = IClashTemp(serde_yaml_ng::from_str(
            "tun: {stack: system, mtu: 1500, auto-route: fake-ip, custom: [one, two]}",
        )?);
        let patch = serde_yaml_ng::from_str("tun: {mtu: 1400, device: null}")?;
        clash.patch_config(&patch);
        let expected: Mapping = serde_yaml_ng::from_str(
            "tun: {stack: system, mtu: 1400, auto-route: fake-ip, custom: [one, two], device: null}",
        )?;
        assert_eq!(clash.0, expected);
        clash.patch_config(&patch);
        assert_eq!(clash.0, expected);

        clash.patch_config(&serde_yaml_ng::from_str("tun: null")?);
        assert_eq!(clash.0.get("tun"), Some(&Value::Null));
        Ok(())
    }
}

#[cfg(test)]
mod allow_lan_tests {
    use super::*;

    #[test]
    fn saved_allow_lan_overrides_or_inherits_without_changing_legacy_off() -> anyhow::Result<()> {
        for (saved, policy) in [
            ("{}", Some(false)),
            ("{x-mvr-allow-lan-policy-v1: true}", None),
            ("{x-mvr-allow-lan-policy-v1: false}", Some(false)),
            ("{allow-lan: true}", Some(true)),
            ("{allow-lan: false}", Some(false)),
            ("{allow-lan: null}", Some(false)),
            ("{allow-lan: unexpected}", Some(false)),
        ] {
            let mut saved: Mapping = serde_yaml_ng::from_str(saved)?;
            normalize_saved_allow_lan(&mut saved);
            assert_eq!(allow_lan_override(&saved), policy);
            for (profile, inherited) in [
                ("{}", false),
                ("{allow-lan: false}", false),
                ("{allow-lan: true}", true),
                ("{allow-lan: null}", false),
                ("{allow-lan: 'true'}", false),
            ] {
                let profile = serde_yaml_ng::from_str(profile)?;
                assert_eq!(effective_allow_lan(&profile, &saved), policy.unwrap_or(inherited));
            }
        }
        Ok(())
    }

    #[test]
    fn allow_lan_reset_removes_the_key_across_saved_yaml_roundtrip() -> anyhow::Result<()> {
        let mut saved = IClashTemp::template();
        assert!(!saved.0.contains_key("allow-lan"));
        for value in ["true", "false", "null"] {
            saved.patch_config(&serde_yaml_ng::from_str(&format!("allow-lan: {value}"))?);
            let encoded = serde_yaml_ng::to_string(&saved.0)?;
            let mut decoded = serde_yaml_ng::from_str(&encoded)?;
            normalize_saved_allow_lan(&mut decoded);
            assert_eq!(allow_lan_override(&decoded), value.parse().ok());
        }
        Ok(())
    }
}
