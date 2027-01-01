use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    net::SocketAddr,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

const MAX_PRIVATE_FILE: u64 = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PeerBootstrap {
    pub identity_file: PathBuf,
    pub enrollment_file: PathBuf,
    pub barrier_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PeerIdentity {
    pub node_id: String,
    pub udp_addr: SocketAddr,
    pub tcp_addr: Option<SocketAddr>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PeerEntry {
    pub node_id: String,
    pub udp_addr: SocketAddr,
    pub tcp_addr: Option<SocketAddr>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Topology {
    pub initial_links: Vec<String>,
    pub metadata_target: Option<String>,
    pub metadata_source: Option<String>,
    pub forward_from: Option<String>,
    pub forward_to: Option<String>,
    pub introduce_via: Option<String>,
    pub introduce_from: Option<String>,
    pub introduce_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Enrollment {
    pub peers: Vec<PeerEntry>,
    pub topology: Topology,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerMetrics {
    pub links: Vec<String>,
    pub round: u64,
    pub round_done: bool,
    pub round_cancelled: bool,
    pub metadata_sent: u64,
    pub metadata_received: u64,
    pub metadata_forwarded: u64,
    pub introduction_attempts: u64,
    pub introductions: u64,
    pub dial_checks: u64,
    pub consent_denials: u64,
    pub direct_link_observed: bool,
    pub pending_introductions: usize,
    pub confirmed_introductions: usize,
}

impl Default for PeerMetrics {
    fn default() -> Self {
        Self {
            links: Vec::new(),
            round: 0,
            round_done: false,
            round_cancelled: false,
            metadata_sent: 0,
            metadata_received: 0,
            metadata_forwarded: 0,
            introduction_attempts: 0,
            introductions: 0,
            dial_checks: 0,
            consent_denials: 0,
            direct_link_observed: false,
            pending_introductions: 0,
            confirmed_introductions: 0,
        }
    }
}

fn current_uid() -> Result<u32, String> {
    fs::metadata("/proc/self/status")
        .map(|meta| meta.uid())
        .map_err(|_| "could not determine fixture owner".to_string())
}

fn absolute_clean(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && path.components().all(|part| {
            !matches!(
                part,
                Component::ParentDir | Component::CurDir | Component::RootDir
            ) || matches!(part, Component::RootDir)
        })
}

fn validate_private_dir(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("fixture path must be absolute".into());
    }
    let meta = fs::symlink_metadata(path).map_err(|_| "fixture directory is unavailable")?;
    if meta.file_type().is_symlink()
        || !meta.is_dir()
        || meta.uid() != current_uid()?
        || meta.mode() & 0o077 != 0
    {
        return Err("fixture directory must be owner-only".into());
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| "fixture directory cannot be resolved")?;
    if canonical != path {
        return Err("fixture path must not use symlinks".into());
    }
    Ok(())
}

fn validate_private_path(path: &Path) -> Result<(), String> {
    if !absolute_clean(path) {
        return Err("fixture path must be absolute".into());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "fixture path has no directory".to_string())?;
    validate_private_dir(parent)
}

fn validate_private_file(path: &Path, max_len: u64) -> Result<(), String> {
    validate_private_path(path)?;
    let meta = fs::symlink_metadata(path).map_err(|_| "fixture file is unavailable")?;
    if meta.file_type().is_symlink()
        || !meta.is_file()
        || meta.len() > max_len
        || meta.uid() != current_uid()?
        || meta.mode() & 0o077 != 0
    {
        return Err("fixture requires a small owner-only regular file".into());
    }
    Ok(())
}

fn parse_id(value: &str) -> Result<[u8; 32], String> {
    let mut id = [0u8; 32];
    hex::decode_to_slice(value, &mut id).map_err(|_| "invalid peer node id".to_string())?;
    Ok(id)
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    validate_private_path(path)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("fixture file path must be a regular file".into());
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| "fixture path has no directory".to_string())?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "fixture file name is invalid".to_string())?;
    let tmp = parent.join(format!(
        ".{name}.tmp-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    let result = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|error| format!("fixture temp create: {error}"))?;
        use std::io::Write;
        file.write_all(bytes)
            .map_err(|error| format!("fixture write: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("fixture sync: {error}"))?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("fixture permissions: {error}"))?;
        fs::rename(&tmp, path).map_err(|error| format!("fixture publish: {error}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

impl PeerIdentity {
    pub fn validate(&self) -> Result<(), String> {
        parse_id(&self.node_id)?;
        if let Some(tcp) = self.tcp_addr {
            if tcp.port() == 0 || tcp.ip() != self.udp_addr.ip() {
                return Err("peer TCP endpoint must use the UDP IP and a nonzero port".into());
            }
        }
        Ok(())
    }
}

impl Enrollment {
    pub fn validate(&self, local_id: &str, local_udp: SocketAddr) -> Result<(), String> {
        let local = parse_id(local_id)?;
        let mut ids = HashSet::new();
        let mut addrs = HashSet::new();
        addrs.insert(local_udp);
        for peer in &self.peers {
            let id = parse_id(&peer.node_id)?;
            if id == local || !ids.insert(id) || !addrs.insert(peer.udp_addr) {
                return Err("duplicate or self peer enrollment".into());
            }
            if let Some(tcp) = peer.tcp_addr {
                if tcp.port() == 0 || tcp.ip() != peer.udp_addr.ip() {
                    return Err("peer TCP endpoint must use the UDP IP and a nonzero port".into());
                }
            }
        }
        let known = |value: &String| ids.contains(&parse_id(value).unwrap());
        let mut initial = HashSet::new();
        for link in &self.topology.initial_links {
            if !known(link) || !initial.insert(parse_id(link)?) {
                return Err("unknown or duplicate initial link".into());
            }
        }
        for target in [
            &self.topology.metadata_target,
            &self.topology.metadata_source,
            &self.topology.forward_from,
            &self.topology.forward_to,
            &self.topology.introduce_via,
            &self.topology.introduce_from,
            &self.topology.introduce_to,
        ]
        .into_iter()
        .flatten()
        {
            if !known(target) {
                return Err("unknown topology peer".into());
            }
        }
        if self.topology.forward_from.is_some()
            && self.topology.forward_from == self.topology.forward_to
        {
            return Err("forwarding target must differ from source".into());
        }
        if self.topology.introduce_from.is_some()
            && self.topology.introduce_from == self.topology.introduce_to
        {
            return Err("introduction target must differ from source".into());
        }
        Ok(())
    }
}

pub fn read_enrollment(path: &Path) -> Result<Enrollment, String> {
    validate_private_file(path, MAX_PRIVATE_FILE)?;
    let bytes = fs::read(path).map_err(|_| "cannot read fixture enrollment")?;
    serde_json::from_slice(&bytes).map_err(|_| "invalid fixture enrollment JSON".to_string())
}

pub fn write_identity(path: &Path, identity: &PeerIdentity) -> Result<(), String> {
    identity.validate()?;
    let bytes = serde_json::to_vec(identity).map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_PRIVATE_FILE {
        return Err("fixture identity is too large".into());
    }
    write_private_atomic(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::SocketAddr, os::unix::fs::PermissionsExt};

    fn id(n: u8) -> String {
        format!("{n:02x}").repeat(32)
    }

    fn peer(n: u8, port: u16, tcp: Option<u16>) -> PeerEntry {
        PeerEntry {
            node_id: id(n),
            udp_addr: SocketAddr::from(([9, 9, 9, 9], port)),
            tcp_addr: tcp.map(|port| SocketAddr::from(([9, 9, 9, 9], port))),
        }
    }

    fn valid() -> Enrollment {
        Enrollment {
            peers: vec![peer(1, 3001, Some(4001)), peer(2, 3002, None)],
            topology: Topology {
                initial_links: vec![id(1)],
                metadata_target: Some(id(1)),
                metadata_source: None,
                forward_from: None,
                forward_to: None,
                introduce_via: Some(id(1)),
                introduce_from: None,
                introduce_to: None,
            },
        }
    }

    fn local_udp() -> SocketAddr {
        SocketAddr::from(([9, 9, 9, 9], 3000))
    }

    #[test]
    fn accepts_exact_enrollment_and_rejects_duplicate_unknown_or_self_peers() {
        let enrollment = valid();
        assert_eq!(enrollment.validate(&id(0), local_udp()), Ok(()));

        let mut duplicate_id = valid();
        duplicate_id.peers[1].node_id = id(1);
        assert!(duplicate_id.validate(&id(0), local_udp()).is_err());

        let mut duplicate_addr = valid();
        duplicate_addr.peers[1].udp_addr = duplicate_addr.peers[0].udp_addr;
        assert!(duplicate_addr.validate(&id(0), local_udp()).is_err());

        let mut unknown = valid();
        unknown.topology.metadata_target = Some(id(99));
        assert!(unknown.validate(&id(0), local_udp()).is_err());

        let mut zero_tcp = valid();
        zero_tcp.peers[0].tcp_addr = Some(SocketAddr::from(([9, 9, 9, 9], 0)));
        assert!(zero_tcp.validate(&id(0), local_udp()).is_err());

        let mut mismatched_ip = valid();
        mismatched_ip.peers[0].tcp_addr = Some(SocketAddr::from(([9, 9, 9, 8], 4001)));
        assert!(mismatched_ip.validate(&id(0), local_udp()).is_err());

        let mut bad_hex = valid();
        bad_hex.peers[0].node_id = "zz".repeat(32);
        assert!(bad_hex.validate(&id(0), local_udp()).is_err());

        let mut self_peer = valid();
        self_peer.peers.push(peer(0, 3003, None));
        assert!(self_peer.validate(&id(0), local_udp()).is_err());

        let mut local_addr = valid();
        local_addr.peers[0].udp_addr = local_udp();
        local_addr.peers[0].tcp_addr = None;
        assert!(local_addr.validate(&id(0), local_udp()).is_err());
    }

    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn writes_identity_and_rejects_non_private_paths() {
        let dir = private_dir();
        let path = dir.path().join("identity.json");
        let identity = PeerIdentity {
            node_id: id(1),
            udp_addr: SocketAddr::from(([9, 9, 9, 9], 3001)),
            tcp_addr: Some(SocketAddr::from(([9, 9, 9, 9], 4001))),
        };
        write_identity(&path, &identity).unwrap();
        let meta = fs::symlink_metadata(&path).unwrap();
        assert!(meta.is_file() && meta.mode() & 0o077 == 0);
        let written: PeerIdentity = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(written, identity);

        let symlink = dir.path().join("link.json");
        std::os::unix::fs::symlink(&path, &symlink).unwrap();
        assert!(write_identity(&symlink, &identity).is_err());

        let open = tempfile::tempdir().unwrap();
        fs::set_permissions(open.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(write_identity(&open.path().join("identity.json"), &identity).is_err());

        let not_dir = dir.path().join("file");
        write_private(&not_dir, b"x");
        assert!(write_identity(&not_dir.join("identity.json"), &identity).is_err());

        let missing_parent = dir.path().join("missing");
        assert!(write_identity(&missing_parent.join("identity.json"), &identity).is_err());

        let enrollment_path = dir.path().join("enrollment.json");
        write_private(&enrollment_path, &serde_json::to_vec(&valid()).unwrap());
        let enrollment = read_enrollment(&enrollment_path).unwrap();
        assert_eq!(enrollment.peers.len(), 2);

        fs::set_permissions(&enrollment_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_enrollment(&enrollment_path).is_err());
        write_private(&enrollment_path, &vec![b' '; 8193]);
        assert!(read_enrollment(&enrollment_path).is_err());
        write_private(
            &enrollment_path,
            br#"{"peers":[],"topology":{},"extra":true}"#,
        );
        assert!(read_enrollment(&enrollment_path).is_err());
        write_private(&enrollment_path, br#"{"peers":[],"topology":{}}"#);
        assert!(read_enrollment(&enrollment_path).is_err());
        write_private(
            &enrollment_path,
            br#"{"peers":[],"topology":{"initialLinks":[],"metadataTarget":null,"metadataSource":null,"forwardFrom":null,"forwardTo":null,"introduceVia":null,"introduceFrom":null,"introduceTo":null}}"#,
        );
        assert!(read_enrollment(&enrollment_path).is_ok());
        std::os::unix::fs::symlink(&enrollment_path, dir.path().join("enroll-link.json")).unwrap();
        assert!(read_enrollment(&dir.path().join("enroll-link.json")).is_err());
    }

    #[test]
    fn metrics_serialize_with_camel_case_names() {
        let metrics = PeerMetrics {
            links: vec![id(1)],
            round: 2,
            round_done: true,
            round_cancelled: false,
            metadata_sent: 10,
            metadata_received: 20,
            metadata_forwarded: 30,
            introduction_attempts: 4,
            introductions: 1,
            dial_checks: 2,
            consent_denials: 3,
            direct_link_observed: true,
            pending_introductions: 0,
            confirmed_introductions: 1,
        };
        let value = serde_json::to_value(metrics).unwrap();
        assert_eq!(value["roundDone"], true);
        assert_eq!(value["directLinkObserved"], true);
        assert_eq!(value["metadataReceived"], 20);
        assert!(value.get("introductionAttempts").is_some());
    }
}
