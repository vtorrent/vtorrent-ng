//! Automatic TCP port mapping for the inbound torrent seeder.
//!
//! UPnP IGD is handled by the `portmapper` client,
//! which keeps the lease renewed and watches for external-address changes. The
//! seeder and this task share one cancellation token so stopping inbound
//! seeding deactivates the mapping.

use std::net::SocketAddrV4;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use portmapper::{Client, Config, Protocol};

/// Current automatic port-mapping state. Exposed through torrent settings so
/// the desktop can explain whether the seeder is reachable from the internet.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortMappingStatus {
    /// Whether automatic mapping was requested.
    pub enabled: bool,
    /// Whether a gateway currently reports an external address.
    pub mapped: bool,
    /// Local seeder port.
    pub internal_port: u16,
    /// External port reported by the gateway.
    pub external_port: u16,
    /// External IPv4 address reported by the gateway.
    pub external_address: Option<String>,
    /// Last failure or explanatory message.
    pub error: Option<String>,
}

impl PortMappingStatus {
    /// Use the gateway's port only for the listener it mapped. A manual
    /// forwarding override or a stopped listener retains its own port.
    pub fn announce_port(&self, fallback: u16) -> u16 {
        if self.mapped && self.internal_port == fallback && fallback != 0 {
            self.external_port
        } else {
            fallback
        }
    }
}

/// Run the mapping service until `cancel` fires. An explicit, different
/// announce port requires manual forwarding because the gateway picks the port.
pub async fn run_port_mapping(
    internal_port: u16,
    advertised_port: Option<u16>,
    status: Arc<RwLock<PortMappingStatus>>,
    cancel: CancellationToken,
) {
    if cancel.is_cancelled() {
        return;
    }
    let Some(local_port) = NonZeroU16::new(internal_port) else {
        *status.write().await = PortMappingStatus {
            enabled: true,
            error: Some("invalid torrent listen port; automatic mapping skipped".into()),
            ..Default::default()
        };
        return;
    };
    if advertised_port.is_some_and(|port| port != internal_port) {
        *status.write().await = PortMappingStatus {
            enabled: true,
            internal_port,
            external_port: advertised_port.unwrap_or_default(),
            error: Some("forward the configured announce port manually".into()),
            ..Default::default()
        };
        return;
    }

    *status.write().await = PortMappingStatus {
        enabled: true,
        internal_port,
        external_port: internal_port,
        ..Default::default()
    };
    let client = Client::new(Config {
        enable_upnp: true,
        // portmapper 0.20.3 changes PCP nonces on renewal and deletes UDP
        // leases when releasing TCP via NAT-PMP.
        enable_pcp: false,
        enable_nat_pmp: false,
        protocol: Protocol::Tcp,
    });
    let mut external = client.watch_external_address();
    client.update_local_port(local_port);
    apply_external(&mut *status.write().await, *external.borrow());

    let mut ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(30),
        Duration::from_secs(30),
    );
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                client.deactivate();
                // Give the service a moment to send the removal before the
                // client is dropped and its task aborted.
                tokio::time::sleep(Duration::from_millis(250)).await;
                *status.write().await = PortMappingStatus::default();
                return;
            }
            changed = external.changed() => {
                if changed.is_err() {
                    break;
                }
                apply_external(&mut *status.write().await, *external.borrow());
            }
            _ = ticker.tick() => {
                let mut guard = status.write().await;
                if !guard.mapped && guard.error.is_none() {
                    guard.error = Some(
                        "no UPnP gateway responded; forwarding the port manually may be required"
                            .into(),
                    );
                }
            }
        }
    }
    *status.write().await = PortMappingStatus {
        enabled: true,
        error: Some("port mapping service stopped".into()),
        ..Default::default()
    };
}

fn apply_external(status: &mut PortMappingStatus, external: Option<SocketAddrV4>) {
    match external {
        Some(address) => {
            status.mapped = true;
            status.external_port = address.port();
            status.external_address = Some(address.ip().to_string());
            status.error = None;
        }
        None => {
            if status.mapped {
                status.error = Some("port mapping was lost; check manual forwarding".into());
            }
            status.mapped = false;
            status.external_port = status.internal_port;
            status.external_address = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_address_updates_the_status() {
        let mut status = PortMappingStatus {
            enabled: true,
            internal_port: 22630,
            external_port: 22630,
            ..Default::default()
        };
        apply_external(&mut status, Some("203.0.113.5:32022".parse().unwrap()));
        assert!(status.mapped);
        assert_eq!(status.external_address.as_deref(), Some("203.0.113.5"));
        assert_eq!(status.external_port, 32022);
        assert_eq!(status.announce_port(22630), 32022);
        assert_eq!(status.announce_port(443), 443);
        assert_eq!(status.announce_port(0), 0);
        assert!(status.error.is_none());

        apply_external(&mut status, None);
        assert!(!status.mapped);
        assert_eq!(status.external_port, 22630);
        assert!(status.external_address.is_none());
        assert_eq!(status.announce_port(22630), 22630);
        assert!(status.error.as_deref().unwrap_or_default().contains("lost"));
    }

    #[tokio::test]
    async fn an_announce_override_explains_manual_forwarding() {
        let status = Arc::new(RwLock::new(PortMappingStatus::default()));
        run_port_mapping(
            22630,
            Some(443),
            Arc::clone(&status),
            CancellationToken::new(),
        )
        .await;
        let status = status.read().await;
        assert!(status.enabled);
        assert!(!status.mapped);
        assert!(status
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("manually"));
    }
}
