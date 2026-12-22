//! BitTorrent Kademlia DHT (BEP-5): get_peers, find_node, announce_peer.

use crate::error::{Result, TorrentError};
use crate::tracker::tracker_target_allowed;
use crate::tracker::TrackerPeer;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Whether the torrent engine may contact the public DHT. The node's
/// `--no-dht` and `--isolated` profiles disable it process-wide.
static DHT_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_dht_enabled(enabled: bool) {
    DHT_ENABLED.store(enabled, Ordering::SeqCst);
}

pub fn dht_enabled() -> bool {
    DHT_ENABLED.load(Ordering::SeqCst)
}

/// A 20-byte DHT node id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeId(pub [u8; 20]);

impl NodeId {
    pub fn random() -> Self {
        use rand::RngCore;
        let mut id = [0u8; 20];
        rand::thread_rng().fill_bytes(&mut id);
        NodeId(id)
    }

    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }
}

/// A compact DHT node (26 bytes: 20 id + 4 ip + 2 port).
#[derive(Debug, Clone)]
pub struct CompactNode {
    pub id: NodeId,
    pub addr: SocketAddr,
}

impl CompactNode {
    pub fn parse_list(data: &[u8]) -> Vec<Self> {
        data.as_chunks::<26>()
            .0
            .iter()
            .filter_map(|chunk| {
                let mut id = [0u8; 20];
                id.copy_from_slice(&chunk[..20]);
                let ip = Ipv4Addr::new(chunk[20], chunk[21], chunk[22], chunk[23]);
                let port = u16::from_be_bytes([chunk[24], chunk[25]]);
                if port > 0 {
                    Some(CompactNode {
                        id: NodeId(id),
                        addr: SocketAddr::from((ip, port)),
                    })
                } else {
                    None
                }
            })
            .collect()
    }

    /// Parse a `nodes6` list (38 bytes: 20 id + 16 ip + 2 port).
    pub fn parse_list_v6(data: &[u8]) -> Vec<Self> {
        data.as_chunks::<38>()
            .0
            .iter()
            .filter_map(|chunk| {
                let mut id = [0u8; 20];
                id.copy_from_slice(&chunk[..20]);
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&chunk[20..36]);
                let port = u16::from_be_bytes([chunk[36], chunk[37]]);
                (port > 0).then(|| CompactNode {
                    id: NodeId(id),
                    addr: SocketAddr::from((Ipv6Addr::from(octets), port)),
                })
            })
            .collect()
    }
}

/// Build a BEP-5 `get_peers` query.
pub fn build_get_peers_query(node_id: &NodeId, info_hash: &[u8; 20], tid: &[u8; 2]) -> Vec<u8> {
    let mut msg = Vec::new();
    msg.extend_from_slice(b"d1:ad2:id20:");
    msg.extend_from_slice(node_id.as_bytes());
    msg.extend_from_slice(b"9:info_hash20:");
    msg.extend_from_slice(info_hash);
    msg.extend_from_slice(b"4:wantl2:n42:n6ee1:q9:get_peers1:t2:");
    msg.extend_from_slice(tid);
    msg.extend_from_slice(b"1:y1:qe");
    msg
}

/// Build a BEP-5 `find_node` query.
pub fn build_find_node_query(node_id: &NodeId, target: &[u8; 20], tid: &[u8; 2]) -> Vec<u8> {
    let mut msg = Vec::new();
    msg.extend_from_slice(b"d1:ad2:id20:");
    msg.extend_from_slice(node_id.as_bytes());
    msg.extend_from_slice(b"6:target20:");
    msg.extend_from_slice(target);
    msg.extend_from_slice(b"4:wantl2:n42:n6ee1:q9:find_node1:t2:");
    msg.extend_from_slice(tid);
    msg.extend_from_slice(b"1:y1:qe");
    msg
}

/// Build a BEP-5 `announce_peer` query.
pub fn build_announce_peer_query(
    node_id: &NodeId,
    info_hash: &[u8; 20],
    port: u16,
    token: &[u8],
    tid: &[u8; 2],
) -> Vec<u8> {
    let mut msg = Vec::new();
    msg.extend_from_slice(b"d1:ad2:id20:");
    msg.extend_from_slice(node_id.as_bytes());
    msg.extend_from_slice(b"9:info_hash20:");
    msg.extend_from_slice(info_hash);
    msg.extend_from_slice(b"4:porti");
    msg.extend_from_slice(port.to_string().as_bytes());
    msg.extend_from_slice(b"e5:token");
    msg.extend_from_slice(format!("{}:", token.len()).as_bytes());
    msg.extend_from_slice(token);
    msg.extend_from_slice(b"e1:q13:announce_peer1:t2:");
    msg.extend_from_slice(tid);
    msg.extend_from_slice(b"1:y1:qe");
    msg
}

