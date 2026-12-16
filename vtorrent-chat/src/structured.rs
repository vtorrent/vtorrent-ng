use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{ChatError, Result};
use crate::model::is_unsafe_alias_char;
use crate::wire::MAX_MESSAGE_BODY;

/// Current structured chat message version.
pub const CHAT_STRUCTURED_VERSION: u8 = 1;
/// Maximum UTF-8 bytes of a torrent thread name or trade thread label.
pub const MAX_THREAD_LABEL_BYTES: usize = 128;
/// Maximum ASCII bytes of a trade reference.
pub const MAX_TRADE_REFERENCE_BYTES: usize = 64;
/// Maximum UTF-8 bytes of a magnet card display name.
pub const MAX_MAGNET_NAME_BYTES: usize = 128;
/// Maximum UTF-8 bytes of a magnet URI.
pub const MAX_MAGNET_URI_BYTES: usize = 2048;

/// Identity of a thread, ignoring untrusted display labels.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ThreadKey {
    Torrent(String),
    Trade(String),
}

/// Reference to a torrent or public trade discussion thread.
#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ThreadRef {
    Torrent {
        info_hash: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    Trade {
        reference: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
}

impl ThreadRef {
    /// Validate bounds and character safety of this thread reference.
    pub fn validate(&self) -> Result<()> {
        match self {
            ThreadRef::Torrent { info_hash, name } => {
                validate_info_hash(info_hash)?;
                if let Some(name) = name {
                    validate_safe_text(name, MAX_THREAD_LABEL_BYTES)?;
                }
            }
            ThreadRef::Trade { reference, label } => {
                validate_reference(reference)?;
                if let Some(label) = label {
                    validate_safe_text(label, MAX_THREAD_LABEL_BYTES)?;
                }
            }
        }
        Ok(())
    }

    /// Whether two references point at the same thread, ignoring labels.
    pub fn same_thread(&self, other: &Self) -> bool {
        self.key() == other.key()
    }

    /// Untrusted display label, if present.
    pub fn label(&self) -> Option<&str> {
        match self {
            ThreadRef::Torrent { name, .. } => name.as_deref(),
            ThreadRef::Trade { label, .. } => label.as_deref(),
        }
    }

    pub(crate) fn key(&self) -> ThreadKey {
        match self {
            ThreadRef::Torrent { .. } => ThreadKey::Torrent(self.identifier().to_string()),
            ThreadRef::Trade { .. } => ThreadKey::Trade(self.identifier().to_string()),
        }
    }

    pub(crate) fn identifier(&self) -> &str {
        match self {
            ThreadRef::Torrent { info_hash, .. } => info_hash,
            ThreadRef::Trade { reference, .. } => reference,
        }
    }
}

impl PartialEq for ThreadRef {
    fn eq(&self, other: &Self) -> bool {
        self.same_thread(other)
    }
}

impl Eq for ThreadRef {}

impl fmt::Debug for ThreadRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ThreadRef::Torrent { info_hash, name } => f
                .debug_struct("Torrent")
                .field("info_hash", info_hash)
                .field("name", &name.as_ref().map(|_| "[REDACTED]"))
                .finish(),
            ThreadRef::Trade { reference, label } => f
                .debug_struct("Trade")
                .field("reference", reference)
                .field("label", &label.as_ref().map(|_| "[REDACTED]"))
                .finish(),
        }
    }
}

impl<'de> Deserialize<'de> for ThreadRef {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let map = value
            .as_object()
            .ok_or_else(|| D::Error::custom("thread reference must be an object"))?;
        let kind = map
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| D::Error::custom("thread reference is missing `kind`"))?;
        match kind {
            "torrent" => {
                reject_unknown_fields(map, &["kind", "info_hash", "name"], "thread reference")?;
                let info_hash = required_string(map, "info_hash")?;
                let name = optional_string(map, "name")?;
                Ok(ThreadRef::Torrent { info_hash, name })
            }
            "trade" => {
                reject_unknown_fields(map, &["kind", "reference", "label"], "thread reference")?;
                let reference = required_string(map, "reference")?;
                let label = optional_string(map, "label")?;
                Ok(ThreadRef::Trade { reference, label })
            }
            _ => Err(D::Error::custom(format!(
                "unknown thread reference kind {kind:?}"
            ))),
        }
    }
}

