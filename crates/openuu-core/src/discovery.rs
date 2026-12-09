use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::error::{OpenUUError, Result};
use crate::identity::normalize_device_code;
use crate::protocol::PROTOCOL_VERSION;
use crate::wan::{local_private_ipv4s, shares_ipv4_lan_subnet};

pub const SERVICE_TYPE: &str = "_openuu._udp.local.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub device_name: String,
    pub os: String,
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    pub protocol_version: u32,
    #[serde(default)]
    pub device_code: String,
    #[serde(default)]
    pub endpoint_id: String,
}

pub struct DiscoveryService {
    daemon: ServiceDaemon,
    peers: Arc<Mutex<HashMap<String, DiscoveredPeer>>>,
    registered_fullname: Mutex<Option<String>>,
}

impl DiscoveryService {
    pub fn new() -> Result<Self> {
        let daemon = ServiceDaemon::new()
            .map_err(|e| OpenUUError::Discovery(format!("mdns daemon init failed: {e}")))?;
        Ok(Self {
            daemon,
            peers: Arc::new(Mutex::new(HashMap::new())),
            registered_fullname: Mutex::new(None),
        })
    }

    /// Advertise this device as a OpenUU Host on the LAN.
    pub fn advertise(
        &self,
        device_id: &str,
        device_name: &str,
        os: &str,
        port: u16,
    ) -> Result<()> {
        self.advertise_ext(device_id, device_name, os, port, "", "")
    }

    /// Advertise this device on the LAN including its 9-digit WAN device code and Ed25519 EndpointId
    /// so same-LAN peers entering a 9-digit code automatically take the <2ms LAN fast path!
    pub fn advertise_ext(
        &self,
        device_id: &str,
        device_name: &str,
        os: &str,
        port: u16,
        device_code: &str,
        endpoint_id: &str,
    ) -> Result<()> {
        let instance_name = format!("openuu-{}", &device_id[..device_id.len().min(8)]);
        let host_label = format!("{instance_name}.local.");
        let mut props = HashMap::new();
        props.insert("v".to_string(), PROTOCOL_VERSION.to_string());
        props.insert("id".to_string(), device_id.to_string());
        props.insert("name".to_string(), device_name.to_string());
        props.insert("os".to_string(), os.to_string());
        if !device_code.is_empty() {
            props.insert("code".to_string(), device_code.to_string());
        }
        if !endpoint_id.is_empty() {
            props.insert("pk".to_string(), endpoint_id.to_string());
        }

        let service_info = ServiceInfo::new(
            SERVICE_TYPE,
            &instance_name,
            &host_label,
            "",
            port,
            Some(props),
        )
        .map_err(|e| OpenUUError::Discovery(format!("service info failed: {e}")))?
        .enable_addr_auto();

        let fullname = service_info.get_fullname().to_string();
        self.daemon
            .register(service_info)
            .map_err(|e| OpenUUError::Discovery(format!("mdns register failed: {e}")))?;
        *self.registered_fullname.lock().unwrap() = Some(fullname);
        Ok(())
    }

    /// Start browsing for OpenUU Hosts on the LAN in a background thread.
    pub fn start_browsing(&self, self_device_id: Option<String>) -> Result<()> {
        let receiver = self
            .daemon
            .browse(SERVICE_TYPE)
            .map_err(|e| OpenUUError::Discovery(format!("mdns browse failed: {e}")))?;
        let peers = Arc::clone(&self.peers);

        std::thread::spawn(move || {
            while let Ok(event) = receiver.recv() {
                match event {
                    ServiceEvent::ServiceResolved(info) => {
                        let props = info.get_properties();
                        let device_id = props
                            .get_property_val_str("id")
                            .unwrap_or_default()
                            .to_string();
                        if device_id.is_empty() {
                            continue;
                        }
                        if self_device_id.as_deref() == Some(device_id.as_str()) {
                            continue;
                        }
                        let device_name = props
                            .get_property_val_str("name")
                            .unwrap_or_else(|| info.get_fullname())
                            .to_string();
                        let os = props
                            .get_property_val_str("os")
                            .unwrap_or("unknown")
                            .to_string();
                        let protocol_version = props
                            .get_property_val_str("v")
                            .and_then(|v| v.parse::<u32>().ok())
                            .unwrap_or(1);
                        let device_code = props
                            .get_property_val_str("code")
                            .unwrap_or_default()
                            .to_string();
                        let endpoint_id = props
                            .get_property_val_str("pk")
                            .unwrap_or_default()
                            .to_string();
                        let raw_addresses: Vec<IpAddr> =
                            info.get_addresses().iter().copied().collect();
                        let addresses =
                            prioritize_lan_addresses(raw_addresses, &local_private_ipv4s());
                        let peer = DiscoveredPeer {
                            device_id: device_id.clone(),
                            device_name,
                            os,
                            addresses,
                            port: info.get_port(),
                            protocol_version,
                            device_code,
                            endpoint_id,
                        };
                        debug!("Discovered OpenUU peer: {:?}", peer);
                        if let Ok(mut guard) = peers.lock() {
                            guard.insert(device_id, peer);
                        }
                    }
                    ServiceEvent::ServiceRemoved(_ty, fullname) => {
                        if let Ok(mut guard) = peers.lock() {
                            guard.retain(|_, p| !fullname.contains(&p.device_id[..p.device_id.len().min(8)]));
                        }
                    }
                    _ => {}
                }
            }
            warn!("mDNS browse loop exited");
        });

        Ok(())
    }