/// Parse a DHT reply, extracting peers (from `r.values`) and nodes
/// (`r.nodes`). Only accepts well-formed top-level response dicts; returns
/// the transaction id (`r.t`) so callers can match replies to queries.
pub fn parse_dht_response(data: &[u8]) -> (Vec<TrackerPeer>, Vec<CompactNode>, Option<Vec<u8>>) {
    let mut peers = Vec::new();
    let mut nodes = Vec::new();
    let mut txn_id = None;

    let mut pos = 0usize;
    if let Some(BVal::Dict(root)) = parse_bencode_value(data, &mut pos, 0) {
        // KRPC reply: {"t": <txn id>, "y": "r", "r": {...}}
        if let Some((_, BVal::Bytes(t))) = root.iter().find(|(k, _)| k == b"t") {
            txn_id = Some(t.clone());
        }
        if let Some(BVal::Dict(r)) = root.iter().find(|(k, _)| k == b"r").map(|(_, v)| v) {
            if let Some((_, BVal::Bytes(node_data))) = r.iter().find(|(k, _)| k == b"nodes") {
                nodes = CompactNode::parse_list(node_data);
            }
            if let Some((_, BVal::Bytes(node_data))) = r.iter().find(|(k, _)| k == b"nodes6") {
                nodes.extend(CompactNode::parse_list_v6(node_data));
            }
            if let Some((_, BVal::List(values))) = r.iter().find(|(k, _)| k == b"values") {
                for v in values {
                    if let BVal::Bytes(item) = v {
                        peers.extend(parse_compact_peers(item));
                    }
                }
            }
        }
    }

    (peers, nodes, txn_id)
}

/// Minimal depth-limited bencode value used for KRPC response parsing.
enum BVal {
    Int(#[allow(dead_code)] i64),
    Bytes(Vec<u8>),
    List(Vec<BVal>),
    Dict(Vec<(Vec<u8>, BVal)>),
}

const MAX_KRPC_DEPTH: usize = 32;

/// Iterative-safe recursive bencode parser with a hard depth cap. Returns
/// `None` on malformed input or when `depth` exceeds [`MAX_KRPC_DEPTH`].
fn parse_bencode_value(data: &[u8], pos: &mut usize, depth: usize) -> Option<BVal> {
    if depth > MAX_KRPC_DEPTH || *pos >= data.len() {
        return None;
    }
    match data[*pos] {
        b'i' => {
            *pos += 1;
            let end = data[*pos..].iter().position(|&b| b == b'e')? + *pos;
            let s = std::str::from_utf8(&data[*pos..end]).ok()?;
            let n: i64 = s.parse().ok()?;
            *pos = end + 1;
            Some(BVal::Int(n))
        }
        b'0'..=b'9' => {
            let colon = data[*pos..].iter().position(|&b| b == b':')? + *pos;
            let s = std::str::from_utf8(&data[*pos..colon]).ok()?;
            let len: usize = s.parse().ok()?;
            let start = colon + 1;
            let end = start.checked_add(len)?;
            if end > data.len() {
                return None;
            }
            let bytes = data[start..end].to_vec();
            *pos = end;
            Some(BVal::Bytes(bytes))
        }
        b'l' => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                if *pos >= data.len() {
                    return None;
                }
                if data[*pos] == b'e' {
                    *pos += 1;
                    break;
                }
                items.push(parse_bencode_value(data, pos, depth + 1)?);
            }
            Some(BVal::List(items))
        }
        b'd' => {
            *pos += 1;
            let mut entries = Vec::new();
            loop {
                if *pos >= data.len() {
                    return None;
                }
                if data[*pos] == b'e' {
                    *pos += 1;
                    break;
                }
                match parse_bencode_value(data, pos, depth + 1)? {
                    BVal::Bytes(key) => {
                        let val = parse_bencode_value(data, pos, depth + 1)?;
                        entries.push((key, val));
                    }
                    _ => return None,
                }
            }
            Some(BVal::Dict(entries))
        }
        _ => None,
    }
}