fn reject_unknown_fields<E: serde::de::Error>(
    map: &serde_json::Map<String, serde_json::Value>,
    allowed: &[&str],
    subject: &str,
) -> std::result::Result<(), E> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(E::custom(format!("unknown {subject} field `{key}`")));
        }
    }
    Ok(())
}

fn required_string<E: serde::de::Error>(
    map: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> std::result::Result<String, E> {
    map.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| E::custom(format!("thread reference is missing `{key}`")))
}

fn optional_string<E: serde::de::Error>(
    map: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> std::result::Result<Option<String>, E> {
    match map.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(E::custom(format!(
            "thread reference field `{key}` must be a string"
        ))),
    }
}

/// A bounded magnet card shared inside a structured chat message.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MagnetCard {
    pub info_hash: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_size: Option<u64>,
    pub magnet: String,
}

impl MagnetCard {
    /// Validate hash, name, and magnet URI bounds and consistency.
    pub fn validate(&self) -> Result<()> {
        validate_info_hash(&self.info_hash)?;
        if self.name.is_empty() {
            return Err(ChatError::Serialization("magnet name is empty".into()));
        }
        validate_safe_text(&self.name, MAX_MAGNET_NAME_BYTES)?;
        validate_magnet(&self.magnet, &self.info_hash)?;
        Ok(())
    }
}

impl fmt::Debug for MagnetCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MagnetCard")
            .field("info_hash", &self.info_hash)
            .field("name", &"[REDACTED]")
            .field("total_size", &self.total_size)
            .field("magnet", &"[REDACTED]")
            .finish()
    }
}

/// Versioned structured chat payload carried on a flagged message frame.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StructuredMessage {
    pub version: u8,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<ThreadRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnet: Option<MagnetCard>,
}

impl StructuredMessage {
    /// Build a structured message at the current protocol version.
    pub fn new(
        text: impl Into<String>,
        thread: Option<ThreadRef>,
        magnet: Option<MagnetCard>,
    ) -> Self {
        Self {
            version: CHAT_STRUCTURED_VERSION,
            text: text.into(),
            thread,
            magnet,
        }
    }

    /// Validate version, presence, and cross-field consistency.
    pub fn validate(&self) -> Result<()> {
        if self.version != CHAT_STRUCTURED_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported structured chat version {}",
                self.version
            )));
        }
        if self.thread.is_none() && self.magnet.is_none() {
            return Err(ChatError::Serialization(
                "structured chat message has no thread or magnet".into(),
            ));
        }
        if self.text.is_empty() && self.magnet.is_none() {
            return Err(ChatError::Serialization(
                "structured chat message text is empty without a magnet".into(),
            ));
        }
        if let Some(thread) = &self.thread {
            thread.validate()?;
        }
        if let Some(magnet) = &self.magnet {
            magnet.validate()?;
        }
        if let (Some(ThreadRef::Torrent { info_hash, .. }), Some(magnet)) =
            (&self.thread, &self.magnet)
        {
            if info_hash != &magnet.info_hash {
                return Err(ChatError::Serialization(
                    "torrent thread and magnet info hash mismatch".into(),
                ));
            }
        }
        Ok(())
    }

    /// Serialize and bound this message's wire JSON.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_MESSAGE_BODY {
            return Err(ChatError::Serialization(format!(
                "structured chat message exceeds {MAX_MESSAGE_BODY} bytes"
            )));
        }
        Ok(bytes)
    }

    /// Decode, bound, fully consume, and validate a structured message.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() || bytes.len() > MAX_MESSAGE_BODY {
            return Err(ChatError::Serialization(format!(
                "structured chat message must be 1..={MAX_MESSAGE_BODY} bytes"
            )));
        }
        let mut de = serde_json::Deserializer::from_slice(bytes);
        let message = StructuredMessage::deserialize(&mut de)?;
        de.end().map_err(|_| {
            ChatError::Serialization("trailing bytes in structured chat message".into())
        })?;
        message.validate()?;
        Ok(message)
    }
}

impl fmt::Debug for StructuredMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StructuredMessage")
            .field("version", &self.version)
            .field("text", &"[REDACTED]")
            .field("thread", &self.thread)
            .field("magnet", &self.magnet)
            .finish()
    }
}

/// Summary of a thread's newest activity, without any message body.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ThreadSummary {
    pub thread: ThreadRef,
    pub last_message_at: u64,
}