    pub fn list_peers(&self) -> Vec<DiscoveredPeer> {
        self.peers
            .lock()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn find_peer_by_code_or_id(&self, query: &str) -> Option<DiscoveredPeer> {
        let norm_code = normalize_device_code(query);
        self.peers.lock().ok().and_then(|guard| {
            guard
                .values()
                .find(|p| {
                    p.device_id == query
                        || (!p.endpoint_id.is_empty() && p.endpoint_id == query)
                        || (norm_code.len() == 9 && p.device_code == norm_code)
                })
                .cloned()
        })
    }
}

impl Drop for DiscoveryService {
    fn drop(&mut self) {
        if let Some(fullname) = self.registered_fullname.lock().ok().and_then(|mut g| g.take()) {
            let _ = self.daemon.unregister(&fullname);
        }
        let _ = self.daemon.shutdown();
    }
}

/// Rank mDNS-discovered peer addresses deterministically so the true same-subnet physical LAN
/// IPv4 comes first instead of random virtual/TUN/WSL/Hyper-V/link-local addresses (#33).
pub(crate) fn prioritize_lan_addresses(
    raw: Vec<IpAddr>,
    local_v4s: &[std::net::Ipv4Addr],
) -> Vec<IpAddr> {
    let mut filtered: Vec<IpAddr> = raw
        .into_iter()
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .collect();
    filtered.sort_by(|a, b| {
        lan_addr_rank(*a, local_v4s)
            .cmp(&lan_addr_rank(*b, local_v4s))
            .then_with(|| a.to_string().cmp(&b.to_string()))
    });
    filtered.dedup();
    filtered
}

fn lan_addr_rank(ip: IpAddr, local_v4s: &[std::net::Ipv4Addr]) -> u8 {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let is_fake_or_ll = (o[0] == 169 && o[1] == 254)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19));
            if is_fake_or_ll {
                return 6;
            }
            if local_v4s.iter().any(|mine| shares_ipv4_lan_subnet(*mine, v4)) {
                return 0;
            }
            // Prefer common home/office LAN ranges (192.168.x, 10.x) over 172.16-31.x (often WSL/Docker/Hyper-V)
            if o[0] == 192 && o[1] == 168 {
                return 1;
            }
            if o[0] == 10 {
                return 2;
            }
            if v4.is_private() {
                return 3;
            }
            4
        }
        IpAddr::V6(v6) => {
            if v6.is_unicast_link_local() {
                7
            } else {
                5
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn prioritize_lan_addresses_puts_same_subnet_first() {
        let local = vec![Ipv4Addr::new(192, 168, 31, 42)];
        let raw: Vec<IpAddr> = vec![
            "198.18.0.1".parse().unwrap(),
            "172.25.160.1".parse().unwrap(),
            "fe80::1".parse().unwrap(),
            "169.254.12.34".parse().unwrap(),
            "192.168.31.100".parse().unwrap(),
            "127.0.0.1".parse().unwrap(),
            "10.0.0.5".parse().unwrap(),
        ];
        let sorted = prioritize_lan_addresses(raw, &local);
        assert_eq!(sorted[0], "192.168.31.100".parse::<IpAddr>().unwrap());
        assert_eq!(sorted[1], "10.0.0.5".parse::<IpAddr>().unwrap());
        assert_eq!(sorted[2], "172.25.160.1".parse::<IpAddr>().unwrap());
        assert!(!sorted.contains(&"127.0.0.1".parse::<IpAddr>().unwrap()));
    }
}