/// Parse compact peers (6 bytes each: 4 IP + 2 port).
fn parse_compact_peers(data: &[u8]) -> Vec<TrackerPeer> {
    if data.len() == 18 {
        let mut octets = [0u8; 16];
        octets.copy_from_slice(&data[..16]);
        let port = u16::from_be_bytes([data[16], data[17]]);
        return if port > 0 {
            vec![TrackerPeer {
                ip: Ipv6Addr::from(octets).to_string(),
                port,
                peer_id: None,
            }]
        } else {
            Vec::new()
        };
    }
    let mut peers = Vec::new();
    let mut i = 0;
    while i + 6 <= data.len() {
        let ip = format!(
            "{}.{}.{}.{}",
            data[i],
            data[i + 1],
            data[i + 2],
            data[i + 3]
        );
        let port = u16::from_be_bytes([data[i + 4], data[i + 5]]);
        peers.push(TrackerPeer {
            ip,
            port,
            peer_id: None,
        });
        i += 6;
    }
    peers
}

use tokio::net::UdpSocket;
use tokio::time::timeout;

/// Public BitTorrent DHT bootstrap routers.
pub const DHT_BOOTSTRAP_NODES: &[&str] = &[
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "router.utorrent.com:6881",
];

/// Bind a UDP socket for DHT traffic. Prefer a dual-stack IPv6 socket so a
/// single lookup can query `nodes` and `nodes6`; fall back to IPv4 on hosts
/// without IPv6.
async fn bind_dht_socket() -> Result<UdpSocket> {
    if let Some(socket) = bind_dual_stack_udp() {
        return Ok(socket);
    }
    UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|error| TorrentError::TrackerError(error.to_string()))
}

fn bind_dual_stack_udp() -> Option<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};

    let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    socket.set_only_v6(false).ok()?;
    let bind: SocketAddr = (Ipv6Addr::UNSPECIFIED, 0).into();
    socket.bind(&bind.into()).ok()?;
    socket.set_nonblocking(true).ok()?;
    let std_socket: std::net::UdpSocket = socket.into();
    UdpSocket::from_std(std_socket).ok()
}

fn map_to_socket(addr: SocketAddr, dual_stack: bool) -> SocketAddr {
    if !dual_stack {
        return addr;
    }
    match addr {
        SocketAddr::V4(v4) => {
            SocketAddr::V6(SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0))
        }
        v6 => v6,
    }
}

fn unmap_from_socket(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => v6
            .ip()
            .to_ipv4_mapped()
            .map(|v4| SocketAddr::from((v4, v6.port())))
            .unwrap_or(addr),
        _ => addr,
    }
}

/// A BitTorrent DHT client (BEP-5).
pub struct DhtClient {
    node_id: NodeId,
    bootstrap: Vec<SocketAddr>,
}

impl DhtClient {
    pub fn new(bootstrap: Vec<SocketAddr>) -> Self {
        Self {
            node_id: NodeId::random(),
            bootstrap,
        }
    }

    /// Create a client seeded with the public bootstrap routers.
    ///
    /// Resolution is blocking; async callers must use
    /// [`Self::with_default_bootstrap_async`] so a slow resolver cannot stall
    /// the executor.
    pub fn with_default_bootstrap() -> Self {
        let mut addrs = Vec::new();
        for seed in DHT_BOOTSTRAP_NODES {
            if let Ok(iter) = std::net::ToSocketAddrs::to_socket_addrs(seed) {
                addrs.extend(iter);
            }
        }
        Self::new(addrs)
    }

    /// Async form of [`Self::with_default_bootstrap`].
    pub async fn with_default_bootstrap_async() -> Self {
        let mut addrs = Vec::new();
        for seed in DHT_BOOTSTRAP_NODES {
            if let Ok(iter) = tokio::net::lookup_host(seed).await {
                addrs.extend(iter);
            }
        }
        Self::new(addrs)
    }