/// Filter selecting the main thread or a specific thread.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum ThreadFilter {
    All,
    Main,
    Thread { thread: ThreadRef },
}

impl<'de> Deserialize<'de> for ThreadFilter {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let map = value
            .as_object()
            .ok_or_else(|| D::Error::custom("thread filter must be an object"))?;
        let scope = map
            .get("scope")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| D::Error::custom("thread filter is missing `scope`"))?;
        match scope {
            "all" => {
                reject_unknown_fields(map, &["scope"], "thread filter")?;
                Ok(ThreadFilter::All)
            }
            "main" => {
                reject_unknown_fields(map, &["scope"], "thread filter")?;
                Ok(ThreadFilter::Main)
            }
            "thread" => {
                reject_unknown_fields(map, &["scope", "thread"], "thread filter")?;
                let thread_value = map
                    .get("thread")
                    .ok_or_else(|| D::Error::custom("thread filter is missing `thread`"))?;
                let thread: ThreadRef = serde_json::from_value(thread_value.clone())
                    .map_err(|error| D::Error::custom(error.to_string()))?;
                Ok(ThreadFilter::Thread { thread })
            }
            _ => Err(D::Error::custom(format!(
                "unknown thread filter scope {scope:?}"
            ))),
        }
    }
}

impl ThreadFilter {
    /// Validate the referenced thread, if any.
    pub fn validate(&self) -> Result<()> {
        if let ThreadFilter::Thread { thread } = self {
            thread.validate()?;
        }
        Ok(())
    }

    /// Whether this filter selects a message with the given thread.
    pub fn matches(&self, thread: Option<&ThreadRef>) -> bool {
        match self {
            ThreadFilter::All => true,
            ThreadFilter::Main => thread.is_none(),
            ThreadFilter::Thread { thread: target } => {
                thread.is_some_and(|value| value.same_thread(target))
            }
        }
    }
}

fn validate_info_hash(info_hash: &str) -> Result<()> {
    let valid = info_hash.len() == 40
        && info_hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
    if !valid {
        return Err(ChatError::Serialization(
            "info hash must be 40 lowercase hex characters".into(),
        ));
    }
    Ok(())
}

fn validate_safe_text(value: &str, max_bytes: usize) -> Result<()> {
    if value.len() > max_bytes {
        return Err(ChatError::Serialization(format!(
            "text exceeds {max_bytes} bytes"
        )));
    }
    if value.chars().any(is_unsafe_alias_char) {
        return Err(ChatError::Serialization(
            "text contains unsafe characters".into(),
        ));
    }
    Ok(())
}

fn validate_reference(reference: &str) -> Result<()> {
    let valid = !reference.is_empty()
        && reference.len() <= MAX_TRADE_REFERENCE_BYTES
        && reference
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'.' | b'-'));
    if !valid {
        return Err(ChatError::Serialization(
            "trade reference must be 1..=64 ASCII characters from [A-Za-z0-9:_.-]".into(),
        ));
    }
    Ok(())
}

