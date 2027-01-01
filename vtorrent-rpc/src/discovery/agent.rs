use super::{Grant, Key, Listing, Record, Seed, Settings};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::net::SocketAddr;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use vtorrent_node::block::Block;
use vtorrent_node::node::discovery::Link;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Publisher,
    Receiver,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyDto {
    pub block: String,
    pub tx: String,
    pub hash: String,
    pub size: u64,
}

impl KeyDto {
    pub(crate) fn from_key(key: Key) -> Self {
        Self {
            block: hex::encode(key.block),
            tx: hex::encode(key.tx),
            hash: hex::encode(key.hash),
            size: key.size,
        }
    }
    pub(crate) fn to_key(&self) -> Result<Key, String> {
        let mut block = [0u8; 32];
        let mut tx = [0u8; 32];
        let mut hash = [0u8; 20];
        hex::decode_to_slice(&self.block, &mut block).map_err(|_| "invalid key block")?;
        hex::decode_to_slice(&self.tx, &mut tx).map_err(|_| "invalid key tx")?;
        hex::decode_to_slice(&self.hash, &mut hash).map_err(|_| "invalid key hash")?;
        Ok(Key {
            block,
            tx,
            hash,
            size: self.size,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GrantDto {
    pub key: KeyDto,
    pub until: u64,
    pub generation: String,
}

impl GrantDto {
    pub(crate) fn from_grant(grant: Grant) -> Self {
        let (key, until, generation) = grant.parts();
        Self {
            key: KeyDto::from_key(key),
            until,
            generation: format!("{generation:032x}"),
        }
    }
    pub(crate) fn to_grant(&self) -> Result<Grant, String> {
        let key = self.key.to_key()?;
        let generation =
            u128::from_str_radix(&self.generation, 16).map_err(|_| "invalid grant generation")?;
        Ok(Grant::from_parts(key, self.until, generation))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkDto {
    pub peer: String,
    pub generation: u64,
}

impl LinkDto {
    pub fn from_link(link: Link) -> Self {
        Self {
            peer: hex::encode(link.0),
            generation: link.generation_raw(),
        }
    }
    pub fn to_link(&self) -> Result<Link, String> {
        let mut peer = [0u8; 32];
        hex::decode_to_slice(&self.peer, &mut peer).map_err(|_| "invalid link peer")?;
        Ok(Link::from_parts(peer, self.generation))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordDto {
    pub block: String,
    pub tx: String,
    pub raw: String,
}

impl RecordDto {
    pub(crate) fn from_record(record: &Record) -> Self {
        Self {
            block: hex::encode(record.block),
            tx: hex::encode(record.tx),
            raw: hex::encode(&record.raw),
        }
    }
    pub(crate) fn to_record(&self) -> Result<Record, String> {
        let mut block = [0u8; 32];
        let mut tx = [0u8; 32];
        hex::decode_to_slice(&self.block, &mut block).map_err(|_| "invalid record block")?;
        hex::decode_to_slice(&self.tx, &mut tx).map_err(|_| "invalid record tx")?;
        let raw = hex::decode(&self.raw).map_err(|_| "invalid record raw")?;
        Ok(Record { block, tx, raw })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordEntry {
    pub record: RecordDto,
    pub consent: ConsentDto,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsentDto {
    pub key: KeyDto,
    pub session_id: String,
    pub activation: [u8; 16],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutputDto {
    pub script: String,
    pub value: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MempoolTxDto {
    pub txid: String,
    pub outputs: Vec<OutputDto>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SeedDto {
    pub listing: Listing,
    pub session_id: String,
    pub files: Vec<String>,
    pub enabled: bool,
}

impl From<Seed> for SeedDto {
    fn from(seed: Seed) -> Self {
        Self {
            listing: seed.listing,
            session_id: seed.session_id,
            files: seed.files,
            enabled: seed.enabled,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncentiveAccountDto {
    pub address: String,
    pub last_confirmed_payment: Option<String>,
    pub total_paid_satoshis: u64,
    pub unpaid_satoshis: u64,
    pub pending_payment: bool,
    pub payment_in_flight: bool,
    pub receipt_observed: bool,
    pub settled_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionDto {
    pub id: String,
    pub info_hash: String,
    pub state: String,
    pub bytes_downloaded: u64,
    pub bytes_uploaded: u64,
    pub error: Option<String>,
    pub seeding: bool,
    pub incentive_accounts: Vec<IncentiveAccountDto>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub role: Role,
    pub pid: u32,
    pub wallet_address: Option<String>,
    pub wallet_unlocked: bool,
    pub node_id: String,
    pub udp_addr: String,
    pub tcp_addr: Option<String>,
    pub chain_height: u32,
    pub best_hash: String,
    pub mempool: Vec<MempoolTxDto>,
    pub available: bool,
    pub settings: Settings,
    pub generation: u64,
    pub suspended: bool,
    pub verified: Vec<Listing>,
    pub seeds: Vec<SeedDto>,
    pub sessions: Vec<SessionDto>,
    pub sent: u64,
    pub received: u64,
    pub drops: u64,
    pub last_failure: Option<String>,
    pub effective_download_rate: u64,
    pub effective_upload_rate: u64,
    pub download_dir: String,
    pub download_file_bytes: u64,
    pub inbound_seeding: bool,
    pub ledger_emitted_total: u64,
    pub retry_queue: usize,
    pub listing: Option<PublisherListingDto>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublisherListingDto {
    pub name: String,
    pub info_hash: String,
    pub size: u64,
    pub expected_sha256: String,
    pub session_id: String,
}

pub const LISTING_HEIGHT: u32 = 3;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(try_from = "u32")]
pub struct ReplayHeight(u32);

impl TryFrom<u32> for ReplayHeight {
    type Error = &'static str;

    fn try_from(height: u32) -> Result<Self, Self::Error> {
        if (1..=LISTING_HEIGHT).contains(&height) {
            Ok(Self(height))
        } else {
            Err("invalid fixture replay height")
        }
    }
}

impl ReplayHeight {
    pub fn get(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Request {
    Snapshot {
        file_name: Option<String>,
    },
    Mine {
        reward_address: String,
        amount: u64,
        include_mempool: bool,
    },
    AcceptBlock {
        block: String,
    },
    ReplayBlock {
        height: ReplayHeight,
    },
    PreparePublisherTorrent {
        name: String,
        size: usize,
    },
    Enroll {
        peer_id: String,
        addr: String,
    },
    Connect {
        peer_id: String,
        addr: String,
    },
    Link {
        peer_id: String,
    },
    Observed {
        link: LinkDto,
    },
    SendFrame {
        link: LinkDto,
        bytes: String,
        consents: Vec<ConsentDto>,
    },
    ReceiveFrame {
        link: LinkDto,
        expected: String,
        batch: bool,
        timeout_ms: u64,
    },
    PublisherRecords {
        capacity: usize,
        now: u64,
    },
    PublisherConsentsActive {
        consents: Vec<ConsentDto>,
    },
    PublisherConsentFor {
        key: KeyDto,
    },
    InsertVerified {
        records: Vec<RecordDto>,
        now: u64,
        expected_generation: u64,
    },
    ReceiverCheck {
        grant: GrantDto,
        expected_generation: u64,
        session: String,
        now: u64,
    },
    ReceiverCacheValid {
        grant: GrantDto,
        now: u64,
    },
    RetrySettlement {
        session: String,
    },
    CanonicalHas {
        key: KeyDto,
    },
    ExpireCache,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "result",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Response {
    Ok,
    Snapshot {
        snapshot: Box<Snapshot>,
    },
    Block {
        block: String,
        height: u32,
        hash: String,
    },
    Listing {
        listing: PublisherListingDto,
    },
    Link {
        link: Option<LinkDto>,
    },
    Addr {
        addr: Option<String>,
    },
    Records {
        records: Vec<RecordEntry>,
    },
    Bool {
        value: bool,
    },
    Count {
        value: usize,
    },
    Consent {
        consent: ConsentDto,
    },
    Error {
        error: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum CoordinatorRequest {
    Introduce {
        role: Role,
        session: String,
        grant: GrantDto,
    },
    Eligibility {
        role: Role,
        session: String,
        introduction: [u8; 16],
        grant: GrantDto,
        key: KeyDto,
        seed_id: String,
        seed_udp_addr: String,
        seed_tcp_addr: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "result",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum CoordinatorReply {
    Introduction {
        introduction: [u8; 16],
        seed_id: String,
        seed_udp_addr: String,
        seed_tcp_addr: String,
        hash: String,
    },
    Eligible {
        allowed: bool,
    },
    Error {
        error: String,
    },
}

pub fn parse_addr(value: &str) -> Result<SocketAddr, String> {
    value
        .parse()
        .map_err(|_| "invalid fixture socket address".into())
}

pub fn parse_identity(value: &str) -> Result<[u8; 32], String> {
    let mut id = [0u8; 32];
    hex::decode_to_slice(value, &mut id).map_err(|_| "invalid fixture identity")?;
    Ok(id)
}

pub fn encode_block(block: &Block) -> Result<String, String> {
    bincode::serialize(block)
        .map(hex::encode)
        .map_err(|_| "could not encode fixture block".into())
}

pub fn decode_block(value: &str) -> Result<Block, String> {
    let bytes = hex::decode(value).map_err(|_| "invalid fixture block encoding")?;
    bincode::deserialize(&bytes).map_err(|_| "invalid fixture block".into())
}

pub async fn write_json_line<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .await
        .map_err(|error| error.to_string())?;
    writer.flush().await.map_err(|error| error.to_string())
}

pub async fn read_json_line<R: AsyncBufRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<T, String> {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .await
        .map_err(|error| error.to_string())?;
    if n == 0 || line.len() > 8 * 1024 * 1024 {
        return Err("invalid fixture message".into());
    }
    serde_json::from_str(&line).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Key {
        Key {
            block: [1; 32],
            tx: [2; 32],
            hash: [3; 20],
            size: 4096,
        }
    }

    #[test]
    fn fixture_dto_round_trips_and_rejects_malformed_values() {
        let key = key();
        let key_dto = KeyDto::from_key(key);
        assert_eq!(key_dto.to_key().unwrap(), key);
        let mut grant_dto = GrantDto::from_grant(Grant::from_parts(key, 99, 0x1234));
        assert_eq!(grant_dto.to_grant().unwrap().parts(), (key, 99, 0x1234));
        grant_dto.generation = "not-hex".into();
        assert!(grant_dto.to_grant().is_err());

        let record = Record {
            block: [4; 32],
            tx: [5; 32],
            raw: vec![6, 7, 8],
        };
        assert_eq!(RecordDto::from_record(&record).to_record().unwrap(), record);

        let link = Link::from_parts([7; 32], 42);
        assert_eq!(
            LinkDto::from_link(link).to_link().unwrap().generation_raw(),
            42
        );
        let mut link_dto = LinkDto::from_link(link);
        link_dto.peer = "zz".into();
        assert!(link_dto.to_link().is_err());
        assert!(parse_addr("not-an-address").is_err());
        assert!(parse_identity("zz").is_err());
    }

    #[test]
    fn sending_a_frame_requires_an_explicit_approval_list() {
        let mut request = serde_json::json!({
            "op":"sendFrame", "link":{"peer":"01".repeat(32),"generation":1},
            "bytes":"4c414231", "batch":false
        });
        assert!(
            serde_json::from_value::<Request>(request.clone()).is_err(),
            "accepted an unbound send"
        );
        request.as_object_mut().unwrap().remove("batch");
        assert!(serde_json::from_value::<Request>(request.clone()).is_err());
        request["consents"] = serde_json::json!([]);
        assert!(serde_json::from_value::<Request>(request).is_ok());
    }

    #[test]
    fn fixture_and_coordinator_messages_round_trip() {
        let request = Request::ReceiverCacheValid {
            grant: GrantDto::from_grant(Grant::from_parts(key(), 100, 7)),
            now: 90,
        };
        let encoded = serde_json::to_vec(&request).unwrap();
        let decoded: Request = serde_json::from_slice(&encoded).unwrap();
        assert!(matches!(
            decoded,
            Request::ReceiverCacheValid { now: 90, .. }
        ));
        let reply = Response::Error {
            error: "stale".into(),
        };
        let decoded: Response =
            serde_json::from_slice(&serde_json::to_vec(&reply).unwrap()).unwrap();
        assert!(matches!(decoded, Response::Error { .. }));
        let request = CoordinatorRequest::Eligibility {
            role: Role::Receiver,
            session: "session".into(),
            introduction: [1; 16],
            grant: GrantDto::from_grant(Grant::from_parts(key(), 100, 7)),
            key: KeyDto::from_key(key()),
            seed_id: "00".repeat(32),
            seed_udp_addr: "9.9.9.9:1".into(),
            seed_tcp_addr: "9.9.9.9:2".into(),
        };
        let decoded: CoordinatorRequest =
            serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        assert!(matches!(decoded, CoordinatorRequest::Eligibility { .. }));
        let reply = CoordinatorReply::Introduction {
            introduction: [1; 16],
            seed_id: "00".repeat(32),
            seed_udp_addr: "9.9.9.9:1".into(),
            seed_tcp_addr: "9.9.9.9:2".into(),
            hash: "11".repeat(20),
        };
        let decoded: CoordinatorReply =
            serde_json::from_slice(&serde_json::to_vec(&reply).unwrap()).unwrap();
        assert!(matches!(decoded, CoordinatorReply::Introduction { .. }));
    }

    #[test]
    fn fixture_retry_must_target_a_live_session_instead_of_an_arbitrary_hash() {
        let by_hash = serde_json::json!({"op": "retrySettlement", "infoHash": "ab".repeat(20)});
        assert!(serde_json::from_value::<Request>(by_hash).is_err());
        let request = serde_json::json!({"op": "retrySettlement", "session": "download"});
        let retry = serde_json::from_value::<Request>(request.clone()).unwrap();
        assert_eq!(serde_json::to_value(retry).unwrap(), request);
    }

    #[test]
    fn eligibility_requires_the_specific_introduction_even_when_the_grant_is_reused() {
        let mut request = serde_json::json!({
            "op": "eligibility", "role": "receiver", "session": "download",
            "grant": GrantDto::from_grant(Grant::from_parts(key(), 100, 7)),
            "key": KeyDto::from_key(key()), "seedId": "00".repeat(32),
            "seedUdpAddr": "9.9.9.9:1", "seedTcpAddr": "9.9.9.9:2",
        });
        assert!(serde_json::from_value::<CoordinatorRequest>(request.clone()).is_err());
        request["introduction"] = serde_json::to_value([1u8; 16]).unwrap();
        let dial = serde_json::from_value::<CoordinatorRequest>(request.clone()).unwrap();
        assert_eq!(serde_json::to_value(dial).unwrap(), request);
    }

    #[test]
    fn fixture_replay_only_accepts_original_three_heights() {
        for height in [0, 1, 2, 3, 4, u32::MAX] {
            let request = serde_json::json!({"op": "replayBlock", "height": height});
            let result = serde_json::from_value::<Request>(request.clone());
            if (1..=3).contains(&height) {
                assert_eq!(serde_json::to_value(result.unwrap()).unwrap(), request);
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn fixture_block_codec_round_trips_genesis() {
        let block = vtorrent_node::genesis::create_genesis_block();
        let encoded = encode_block(&block).unwrap();
        let decoded = decode_block(&encoded).unwrap();
        assert_eq!(decoded.hash(), block.hash());
        assert_eq!(decoded.header.prev_block_hash, block.header.prev_block_hash);
        assert!(decode_block("00").is_err());
    }
}