    /// Perform an iterative `get_peers` lookup for an info hash.
    ///
    /// Bounded in wall-clock time as well as in nodes: trackers are untrusted
    /// and the engine must notice cancellation instead of spending many minutes
    /// on an unresponsive DHT.
    pub async fn get_peers(&self, info_hash: &[u8; 20]) -> Result<Vec<TrackerPeer>> {
        const DHT_LOOKUP_DEADLINE: Duration = Duration::from_secs(30);
        let deadline = Instant::now() + DHT_LOOKUP_DEADLINE;
        let socket = bind_dht_socket().await?;
        let dual_stack = socket
            .local_addr()
            .map(|addr| addr.is_ipv6())
            .unwrap_or(false);

        let mut peers = Vec::new();
        let mut queried: std::collections::HashSet<SocketAddr> = std::collections::HashSet::new();
        let mut pending: Vec<SocketAddr> = self
            .bootstrap
            .iter()
            .map(|addr| map_to_socket(*addr, dual_stack))
            .collect();
        // Bound the frontier: a hostile node can return ~2500 fresh addresses
        // per reply, and `queried` is only populated when an address is popped,
        // so the same addresses can be re-pushed before being queried. Without
        // a cap `pending` grows without bound.
        const MAX_PENDING: usize = 1024;

        let mut tid: u16 = 0;
        while !pending.is_empty() && peers.len() < 50 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let node_addr = pending.remove(0);
            if !queried.insert(node_addr) {
                continue;
            }
            tid = tid.wrapping_add(1);
            let tid_bytes = tid.to_be_bytes();
            let query = build_get_peers_query(&self.node_id, info_hash, &tid_bytes);
            if socket.send_to(&query, node_addr).await.is_err() {
                continue;
            }

            let mut buf = [0u8; 65536];
            let wait = Duration::from_secs(3).min(remaining);
            match timeout(wait, socket.recv_from(&mut buf)).await {
                Ok(Ok((len, src))) => {
                    // Only accept replies from the node we actually queried,
                    // and only when the transaction id matches our query —
                    // otherwise any internet host could inject fake peers.
                    let src = map_to_socket(unmap_from_socket(src), dual_stack);
                    if src != node_addr {
                        continue;
                    }
                    let (found_peers, nodes, reply_tid) = parse_dht_response(&buf[..len]);
                    if reply_tid.as_deref() != Some(&tid_bytes[..]) {
                        continue;
                    }
                    for p in found_peers {
                        if p.port == 0
                            || p.ip
                                .parse()
                                .map(|ip| !tracker_target_allowed(ip))
                                .unwrap_or(true)
                        {
                            continue;
                        }
                        if !peers.contains(&p) {
                            peers.push(p);
                        }
                    }
                    for node in nodes {
                        if pending.len() >= MAX_PENDING {
                            break;
                        }
                        let addr = map_to_socket(node.addr, dual_stack);
                        if addr.port() == 0 || !tracker_target_allowed(unmap_from_socket(addr).ip())
                        {
                            continue;
                        }
                        if !queried.contains(&addr) && !pending.contains(&addr) {
                            pending.push(addr);
                        }
                    }
                }
                _ => continue,
            }
        }

        Ok(peers)
    }

    /// Announce ourselves as a peer for an info hash.
    pub async fn announce_peer(&self, info_hash: &[u8; 20], port: u16) -> Result<()> {
        let socket = bind_dht_socket().await?;
        let dual_stack = socket
            .local_addr()
            .map(|addr| addr.is_ipv6())
            .unwrap_or(false);

        for bootstrap in &self.bootstrap {
            let node_addr = map_to_socket(*bootstrap, dual_stack);
            let tid = [0x61u8, 0x61u8];
            let query = build_get_peers_query(&self.node_id, info_hash, &tid);
            if socket.send_to(&query, node_addr).await.is_err() {
                continue;
            }
            let mut buf = [0u8; 65536];
            if let Ok(Ok((len, src))) =
                timeout(Duration::from_secs(3), socket.recv_from(&mut buf)).await
            {
                if map_to_socket(unmap_from_socket(src), dual_stack) != node_addr {
                    continue;
                }
                // Extract the token from the response (if present) and announce.
                if let Some(token) = extract_token(&buf[..len], &tid) {
                    let tid2 = [0x62u8, 0x62u8];
                    let announce =
                        build_announce_peer_query(&self.node_id, info_hash, port, &token, &tid2);
                    let _ = socket.send_to(&announce, node_addr).await;
                }
            }
        }
        Ok(())
    }
}