fn validate_magnet(magnet: &str, info_hash: &str) -> Result<()> {
    if magnet.is_empty() || magnet.len() > MAX_MAGNET_URI_BYTES {
        return Err(ChatError::Serialization(format!(
            "magnet URI must be 1..={MAX_MAGNET_URI_BYTES} bytes"
        )));
    }
    if magnet
        .chars()
        .any(|value| value.is_control() || value.is_whitespace())
    {
        return Err(ChatError::Serialization(
            "magnet URI contains whitespace or control characters".into(),
        ));
    }
    if !magnet.starts_with("magnet:?") {
        return Err(ChatError::Serialization(
            "magnet URI must start with `magnet:?`".into(),
        ));
    }
    let raw = &magnet["magnet:?".len()..];
    let mut has_xt = false;
    for parameter in raw.split('&') {
        let Some((key, value)) = parameter.split_once('=') else {
            return Err(ChatError::Serialization(
                "magnet URI parameter is missing `=`".into(),
            ));
        };
        if key == "xt" {
            let prefix = "urn:btih:";
            let Some(hex_part) = value.strip_prefix(prefix) else {
                return Err(ChatError::Serialization(
                    "magnet xt parameter must be `urn:btih:<40 hex>`".into(),
                ));
            };
            if hex_part.len() != 40 || !hex_part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(ChatError::Serialization(
                    "magnet xt parameter must be `urn:btih:<40 hex>`".into(),
                ));
            }
            if !hex_part.eq_ignore_ascii_case(info_hash) {
                return Err(ChatError::Serialization(
                    "magnet xt parameter does not match info hash".into(),
                ));
            }
            has_xt = true;
        }
    }
    if !has_xt {
        return Err(ChatError::Serialization(
            "magnet URI is missing an xt parameter".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash() -> String {
        "ab".repeat(20)
    }

    fn magnet_uri(info_hash: &str) -> String {
        format!("magnet:?xt=urn:btih:{info_hash}&dn=Linux%20ISO")
    }

    fn assert_reject(value: serde_json::Value) {
        let bytes = serde_json::to_vec(&value).unwrap();
        assert!(
            StructuredMessage::decode(&bytes).is_err(),
            "expected rejection for {value}"
        );
    }

    #[test]
    fn structured_round_trips_and_honors_exact_bounds() {
        let hash = hash();
        let torrent = ThreadRef::Torrent {
            info_hash: hash.clone(),
            name: Some("n".repeat(MAX_THREAD_LABEL_BYTES)),
        };
        torrent.validate().unwrap();
        let trade = ThreadRef::Trade {
            reference: "r".repeat(MAX_TRADE_REFERENCE_BYTES),
            label: Some("l".repeat(MAX_THREAD_LABEL_BYTES)),
        };
        trade.validate().unwrap();

        let prefix = format!("magnet:?xt=urn:btih:{hash}&tr=");
        let max_magnet = format!(
            "{prefix}{}",
            "x".repeat(MAX_MAGNET_URI_BYTES - prefix.len())
        );
        assert_eq!(max_magnet.len(), MAX_MAGNET_URI_BYTES);
        let card = MagnetCard {
            info_hash: hash.clone(),
            name: "Linux ISO".to_string(),
            total_size: Some(1234),
            magnet: max_magnet,
        };
        card.validate().unwrap();

        for message in [
            StructuredMessage::new("hello", Some(torrent.clone()), None),
            StructuredMessage::new("", None, Some(card.clone())),
            StructuredMessage::new("trade", Some(trade.clone()), None),
        ] {
            let encoded = message.encode().unwrap();
            assert!(encoded.len() <= MAX_MESSAGE_BODY);
            assert_eq!(StructuredMessage::decode(&encoded).unwrap(), message);
        }
    }

    #[test]
    fn thread_identity_ignores_labels() {
        let a = ThreadRef::Torrent {
            info_hash: hash(),
            name: Some("A".to_string()),
        };
        let b = ThreadRef::Torrent {
            info_hash: hash(),
            name: Some("B".to_string()),
        };
        assert!(a.same_thread(&b));
        assert_eq!(a, b);

        let c = ThreadRef::Trade {
            reference: "ref-1".to_string(),
            label: Some("one".to_string()),
        };
        let d = ThreadRef::Trade {
            reference: "ref-1".to_string(),
            label: Some("two".to_string()),
        };
        assert!(c.same_thread(&d));
        assert_eq!(c, d);

        assert_ne!(
            a,
            ThreadRef::Torrent {
                info_hash: "cd".repeat(20),
                name: None
            }
        );
        assert_ne!(
            c,
            ThreadRef::Trade {
                reference: "ref-2".to_string(),
                label: None
            }
        );
        assert_ne!(a, c);
    }

    #[test]
    fn structured_decode_rejects_invalid_shapes() {
        let hash = hash();
        let other_hash = "cd".repeat(20);

        assert_reject(serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "torrent", "info_hash": hash},
            "bogus": true,
        }));
        assert_reject(serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "torrent", "info_hash": hash, "bogus": true},
        }));
        assert_reject(serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "trade", "reference": "ref-1", "bogus": true},
        }));

        let mut trailing = StructuredMessage::new(
            "hi",
            Some(ThreadRef::Torrent {
                info_hash: hash.clone(),
                name: None,
            }),
            None,
        )
        .encode()
        .unwrap();
        trailing.extend_from_slice(b"{}");
        assert!(StructuredMessage::decode(&trailing).is_err());

        assert_reject(serde_json::json!({
            "version": 2, "text": "hi",
            "thread": {"kind": "torrent", "info_hash": hash},
        }));

        assert!(StructuredMessage::decode(&[]).is_err());
        assert!(StructuredMessage::decode(&vec![b' '; MAX_MESSAGE_BODY + 1]).is_err());

        assert_reject(serde_json::json!({"version": 1, "text": "hi"}));

        assert_reject(serde_json::json!({
            "version": 1, "text": "",
            "thread": {"kind": "torrent", "info_hash": hash},
        }));

        assert_reject(serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "torrent", "info_hash": hash},
            "magnet": {"info_hash": other_hash, "name": "x", "magnet": magnet_uri(&other_hash)},
        }));

        assert_reject(serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "torrent", "info_hash": hash, "name": "spoof\u{202E}txt"},
        }));
        assert_reject(serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "trade", "reference": "ref-1", "label": "bad\u{7}label"},
        }));

        assert_reject(serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "trade", "reference": "bad ref"},
        }));
        assert_reject(serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "trade", "reference": "r".repeat(MAX_TRADE_REFERENCE_BYTES + 1)},
        }));

        assert_reject(serde_json::json!({
            "version": 1,
            "magnet": {"info_hash": hash, "name": "x", "magnet": "magnet:?dn=foo"},
        }));
        assert_reject(serde_json::json!({
            "version": 1,
            "magnet": {"info_hash": hash, "name": "x", "magnet": magnet_uri(&other_hash)},
        }));
        assert_reject(serde_json::json!({
            "version": 1,
            "magnet": {"info_hash": hash, "name": "x", "magnet": format!("magnet:?xt=urn:btih:{hash}&dn=foo bar")},
        }));
        assert_reject(serde_json::json!({
            "version": 1,
            "magnet": {"info_hash": hash, "name": "x", "magnet": format!("magnet:?xt=urn:btih:{hash}&tr={}", "x".repeat(2048))},
        }));
    }

    #[test]
    fn thread_filter_rejects_unknown_fields_and_preserves_wire_shape() {
        let hash = hash();
        let thread = serde_json::json!({"kind": "torrent", "info_hash": hash});
        for value in [
            serde_json::json!({"scope": "all", "bogus": 1}),
            serde_json::json!({"scope": "main", "bogus": 1}),
            serde_json::json!({"scope": "thread", "thread": thread, "bogus": 1}),
            serde_json::json!({"scope": "thread"}),
            serde_json::json!({"scope": "thread", "thread": {
                "kind": "torrent", "info_hash": hash, "bogus": true
            }}),
            serde_json::json!({"scope": "other"}),
            serde_json::json!({"scope": 1}),
            serde_json::json!({}),
        ] {
            assert!(
                serde_json::from_value::<ThreadFilter>(value.clone()).is_err(),
                "expected rejection for {value}"
            );
        }

        assert_eq!(
            serde_json::to_value(ThreadFilter::All).unwrap(),
            serde_json::json!({"scope": "all"})
        );
        assert_eq!(
            serde_json::to_value(ThreadFilter::Main).unwrap(),
            serde_json::json!({"scope": "main"})
        );
        let filter = ThreadFilter::Thread {
            thread: ThreadRef::Torrent {
                info_hash: hash.clone(),
                name: Some("Linux ISO".into()),
            },
        };
        assert_eq!(
            serde_json::to_value(&filter).unwrap(),
            serde_json::json!({
                "scope": "thread",
                "thread": {"kind": "torrent", "info_hash": hash, "name": "Linux ISO"},
            })
        );
        let parsed: ThreadFilter = serde_json::from_value(serde_json::json!({
            "scope": "thread",
            "thread": {"kind": "torrent", "info_hash": hash, "name": "Ignored Label"},
        }))
        .unwrap();
        assert_eq!(parsed, filter);
        assert_eq!(
            serde_json::from_value::<ThreadFilter>(serde_json::json!({"scope": "all"})).unwrap(),
            ThreadFilter::All
        );
        assert_eq!(
            serde_json::from_value::<ThreadFilter>(serde_json::json!({"scope": "main"})).unwrap(),
            ThreadFilter::Main
        );
    }

    #[test]
    fn thread_summary_and_magnet_card_serialize_snake_case_fields() {
        let hash = hash();
        let summary = ThreadSummary {
            thread: ThreadRef::Trade {
                reference: "order-1".into(),
                label: Some("VTR/BTC".into()),
            },
            last_message_at: 123,
        };
        assert_eq!(
            serde_json::to_value(&summary).unwrap(),
            serde_json::json!({
                "thread": {"kind": "trade", "reference": "order-1", "label": "VTR/BTC"},
                "last_message_at": 123,
            })
        );
        assert_eq!(
            serde_json::from_value::<ThreadSummary>(serde_json::json!({
                "thread": {"kind": "torrent", "info_hash": hash},
                "last_message_at": 456,
            }))
            .unwrap(),
            ThreadSummary {
                thread: ThreadRef::Torrent {
                    info_hash: hash.clone(),
                    name: None,
                },
                last_message_at: 456,
            }
        );

        let card = MagnetCard {
            info_hash: hash.clone(),
            name: "Linux ISO".into(),
            total_size: Some(1234),
            magnet: magnet_uri(&hash),
        };
        assert_eq!(
            serde_json::to_value(&card).unwrap(),
            serde_json::json!({
                "info_hash": hash,
                "name": "Linux ISO",
                "total_size": 1234,
                "magnet": magnet_uri(&hash),
            })
        );
        let without_size = MagnetCard {
            total_size: None,
            ..card
        };
        assert_eq!(
            serde_json::to_value(&without_size).unwrap(),
            serde_json::json!({
                "info_hash": hash,
                "name": "Linux ISO",
                "magnet": magnet_uri(&hash),
            })
        );
    }

    #[test]
    fn magnet_validation_accepts_case_insensitive_matching_xt() {
        let lower = hash();
        let upper = "AB".repeat(20);

        let bad_field = MagnetCard {
            info_hash: upper.clone(),
            name: "x".to_string(),
            total_size: None,
            magnet: format!("magnet:?xt=urn:btih:{upper}&dn=x"),
        };
        assert!(bad_field.validate().is_err());

        let card = MagnetCard {
            info_hash: lower.clone(),
            name: "x".to_string(),
            total_size: None,
            magnet: format!("magnet:?xt=urn:btih:{upper}&dn=x"),
        };
        card.validate().unwrap();

        let multi = MagnetCard {
            info_hash: lower.clone(),
            name: "x".to_string(),
            total_size: None,
            magnet: format!("magnet:?xt=urn:btih:{lower}&xt=urn:btih:{upper}&dn=x"),
        };
        multi.validate().unwrap();

        let other = "cd".repeat(20);
        let mismatch = MagnetCard {
            info_hash: lower.clone(),
            name: "x".to_string(),
            total_size: None,
            magnet: format!("magnet:?xt=urn:btih:{lower}&xt=urn:btih:{other}&dn=x"),
        };
        assert!(mismatch.validate().is_err());

        let no_prefix = MagnetCard {
            info_hash: lower.clone(),
            name: "x".to_string(),
            total_size: None,
            magnet: format!("xt=urn:btih:{lower}"),
        };
        assert!(no_prefix.validate().is_err());
    }

    #[test]
    fn debug_output_redacts_structured_content() {
        let hash = hash();
        let name = "Secret Name";
        let label = "Secret Label";
        let text = "secret text";
        let uri = "magnet:?xt=urn:btih:abababababababababababababababababababab&dn=secret";

        let torrent = ThreadRef::Torrent {
            info_hash: hash.clone(),
            name: Some(name.to_string()),
        };
        let torrent_debug = format!("{torrent:?}");
        assert!(!torrent_debug.contains(name));
        assert!(torrent_debug.contains("REDACTED"));

        let trade = ThreadRef::Trade {
            reference: "ref-1".to_string(),
            label: Some(label.to_string()),
        };
        let trade_debug = format!("{trade:?}");
        assert!(!trade_debug.contains(label));
        assert!(trade_debug.contains("REDACTED"));

        let card = MagnetCard {
            info_hash: hash.clone(),
            name: name.to_string(),
            total_size: None,
            magnet: uri.to_string(),
        };
        let card_debug = format!("{card:?}");
        assert!(!card_debug.contains(name));
        assert!(!card_debug.contains("magnet:?"));
        assert!(card_debug.contains("REDACTED"));

        let message = StructuredMessage::new(text, Some(torrent), Some(card));
        let message_debug = format!("{message:?}");
        assert!(!message_debug.contains(text));
        assert!(!message_debug.contains(name));
        assert!(!message_debug.contains("magnet:?"));
        assert!(message_debug.contains("REDACTED"));
    }
}
