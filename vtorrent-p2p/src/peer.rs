use serde_json;
/// Peer connection handler.
///
/// Manages a single TCP connection to a remote peer, handling the version
/// handshake, message dispatch, and keepalive pings.
use std::net::SocketAddr;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_util::codec::Framed;

use crate::{
    codec::VtrCodec,
    message::{decode_v2, NetMessage, PingMsg, VersionMsg, PROTOCOL_VERSION},
};

/// Time allowed for the version/verack exchange before dropping the peer.
/// Slow NAT paths need more than the old 10 s; 30 s still bounds the slot.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Events emitted by a peer connection to the node.
#[derive(Debug)]
pub enum PeerEvent {
    /// A new message was received from the peer.
    Message {
        peer_addr: SocketAddr,
        msg: NetMessage,
    },
    /// The peer disconnected.
    Disconnected { peer_addr: SocketAddr },
    /// The version handshake completed successfully.
    HandshakeComplete {
        peer_addr: SocketAddr,
        version: VersionMsg,
    },
}

/// Commands sent from the node to a peer connection.
#[derive(Debug)]
pub enum PeerCommand {
    /// Send a message to this peer.
    Send(NetMessage),
    /// Disconnect from this peer.
    Disconnect,
}

/// State of a peer connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerState {
    /// Initial state — version handshake not yet complete.
    Connecting,
    /// Version handshake complete — peer is fully connected.
    Connected,
    /// Peer is disconnecting.
    Disconnecting,
}

/// A connected peer.
pub struct Peer {
    pub addr: SocketAddr,
    pub state: PeerState,
    /// True when this node opened the connection. Only outbound peers count
    /// toward the outbound target, so inbound flood cannot suppress discovery.
    pub outbound: bool,
    pub(crate) dial_target: Option<String>,
    pub best_height: u32,
    pub user_agent: String,
    pub services: u64,
    /// Channel for sending commands to this peer's task.
    pub cmd_tx: mpsc::Sender<PeerCommand>,
}

/// Spawn a peer connection task.
///
/// Handles the full lifecycle of a peer connection:
/// 1. Send our version message.
/// 2. Wait for the peer's version + verack.
/// 3. Dispatch incoming messages to the node via `event_tx`.
/// 4. Forward outgoing messages from `cmd_rx` to the peer.
///
/// `sent_nonces` carries version nonces we have sent, shared across peer
/// tasks so a node can detect its own connection to itself (NAT-reflected
/// dials etc.) and drop it.
pub type SentNonceRegistry = std::sync::Arc<std::sync::Mutex<std::collections::HashSet<u64>>>;

pub struct PeerTaskConfig {
    pub our_best_height: u32,
    pub our_addr: String,
    pub event_tx: mpsc::Sender<PeerEvent>,
    pub cmd_rx: mpsc::Receiver<PeerCommand>,
    pub sent_nonces: SentNonceRegistry,
    pub network_magic: [u8; 4],
}

fn truncate_chars(value: &mut String, max_chars: usize) {
    if value.chars().count() > max_chars {
        *value = value.chars().take(max_chars).collect();
    }
}

async fn send_bounded(
    framed: &mut Framed<TcpStream, VtrCodec>,
    msg: NetMessage,
    timeout: std::time::Duration,
) -> bool {
    use futures::SinkExt as _;

    matches!(
        tokio::time::timeout(timeout, framed.send(msg)).await,
        Ok(Ok(()))
    )
}