/// Extract the `r.token` field from a KRPC reply whose transaction id matches.
fn extract_token(data: &[u8], expected_tid: &[u8]) -> Option<Vec<u8>> {
    let (_, _, reply_tid) = parse_dht_response(data);
    if reply_tid.as_deref() != Some(expected_tid) {
        return None;
    }
    let mut pos = 0usize;
    if let Some(BVal::Dict(root)) = parse_bencode_value(data, &mut pos, 0) {
        if let Some(BVal::Dict(r)) = root.iter().find(|(k, _)| k == b"r").map(|(_, v)| v) {
            if let Some((_, BVal::Bytes(token))) = r.iter().find(|(k, _)| k == b"token") {
                return Some(token.clone());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_peers_query_contains_info_hash() {
        let node_id = NodeId([0x11; 20]);
        let info_hash = [0xAA; 20];
        let q = build_get_peers_query(&node_id, &info_hash, &[0x01, 0x02]);
        let q_hex = hex::encode(&q);
        assert!(q_hex.contains(&hex::encode(info_hash)));
    }

    #[test]
    fn test_find_node_query_contains_target() {
        let node_id = NodeId([0x11; 20]);
        let target = [0xBB; 20];
        let q = build_find_node_query(&node_id, &target, &[0x01, 0x02]);
        let q_hex = hex::encode(&q);
        assert!(q_hex.contains(&hex::encode(target)));
    }

    #[test]
    fn test_announce_peer_query_is_valid_bencode_with_tcp_port() {
        fn dict_get<'a>(entries: &'a [(Vec<u8>, BVal)], key: &[u8]) -> Option<&'a BVal> {
            entries
                .iter()
                .find(|(entry_key, _)| entry_key == key)
                .map(|(_, value)| value)
        }
        let node_id = NodeId([0x11; 20]);
        let info_hash = [0xAA; 20];
        let q = build_announce_peer_query(&node_id, &info_hash, 6881, b"token", &[0x01, 0x02]);
        let mut pos = 0;
        let root = parse_bencode_value(&q, &mut pos, 0).expect("valid KRPC query");
        assert_eq!(
            pos,
            q.len(),
            "query must be a single complete bencoded value"
        );
        let BVal::Dict(root) = root else {
            panic!("query must be a dictionary");
        };
        assert!(matches!(dict_get(&root, b"y"), Some(BVal::Bytes(v)) if v.as_slice() == b"q"));
        assert!(
            matches!(dict_get(&root, b"q"), Some(BVal::Bytes(v)) if v.as_slice() == b"announce_peer")
        );
        assert!(
            matches!(dict_get(&root, b"t"), Some(BVal::Bytes(v)) if v.as_slice() == [0x01, 0x02])
        );
        let Some(BVal::Dict(args)) = dict_get(&root, b"a") else {
            panic!("query must contain an arguments dictionary");
        };
        assert!(
            matches!(dict_get(args, b"id"), Some(BVal::Bytes(v)) if v.as_slice() == node_id.as_bytes())
        );
        assert!(
            matches!(dict_get(args, b"info_hash"), Some(BVal::Bytes(v)) if v.as_slice() == info_hash)
        );
        assert!(matches!(dict_get(args, b"port"), Some(BVal::Int(6881))));
        assert!(
            matches!(dict_get(args, b"token"), Some(BVal::Bytes(v)) if v.as_slice() == b"token")
        );
        assert!(
            dict_get(args, b"implied_port").is_none(),
            "the UDP socket port must not replace the TCP listen port"
        );
    }

    #[test]
    fn test_announce_peer_query_matches_bep5_bencode_and_standard_decoder() {
        let node_id = NodeId([0x11; 20]);
        let info_hash = [0xAA; 20];
        let query = build_announce_peer_query(&node_id, &info_hash, 6881, b"abcd", &[0x01, 0x02]);
        let mut expected = b"d1:ad2:id20:".to_vec();
        expected.extend_from_slice(node_id.as_bytes());
        expected.extend_from_slice(b"9:info_hash20:");
        expected.extend_from_slice(&info_hash);
        expected.extend_from_slice(b"4:porti6881e5:token4:abcde1:q13:announce_peer1:t2:");
        expected.extend_from_slice(&[0x01, 0x02]);
        expected.extend_from_slice(b"1:y1:qe");
        assert_eq!(query, expected);

        let value: serde_bencode::value::Value =
            serde_bencode::from_bytes(&query).expect("standard bencode decoder");
        let serde_bencode::value::Value::Dict(root) = value else {
            panic!("query must be a dictionary");
        };
        assert!(matches!(
            root.get(b"q".as_slice()),
            Some(serde_bencode::value::Value::Bytes(value)) if value.as_slice() == b"announce_peer"
        ));
        let Some(serde_bencode::value::Value::Dict(args)) = root.get(b"a".as_slice()) else {
            panic!("query must contain arguments");
        };
        assert!(matches!(
            args.get(b"id".as_slice()),
            Some(serde_bencode::value::Value::Bytes(value)) if value.as_slice() == node_id.as_bytes()
        ));
        assert!(matches!(
            args.get(b"info_hash".as_slice()),
            Some(serde_bencode::value::Value::Bytes(value)) if value.as_slice() == info_hash
        ));
        assert!(matches!(
            args.get(b"port".as_slice()),
            Some(serde_bencode::value::Value::Int(6881))
        ));
        assert!(matches!(
            args.get(b"token".as_slice()),
            Some(serde_bencode::value::Value::Bytes(value)) if value.as_slice() == b"abcd"
        ));
        assert!(!args.contains_key(b"implied_port".as_slice()));

        let mut reply = Vec::new();
        reply.extend_from_slice(b"d1:rd2:id20:");
        reply.extend_from_slice(&[0x22; 20]);
        reply.extend_from_slice(b"5:token4:abcde1:t2:aa1:y1:re");
        let token = extract_token(&reply, &[0x61, 0x61]).expect("KRPC token");
        assert_eq!(token, b"abcd");
        assert!(extract_token(&reply, &[0x62, 0x62]).is_none());
        let announce = build_announce_peer_query(&node_id, &info_hash, 6881, &token, &[0x62, 0x62]);
        let decoded: serde_bencode::value::Value =
            serde_bencode::from_bytes(&announce).expect("announce built from KRPC token decodes");
        assert!(matches!(
            decoded,
            serde_bencode::value::Value::Dict(ref root)
                if root.contains_key(b"q".as_slice()) && root.contains_key(b"a".as_slice())
        ));
    }

    #[test]
    fn test_parse_dht_response_peers() {
        // Proper KRPC reply:
        // {"t": "aa", "y": "r", "r": {"id": <20>, "values": [<peer>]}}
        let mut resp = Vec::new();
        resp.extend_from_slice(b"d1:t2:aa1:y1:e1:rd2:id20:");
        resp.extend_from_slice(&[0u8; 20]);
        resp.extend_from_slice(b"6:valuesl6:");
        resp.extend_from_slice(&[10, 0, 0, 1, 0x1A, 0xE1]);
        resp.extend_from_slice(b"eee");
        let (peers, nodes, tid) = parse_dht_response(&resp);
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].ip, "10.0.0.1");
        assert_eq!(peers[0].port, 6881);
        assert!(nodes.is_empty());
        assert_eq!(tid.as_deref(), Some(&b"aa"[..]));
    }

    #[test]
    fn test_parse_dht_response_rejects_substring_smuggling() {
        // The old substring parser accepted "values"/"nodes" appearing inside
        // unrelated strings; the dict walker must not.
        let mut resp = Vec::new();
        resp.extend_from_slice(b"d1:t2:aa1:y1:e1:rd2:id20:");
        resp.extend_from_slice(&[0u8; 20]);
        // A token string that CONTAINS "6:values..." as raw bytes.
        // Content: x 6:values l 6: AAAAAA e = 19 bytes.
        resp.extend_from_slice(b"5:token19:x6:valuesl6:AAAAAAe");
        resp.extend_from_slice(b"ee");
        let (peers, _, _) = parse_dht_response(&resp);
        assert!(peers.is_empty());
    }

    #[test]
    fn test_parse_dht_response_nodes() {
        let mut node = Vec::new();
        node.extend_from_slice(&[0x22; 20]);
        node.extend_from_slice(&[10, 0, 0, 2]);
        node.extend_from_slice(&6882u16.to_be_bytes());
        let mut resp = Vec::new();
        resp.extend_from_slice(b"d1:t2:aa1:y1:e1:rd2:id20:");
        resp.extend_from_slice(&[0u8; 20]);
        resp.extend_from_slice(b"5:nodes");
        resp.extend_from_slice(format!("{}:", node.len()).as_bytes());
        resp.extend_from_slice(&node);
        resp.extend_from_slice(b"ee");
        let (peers, nodes, _) = parse_dht_response(&resp);
        assert!(peers.is_empty());
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].addr.port(), 6882);
    }

    #[test]
    fn test_parse_dht_response_depth_bomb_safe() {
        let bomb = vec![b'd'; 50_000];
        let (peers, nodes, _) = parse_dht_response(&bomb);
        assert!(peers.is_empty());
        assert!(nodes.is_empty());
    }

    #[tokio::test]
    async fn test_dht_client_get_peers() {
        use tokio::net::UdpSocket;

        // Mock DHT node that responds to get_peers with one peer.
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let (n, client_addr) = server.recv_from(&mut buf).await.unwrap();
            // Reply with the SAME transaction id the query carried
            // ("1:t2:" followed by the two tid bytes at the end).
            let query = &buf[..n];
            let tid_pos = query
                .windows(5)
                .rposition(|w| w == b"1:t2:")
                .expect("query carries t2:");
            let tid = [query[tid_pos + 5], query[tid_pos + 6]];
            let mut resp = Vec::new();
            resp.extend_from_slice(b"d1:t2:");
            resp.extend_from_slice(&tid);
            resp.extend_from_slice(b"1:y1:e1:rd2:id20:");
            resp.extend_from_slice(&[0u8; 20]);
            resp.extend_from_slice(b"6:valuesl6:");
            resp.extend_from_slice(&[10, 0, 0, 1, 0x1A, 0xE1]);
            resp.extend_from_slice(b"eee");
            server.send_to(&resp, client_addr).await.unwrap();
            let _ = n;
        });

        crate::tracker::set_allow_private_tracker_targets(true);
        let client = DhtClient::new(vec![server_addr]);
        let peers = client.get_peers(&[0xAA; 20]).await.unwrap();
        crate::tracker::set_allow_private_tracker_targets(false);
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].ip, "10.0.0.1");

        server_task.await.unwrap();
    }

    #[test]
    fn test_parse_compact_peers_ipv6() {
        let ip = Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888);
        let mut bytes = ip.octets().to_vec();
        bytes.extend_from_slice(&6881u16.to_be_bytes());
        let peers = parse_compact_peers(&bytes);
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].ip, ip.to_string());
        assert_eq!(peers[0].port, 6881);
    }

    #[test]
    fn test_parse_dht_response_nodes6() {
        let ip = Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888);
        let mut resp = b"d1:y1:r1:rd2:id20:".to_vec();
        resp.extend_from_slice(&[0u8; 20]);
        resp.extend_from_slice(b"6:nodes638:");
        resp.extend_from_slice(&[0x42u8; 20]);
        resp.extend_from_slice(&ip.octets());
        resp.extend_from_slice(&6881u16.to_be_bytes());
        resp.extend_from_slice(b"ee");
        let (_, nodes, _) = parse_dht_response(&resp);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].addr.ip().to_string(), ip.to_string());
        assert_eq!(nodes[0].addr.port(), 6881);
    }

    #[tokio::test]
    async fn test_get_peers_over_ipv6() {
        use tokio::net::UdpSocket;

        let Ok(server) = UdpSocket::bind("[::1]:0").await else {
            return;
        };
        if bind_dual_stack_udp().is_none() {
            return;
        }
        let server_addr = server.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let (n, client_addr) = server.recv_from(&mut buf).await.unwrap();
            let query = &buf[..n];
            let tid_pos = query
                .windows(5)
                .rposition(|w| w == b"1:t2:")
                .expect("query carries t2:");
            let tid = [query[tid_pos + 5], query[tid_pos + 6]];
            let ip = Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888);
            let mut resp = Vec::new();
            resp.extend_from_slice(b"d1:t2:");
            resp.extend_from_slice(&tid);
            resp.extend_from_slice(b"1:y1:r1:rd2:id20:");
            resp.extend_from_slice(&[0u8; 20]);
            resp.extend_from_slice(b"6:valuesl18:");
            resp.extend_from_slice(&ip.octets());
            resp.extend_from_slice(&6881u16.to_be_bytes());
            resp.extend_from_slice(b"eee");
            server.send_to(&resp, client_addr).await.unwrap();
        });

        let client = DhtClient::new(vec![server_addr]);
        let peers = client.get_peers(&[0xAA; 20]).await.unwrap();
        server_task.await.unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].ip, "2001:4860:4860::8888");
    }
}
