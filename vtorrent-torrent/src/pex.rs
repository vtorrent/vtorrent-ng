//! BEP-11 peer exchange (`ut_pex`).
//!
//! Peers send compact lists of addresses they know. The engine validates each
//! address with the same public-target policy used for tracker peers, bounds
//! the set, and feeds new addresses into the peer supervisor.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use serde_bencode::value::Value;

use crate::error::{Result, TorrentError};

/// Extension-message id this client advertises for inbound PEX.
pub const OUR_PEX_ID: u8 = 4;

/// Bound one message and the total decoded list so a peer cannot flood the
/// engine with addresses.
const MAX_ADDRESSES_PER_MESSAGE: usize = 50;
const MAX_DECODED_ADDRESSES: usize = 200;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PexMessage {
    pub added: Vec<SocketAddr>,
    pub dropped: Vec<SocketAddr>,
}

/// Build a `ut_pex` payload. Flags are omitted; the message only needs the
/// compact address lists.
pub fn encode(added: &[SocketAddr], dropped: &[SocketAddr]) -> Vec<u8> {
    let mut added4 = Vec::new();
    let mut added6 = Vec::new();
    let mut dropped4 = Vec::new();
    let mut dropped6 = Vec::new();
    for address in added.iter().take(MAX_ADDRESSES_PER_MESSAGE) {
        push_compact(address, &mut added4, &mut added6);
    }
    for address in dropped.iter().take(MAX_ADDRESSES_PER_MESSAGE) {
        push_compact(address, &mut dropped4, &mut dropped6);
    }

    let mut dict = std::collections::HashMap::new();
    if !added4.is_empty() {
        dict.insert(b"added".to_vec(), Value::Bytes(added4));
    }
    if !dropped4.is_empty() {
        dict.insert(b"dropped".to_vec(), Value::Bytes(dropped4));
    }
    if !added6.is_empty() {
        dict.insert(b"added6".to_vec(), Value::Bytes(added6));
    }
    if !dropped6.is_empty() {
        dict.insert(b"dropped6".to_vec(), Value::Bytes(dropped6));
    }
    if dict.is_empty() {
        return Vec::new();
    }
    serde_bencode::to_bytes(&Value::Dict(dict)).unwrap_or_default()
}

/// Parse a `ut_pex` payload. Unknown keys and flag lists are ignored;
/// incomplete trailing records are discarded.
pub fn decode(payload: &[u8]) -> Result<PexMessage> {
    let value: Value = crate::bencode_guard::parse_untrusted(payload)
        .ok_or_else(|| TorrentError::PeerWireError("PEX: bencode nesting too deep".into()))?
        .map_err(TorrentError::PeerWireError)?;
    let Value::Dict(dict) = value else {
        return Err(TorrentError::PeerWireError(
            "PEX: payload is not a dict".into(),
        ));
    };

    let mut message = PexMessage::default();
    if let Some(Value::Bytes(bytes)) = dict.get(b"added".as_slice()) {
        message.added.extend(parse_compact(bytes, false));
    }
    if let Some(Value::Bytes(bytes)) = dict.get(b"added6".as_slice()) {
        message.added.extend(parse_compact(bytes, true));
    }
    if let Some(Value::Bytes(bytes)) = dict.get(b"dropped".as_slice()) {
        message.dropped.extend(parse_compact(bytes, false));
    }
    if let Some(Value::Bytes(bytes)) = dict.get(b"dropped6".as_slice()) {
        message.dropped.extend(parse_compact(bytes, true));
    }
    message.added.truncate(MAX_DECODED_ADDRESSES);
    let remaining = MAX_DECODED_ADDRESSES.saturating_sub(message.added.len());
    message.dropped.truncate(remaining);
    Ok(message)
}

fn push_compact(address: &SocketAddr, v4: &mut Vec<u8>, v6: &mut Vec<u8>) {
    match address.ip() {
        IpAddr::V4(ip) => {
            v4.extend_from_slice(&ip.octets());
            v4.extend_from_slice(&address.port().to_be_bytes());
        }
        IpAddr::V6(ip) => {
            v6.extend_from_slice(&ip.octets());
            v6.extend_from_slice(&address.port().to_be_bytes());
        }
    }
}

fn parse_compact(bytes: &[u8], ipv6: bool) -> Vec<SocketAddr> {
    let width = if ipv6 { 18 } else { 6 };
    let mut addresses = Vec::new();
    let mut offset = 0;
    while offset + width <= bytes.len() {
        let port = u16::from_be_bytes([bytes[offset + width - 2], bytes[offset + width - 1]]);
        if port != 0 {
            let ip = if ipv6 {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&bytes[offset..offset + 16]);
                IpAddr::V6(Ipv6Addr::from(octets))
            } else {
                IpAddr::V4(Ipv4Addr::new(
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    bytes[offset + 3],
                ))
            };
            addresses.push(SocketAddr::new(ip, port));
        }
        offset += width;
    }
    addresses
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_ipv4_and_ipv6_addresses() {
        let added = vec![
            "1.2.3.4:6881".parse().unwrap(),
            "[2001:db8::1]:6882".parse().unwrap(),
        ];
        let payload = encode(&added, &[]);
        let decoded = decode(&payload).unwrap();
        assert_eq!(decoded.added, added);
        assert!(decoded.dropped.is_empty());
    }

    #[test]
    fn round_trips_dropped_addresses() {
        let dropped = vec!["8.8.8.8:51413".parse().unwrap()];
        let payload = encode(&[], &dropped);
        let decoded = decode(&payload).unwrap();
        assert!(decoded.added.is_empty());
        assert_eq!(decoded.dropped, dropped);
    }

    #[test]
    fn ignores_flags_and_truncated_trailing_records() {
        let mut dict = std::collections::HashMap::new();
        dict.insert(
            b"added".to_vec(),
            Value::Bytes(vec![1, 2, 3, 4, 0x1a, 0xe1, 9]),
        );
        dict.insert(b"added.f".to_vec(), Value::Bytes(vec![0]));
        let payload = serde_bencode::to_bytes(&Value::Dict(dict)).unwrap();
        let decoded = decode(&payload).unwrap();
        assert_eq!(decoded.added, vec!["1.2.3.4:6881".parse().unwrap()]);
    }

    #[test]
    fn skips_zero_ports_and_non_dict_payloads() {
        let mut dict = std::collections::HashMap::new();
        dict.insert(
            b"added6".to_vec(),
            Value::Bytes({
                let mut bytes = Ipv6Addr::LOCALHOST.octets().to_vec();
                bytes.extend_from_slice(&0u16.to_be_bytes());
                bytes
            }),
        );
        let payload = serde_bencode::to_bytes(&Value::Dict(dict)).unwrap();
        assert!(decode(&payload).unwrap().added.is_empty());
        assert!(decode(b"i42e").is_err());
    }
}