pub async fn run_peer(stream: TcpStream, addr: SocketAddr, config: PeerTaskConfig) {
    use futures::StreamExt;

    let mut framed = Framed::new(stream, VtrCodec::new(config.network_magic));
    let mut cmd_rx = config.cmd_rx;

    // Send our version message
    let version = VersionMsg::new(config.our_best_height, &config.our_addr);
    // Record OUR nonce so a reflected self-connection (we receive a version
    // carrying a nonce we ourselves sent) is detected and dropped.
    {
        let mut reg = config.sent_nonces.lock().unwrap_or_else(|e| e.into_inner());
        if reg.len() > 1024 {
            reg.clear();
        }
        reg.insert(version.nonce);
    }
    let payload = match serde_json::to_vec(&version) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("Failed to serialize version: {}", e);
            return;
        }
    };

    if !send_bounded(
        &mut framed,
        NetMessage::new("version", payload),
        std::time::Duration::from_secs(10),
    )
    .await
    {
        tracing::warn!("Timed out or failed sending version to {}", addr);
        let _ = config
            .event_tx
            .send(PeerEvent::Disconnected { peer_addr: addr })
            .await;
        return;
    }

    let mut handshake_done = false;
    let mut peer_version: Option<VersionMsg> = None;

    // The handshake must complete within this window or the connection is
    // dropped. Use a fixed deadline (not a re-created sleep) so a peer cannot
    // reset the timer by trickling messages.
    let handshake_deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;

    // Post-handshake idle timeout: a connected peer must send *something*
    // (ping, message, or complete handshake) within this window. Without it
    // a silent peer holds its inbound slot and its receive buffer forever.
    const IDLE_TIMEOUT: tokio::time::Duration = tokio::time::Duration::from_secs(15 * 60);
    let mut idle_deadline = tokio::time::Instant::now() + IDLE_TIMEOUT;

    loop {
        tokio::select! {
            // Incoming message from peer
            result = framed.next() => {
                let Some(result) = result else { break };
                match result {
                    Ok(msg) => {
                        // Reset the idle window on any traffic.
                        idle_deadline = tokio::time::Instant::now() + IDLE_TIMEOUT;
                        let cmd = msg.command_str().to_string();
                        tracing::debug!("Received '{}' from {}", cmd, addr);

                        // Before the handshake completes only version/verack/
                        // ping are processed; everything else is dropped so
                        // unauthenticated (or banned-pending-disconnect)
                        // peers cannot drive node logic.
                        if !handshake_done
                            && !matches!(cmd.as_str(), "version" | "verack" | "ping")
                        {
                            tracing::debug!(
                                "Dropping pre-handshake '{}' from {}",
                                cmd,
                                addr
                            );
                            continue;
                        }

                        match cmd.as_str() {
                            "version" => {
                                // Parse and enforce the current hard-boundary protocol version.
                                let parsed = decode_v2::<VersionMsg>(&msg.payload)
                                    .or_else(|_| serde_json::from_slice(&msg.payload));
                                if let Ok(mut v) = parsed {
                                    const MAX_VERSION_STRING: usize = 256;
                                    truncate_chars(&mut v.user_agent, MAX_VERSION_STRING);
                                    truncate_chars(&mut v.addr_from, MAX_VERSION_STRING);
                                    truncate_chars(&mut v.addr_recv, MAX_VERSION_STRING);
                                    if v.version != PROTOCOL_VERSION {
                                        tracing::warn!(
                                            "Rejecting peer {} with incompatible protocol version {} (required {})",
                                            addr,
                                            v.version,
                                            PROTOCOL_VERSION
                                        );
                                        break;
                                    }
                                    // Self-connection detection: if their
                                    // nonce is one WE recently sent, this
                                    // socket loops back to us.
                                    let is_self = config
                                        .sent_nonces
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .contains(&v.nonce);
                                    if is_self {
                                        tracing::warn!(
                                            "Self-connection detected from {} (nonce match); dropping",
                                            addr
                                        );
                                        break;
                                    }
                                    peer_version = Some(v);
                                    if !send_bounded(
                                        &mut framed,
                                        NetMessage::new("verack", vec![]),
                                        std::time::Duration::from_secs(10),
                                    )
                                    .await
                                    {
                                        break;
                                    }
                                } else {
                                    tracing::warn!("Rejecting peer {} with malformed version", addr);
                                    break;
                                }
                            }
                            "verack" => {
                                if !handshake_done {
                                    let Some(ref v) = peer_version else {
                                        tracing::warn!(
                                            "Rejecting peer {} that sent verack before version",
                                            addr
                                        );
                                        break;
                                    };
                                    handshake_done = true;
                                    let _ = config.event_tx.send(PeerEvent::HandshakeComplete {
                                            peer_addr: addr,
                                            version: v.clone(),
                                        }).await;
                                }
                            }
                            "ping" => {
                                // Respond using the negotiated encoding. Pre-handshake pings use JSON.
                                let ping = decode_v2::<PingMsg>(&msg.payload)
                                    .or_else(|_| serde_json::from_slice(&msg.payload));
                                if let Ok(ping) = ping {
                                    let pong = PingMsg { nonce: ping.nonce };
                                    let payload = if peer_version.is_some() {
                                        bincode::serialize(&pong).unwrap_or_default()
                                    } else {
                                        serde_json::to_vec(&pong).unwrap_or_default()
                                    };
                                    if !send_bounded(
                                        &mut framed,
                                        NetMessage::new("pong", payload),
                                        std::time::Duration::from_secs(10),
                                    )
                                    .await
                                    {
                                        break;
                                    }
                                }
                            }
                            _ => {
                                // Forward all other messages to the node
                                let _ = config.event_tx.send(PeerEvent::Message {
                                    peer_addr: addr,
                                    msg,
                                }).await;
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Peer {} error: {}", addr, e);
                        break;
                    }
                }
            }

            // Outgoing command from node
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    PeerCommand::Send(msg) => {
                        if !send_bounded(
                            &mut framed,
                            msg,
                            std::time::Duration::from_secs(60),
                        )
                        .await
                        {
                            tracing::warn!("Timed out or failed sending to {}", addr);
                            break;
                        }
                    }
                    PeerCommand::Disconnect => {
                        tracing::info!("Disconnecting from {}", addr);
                        break;
                    }
                }
            }

            // Handshake deadline: drop the connection if the peer never
            // completes the version/verack exchange. After the handshake,
            // enforce the idle timeout instead.
            _ = tokio::time::sleep_until(handshake_deadline), if !handshake_done => {
                tracing::warn!("Handshake timeout from {}", addr);
                break;
            }

            _ = tokio::time::sleep_until(idle_deadline), if handshake_done => {
                tracing::warn!("Idle timeout from {}", addr);
                break;
            }

            else => break,
        }
    }

    let _ = config
        .event_tx
        .send(PeerEvent::Disconnected { peer_addr: addr })
        .await;
    tracing::info!("Peer {} disconnected", addr);
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{SinkExt, StreamExt};
    use std::collections::HashSet;
    use tokio::net::TcpListener;

    async fn connected_peer() -> (
        Framed<TcpStream, VtrCodec>,
        mpsc::Receiver<PeerEvent>,
        tokio::task::JoinHandle<()>,
        mpsc::Sender<PeerCommand>,
    ) {
        let magic = [0x56, 0x54, 0x52, 0x58];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listener_addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(listener_addr).await.unwrap();
        let client_addr = client.local_addr().unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let (event_tx, event_rx) = mpsc::channel(8);
        let (cmd_tx, cmd_rx) = mpsc::channel(8);
        let task = tokio::spawn(run_peer(
            server,
            client_addr,
            PeerTaskConfig {
                our_best_height: 0,
                our_addr: listener_addr.to_string(),
                event_tx,
                cmd_rx,
                sent_nonces: std::sync::Arc::new(std::sync::Mutex::new(HashSet::new())),
                network_magic: magic,
            },
        ));
        let mut framed = Framed::new(client, VtrCodec::new(magic));
        let version = framed.next().await.unwrap().unwrap();
        assert_eq!(version.command_str(), "version");
        (framed, event_rx, task, cmd_tx)
    }

    #[tokio::test]
    async fn remote_eof_disconnects_before_handshake() {
        let (framed, mut events, task, _cmd_tx) = connected_peer().await;
        drop(framed);
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, PeerEvent::Disconnected { .. }));
        tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn remote_eof_disconnects_after_handshake() {
        let (mut framed, mut events, task, _cmd_tx) = connected_peer().await;
        let version = VersionMsg::new(0, "127.0.0.1:0");
        framed
            .send(NetMessage::new(
                "version",
                bincode::serialize(&version).unwrap(),
            ))
            .await
            .unwrap();
        assert_eq!(
            framed.next().await.unwrap().unwrap().command_str(),
            "verack"
        );
        framed
            .send(NetMessage::new("verack", Vec::new()))
            .await
            .unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, PeerEvent::HandshakeComplete { .. }));
        drop(framed);
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, PeerEvent::Disconnected { .. }));
        tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn closed_command_channel_disconnects() {
        let (_framed, mut events, task, cmd_tx) = connected_peer().await;
        drop(cmd_tx);
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, PeerEvent::Disconnected { .. }));
        tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn rejects_verack_before_version() {
        let (mut framed, mut events, task, _cmd_tx) = connected_peer().await;
        framed
            .send(NetMessage::new("verack", Vec::new()))
            .await
            .unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, PeerEvent::Disconnected { .. }));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_incompatible_protocol_version() {
        let (mut framed, mut events, task, _cmd_tx) = connected_peer().await;
        let mut version = VersionMsg::new(0, "127.0.0.1:0");
        version.version = PROTOCOL_VERSION - 1;
        framed
            .send(NetMessage::new(
                "version",
                bincode::serialize(&version).unwrap(),
            ))
            .await
            .unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, PeerEvent::Disconnected { .. }));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn public_testnet_and_legacy_testnet_handshakes_do_not_cross() {
        use crate::message::{PUBLIC_TESTNET_NETWORK_MAGIC, TESTNET_NETWORK_MAGIC};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listener_addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(listener_addr).await.unwrap();
        let client_addr = client.local_addr().unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let (event_tx, mut events) = mpsc::channel(8);
        let (cmd_tx, cmd_rx) = mpsc::channel(8);
        let task = tokio::spawn(run_peer(
            server,
            client_addr,
            PeerTaskConfig {
                our_best_height: 0,
                our_addr: listener_addr.to_string(),
                event_tx,
                cmd_rx,
                sent_nonces: std::sync::Arc::new(std::sync::Mutex::new(HashSet::new())),
                network_magic: PUBLIC_TESTNET_NETWORK_MAGIC,
            },
        ));

        // A legacy-testnet peer frames its version with VTRT. The VTRP server
        // must reject that frame and drop the connection before a handshake.
        let mut framed = Framed::new(client, VtrCodec::new(TESTNET_NETWORK_MAGIC));
        let version = VersionMsg::new(0, "127.0.0.1:0");
        framed
            .send(NetMessage::new(
                "version",
                bincode::serialize(&version).unwrap(),
            ))
            .await
            .unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, PeerEvent::Disconnected { .. }));

        // And the legacy-testnet decoder must reject the VTRP version frame
        // that the server sent before it saw ours.
        let response = framed
            .next()
            .await
            .expect("server version frame")
            .expect_err("a VTRP frame must not decode with a VTRT codec");
        assert!(response.to_string().contains("Invalid magic"), "{response}");
        task.await.unwrap();
        drop(cmd_tx);
    }
}

#[cfg(test)]
mod truncate_tests {
    use super::truncate_chars;

    #[test]
    fn truncation_never_splits_a_utf8_character() {
        let mut value = format!("{}é{}", "a".repeat(127), "b".repeat(10));
        truncate_chars(&mut value, 128);
        assert_eq!(value.chars().count(), 128);
        assert!(value.ends_with('é'));
    }
}
