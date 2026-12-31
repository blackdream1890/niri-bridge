// SPDX-License-Identifier: GPL-3.0-or-later
//! A single paired host's multicast-DNS name is a hint, never an identity.
//! Resolve on its original physical LAN only. Never scan or publish a service.
use super::*;
use futures_util::StreamExt;
use std::net::Ipv4Addr;
use zbus::{OwnedObjectPath, Proxy};

const AVAHI: &str = "org.freedesktop.Avahi";
const MULTICAST: u32 = 2;
const INET: i32 = 0;
const DNS_IN: u16 = 1;
const DNS_A: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Lan {
    index: i32,
    local: Ipv4Addr,
    prefix: u32,
}
impl Lan {
    fn includes(self, ip: Ipv4Addr) -> bool {
        if !(8..=30).contains(&self.prefix) || ip == self.local || !ip.is_private() {
            return false;
        }
        let host = u32::MAX >> self.prefix;
        let bits = u32::from(ip);
        (bits ^ u32::from(self.local)) & !host == 0 && bits & host != 0 && bits & host != host
    }
}

fn link_for(ip: Ipv4Addr) -> Option<Lan> {
    fn query(args: &[&str]) -> Option<serde_json::Value> {
        let result = std::process::Command::new("/usr/bin/ip")
            .args(["-j", "-4"])
            .args(args)
            .output()
            .ok()?;
        result.status.success().then_some(())?;
        serde_json::from_slice(&result.stdout).ok()
    }
    let routes = query(&["route", "get", &ip.to_string()])?;
    let [route] = routes.as_array()?.as_slice() else {
        return None;
    };
    let dev = route["dev"].as_str()?;
    if route.get("gateway").is_some()
        || dev.contains('/')
        || !Path::new("/sys/class/net")
            .join(dev)
            .join("device")
            .exists()
    {
        return None;
    }
    let local = route["prefsrc"].as_str()?.parse::<Ipv4Addr>().ok()?;
    let addrs = query(&["address", "show", "up", "dev", dev])?;
    let row = addrs.get(0)?;
    let address = row["addr_info"]
        .as_array()?
        .iter()
        .find(|a| a["local"] == route["prefsrc"])?;
    let lan = Lan {
        index: row["ifindex"].as_i64()?.try_into().ok()?,
        local,
        prefix: address["prefixlen"].as_u64()?.try_into().ok()?,
    };
    (local.is_private() && lan.index > 0 && lan.includes(ip)).then_some(lan)
}

fn hostname(name: &str) -> Option<String> {
    let label = name.strip_suffix(".local").unwrap_or(name);
    (label.len() <= 63
        && !label.is_empty()
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    .then(|| format!("{label}.local"))
}

async fn records(lan: Lan, name: &str) -> Result<BTreeSet<Ipv4Addr>> {
    // A private bus connection also releases the browser on timeout or lock.
    let bus = zbus::Connection::system().await?;
    let server = Proxy::new(&bus, AVAHI, "/", "org.freedesktop.Avahi.Server2").await?;
    let path: OwnedObjectPath = server
        .call(
            "RecordBrowserPrepare",
            &(lan.index, INET, name, DNS_IN, DNS_A, MULTICAST),
        )
        .await?;
    let browser = Proxy::new(&bus, AVAHI, path, "org.freedesktop.Avahi.RecordBrowser").await?;
    let mut changes = browser.receive_all_signals().await?;
    let _: () = browser.call("Start", &()).await?;
    let mut candidates = BTreeSet::new();
    while let Some(msg) = changes.next().await {
        let header = msg.header();
        let op = header.member().map(|m| m.as_str()).unwrap_or_default();
        match op {
            "AllForNow" => return Ok(candidates),
            "ItemNew" | "ItemRemove" => {
                let (index, proto, host, class, kind, bytes, _): (
                    i32,
                    i32,
                    String,
                    u16,
                    u16,
                    Vec<u8>,
                    u32,
                ) = msg.body().deserialize()?;
                if index != lan.index
                    || proto != INET
                    || !name.eq_ignore_ascii_case(&host)
                    || class != DNS_IN
                    || kind != DNS_A
                {
                    continue;
                }
                let Ok(addr) = <[u8; 4]>::try_from(bytes) else {
                    continue;
                };
                let ip = Ipv4Addr::from(addr);
                if lan.includes(ip) {
                    if op == "ItemNew" {
                        candidates.insert(ip);
                    } else {
                        candidates.remove(&ip);
                    }
                }
                ensure!(candidates.len() <= 16, "ambiguous desk host");
            }
            "Failure" => break,
            _ => (),
        }
    }
    anyhow::bail!("host discovery unavailable")
}

pub(super) async fn alternate(name: &str, saved: Ipv4Addr) -> Option<Ipv4Addr> {
    let name = hostname(name)?;
    if !saved.is_private() {
        return None;
    }
    let lan = tokio::task::spawn_blocking(move || link_for(saved))
        .await
        .ok()??;
    let candidates = records(lan, &name).await.ok()?;
    let replacement = candidates.first().copied()?;
    if candidates.len() != 1 || replacement == saved {
        return None;
    }
    let actual = tokio::task::spawn_blocking(move || link_for(replacement))
        .await
        .ok()??;
    (lan == actual).then_some(replacement)
}

/// For a user-requested join with no saved address, ask only for the selected,
/// already paired name. A multihomed computer must specify the address.
pub(super) async fn first_address(name: &str) -> Option<Ipv4Addr> {
    let name = hostname(name)?;
    let lan = tokio::task::spawn_blocking(|| -> Option<Lan> {
        let output = std::process::Command::new("/usr/bin/ip")
            .args(["-j", "-4", "address", "show", "up"])
            .output()
            .ok()?;
        let devices: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
        let mut found = None;
        for row in devices.as_array()? {
            let dev = row["ifname"].as_str()?;
            if dev.contains('/')
                || !Path::new("/sys/class/net")
                    .join(dev)
                    .join("device")
                    .exists()
            {
                continue;
            }
            for a in row["addr_info"].as_array()? {
                let local = a["local"].as_str()?.parse::<Ipv4Addr>().ok()?;
                if !local.is_private() {
                    continue;
                }
                if found.is_some() {
                    return None;
                }
                found = Some(Lan {
                    index: row["ifindex"].as_i64()?.try_into().ok()?,
                    local,
                    prefix: a["prefixlen"].as_u64()?.try_into().ok()?,
                });
            }
        }
        found
    })
    .await
    .ok()??;
    let candidates = records(lan, &name).await.ok()?;
    let ip = *candidates.first()?;
    if candidates.len() != 1 {
        return None;
    }
    let actual = tokio::task::spawn_blocking(move || link_for(ip))
        .await
        .ok()??;
    (actual == lan).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_hints_never_route_to_tunnels_containers_self_or_broadcast() {
        let lan = Lan {
            index: 3,
            local: "192.168.1.5".parse().unwrap(),
            prefix: 24,
        };
        for ip in [
            "100.64.0.88",
            "172.17.0.1",
            "192.168.2.10",
            "192.168.1.0",
            "192.168.1.255",
            "192.168.1.5",
            "127.0.0.1",
            "224.0.0.251",
            "8.8.8.8",
        ] {
            assert!(!lan.includes(ip.parse().unwrap()));
        }
        assert!(lan.includes("192.168.1.12".parse().unwrap()));
        assert_eq!(
            hostname("trusted-host").as_deref(),
            Some("trusted-host.local")
        );
        for name in ["a.example.com", "", "-bad", "wild*", "many.hosts.local"] {
            assert!(hostname(name).is_none());
        }
    }
}
