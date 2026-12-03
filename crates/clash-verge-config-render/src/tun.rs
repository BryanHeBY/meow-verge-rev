use serde_yaml_ng::{Mapping, Value};

macro_rules! revise {
    ($map: expr, $key: expr, $val: expr) => {
        let ret_key = Value::String($key.into());
        $map.insert(ret_key, Value::from($val));
    };
}

pub fn use_tun(mut config: Mapping, enable: bool) -> Mapping {
    let mut tun_val = super::take_mapping(&mut config, "tun");

    if enable {
        let mut dns_val = super::take_mapping(&mut config, "dns");
        let ipv6_key = Value::from("ipv6");
        let ipv6_val = config.get(&ipv6_key).and_then(|v| v.as_bool()).unwrap_or(false);

        let current_mode = dns_val
            .get(Value::from("enhanced-mode"))
            .and_then(|v| v.as_str())
            .unwrap_or("fake-ip");

        if current_mode == "fake-ip" {
            revise!(dns_val, "enable", true);
            revise!(dns_val, "ipv6", ipv6_val);

            if !dns_val.contains_key(Value::from("enhanced-mode")) {
                revise!(dns_val, "enhanced-mode", "fake-ip");
            }

            if !dns_val.contains_key(Value::from("fake-ip-range")) {
                revise!(dns_val, "fake-ip-range", "198.18.0.1/16");
            }

            super::ensure_fake_ip_range6(&mut dns_val);
        }

        revise!(config, "dns", dns_val);
    }

    revise!(tun_val, "enable", enable);
    revise!(config, "tun", tun_val);

    config
}

pub(super) const DEFAULT_MTU: u16 = 1500;

/// Saved dialog fields; `enable` belongs to the verge switch.
pub(super) const GUI_KEYS: &[&str] = &[
    "stack",
    "device",
    "auto-route",
    "route-exclude-address",
    #[cfg(target_os = "linux")]
    "auto-redirect",
    "auto-detect-interface",
    "dns-hijack",
    "dns-mode",
    "strict-route",
    "mtu",
];

// The Linux core only installs the IPv6 global routes when the device has
// an IPv6 address. Use the final effective DNS/TUN config so that an
// authored address (including an explicit empty list) remains authoritative.
#[cfg(target_os = "linux")]
pub(super) fn ensure_fake_ip_ipv6_tun_address(mut config: Mapping) -> Mapping {
    let fake_ip_v6 = config.get("dns").and_then(Value::as_mapping).is_some_and(|dns| {
        dns.get("enable").and_then(Value::as_bool) == Some(true)
            && dns.get("enhanced-mode").and_then(Value::as_str) == Some("fake-ip")
            && dns.get("ipv6").and_then(Value::as_bool) == Some(true)
    });

    if fake_ip_v6
        && let Some(Value::Mapping(tun)) = config.get_mut("tun")
        && tun.get("enable").and_then(Value::as_bool) == Some(true)
        && tun
            .get("auto-route")
            .is_none_or(|value| value.as_bool() == Some(true) || value.as_str() == Some("global"))
        && !tun.contains_key("inet6-address")
    {
        revise!(tun, "inet6-address", vec!["fdfe:dcba:9876::1/126"]);
    }

    config
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{Mapping, Value, ensure_fake_ip_ipv6_tun_address};

    #[test]
    fn global_fake_ip_ipv6_tun_gets_a_device_address() -> serde_yaml_ng::Result<()> {
        for tun in [
            "{enable: true}",
            "{enable: true, auto-route: true}",
            "{enable: true, auto-route: global}",
        ] {
            let input = format!("tun: {tun}\ndns: {{enable: true, enhanced-mode: fake-ip, ipv6: true}}");
            let initial: Mapping = serde_yaml_ng::from_str(&input)?;
            let mut expected = initial.clone();
            expected["tun"]["inet6-address"] = Value::from(vec!["fdfe:dcba:9876::1/126"]);
            let generated = ensure_fake_ip_ipv6_tun_address(initial);
            assert_eq!(generated, expected);
            assert_eq!(ensure_fake_ip_ipv6_tun_address(generated), expected);
        }
        Ok(())
    }

    #[test]
    fn ipv6_tun_address_does_not_override_explicit_or_ineligible_config() -> serde_yaml_ng::Result<()> {
        let enabled_dns = "{enable: true, enhanced-mode: fake-ip, ipv6: true}";
        let enabled_tun = "{enable: true, auto-route: true}";
        for (tun, dns) in [
            ("{enable: false}", enabled_dns),
            ("{enable: true, auto-route: false}", enabled_dns),
            ("{enable: true, auto-route: fake-ip}", enabled_dns),
            ("{enable: true, inet6-address: ['fd00::1/126']}", enabled_dns),
            ("{enable: true, inet6-address: []}", enabled_dns),
            ("{enable: true, inet6-address: null}", enabled_dns),
            (enabled_tun, "{enable: true, enhanced-mode: redir-host, ipv6: true}"),
            (enabled_tun, "{enable: true, enhanced-mode: fake-ip, ipv6: false}"),
            (enabled_tun, "{enable: false, enhanced-mode: fake-ip, ipv6: true}"),
        ] {
            let input = format!("tun: {tun}\ndns: {dns}");
            let original: Mapping = serde_yaml_ng::from_str(&input)?;
            assert_eq!(ensure_fake_ip_ipv6_tun_address(original.clone()), original);
        }
        Ok(())
    }
}
