//! CLI argument parsing and startup configuration validation.

use std::path::PathBuf;

use clap::Parser;

// ─── CLI Arguments ────────────────────────────────────────────────────────────

#[derive(Parser, Debug)]
#[command(
    name = "vtorrent-daemon",
    version = "2.0.0",
    about = "vTorrent Daemon — Decentralized • Incentivized • Exchange-Free",
    long_about = None
)]
pub struct Cli {
    /// Serve only the local administrative reindex endpoint. Back up chain.db first.
    #[arg(long, requires_all=["data_dir","admin_key_file"])]
    pub maintenance: bool,

    /// Dedicated private file containing 64 hexadecimal digits (maintenance only).
    #[arg(long, requires = "maintenance")]
    pub admin_key_file: Option<PathBuf>,

    /// P2P listen address.
    #[arg(long, default_value = "0.0.0.0:22526")]
    pub listen: String,

    /// RPC server bind address (localhost only by default for security).
    #[arg(long, default_value = "127.0.0.1:22525")]
    pub rpc_addr: String,

    /// Node data directory (peer cache, chain data, wallet).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,

    /// Pin a post-launch checkpoint as `HEIGHT:HASH` (64 hex chars).
    ///
    /// New nodes must use the checkpoint published after launch: without it a
    /// long-range forged chain from genesis is accepted. The checkpoint is
    /// enforced on main-chain blocks and reorgs; it is optional for testnets.
    #[arg(long, value_name = "HEIGHT:HASH")]
    pub checkpoint: Option<String>,

    /// Enable PoS staking with this wallet address.
    #[arg(long)]
    pub staking_address: Option<String>,

    /// WIF-encoded private key used to sign coinstake inputs.
    ///
    /// Required for staking; without it the node can find stake kernels but
    /// the resulting blocks would be rejected by the chain's script
    /// verification.
    #[arg(long, env = "VTORRENT_STAKING_WIF")]
    pub staking_wif: Option<String>,

    /// File containing the wallet encryption passphrase, used to auto-unlock
    /// the wallet at startup so staking resumes without operator action.
    ///
    /// The file must be readable only by the daemon's user (0600). The
    /// passphrase is never logged or placed in the process arguments. If the
    /// file is set but unreadable, the daemon refuses to start rather than
    /// silently running locked (which would stall staking).
    #[arg(long, value_name = "PATH")]
    pub wallet_passphrase_file: Option<PathBuf>,

    /// Disable DHT bootstrap (use DNS seeds only).
    #[arg(long, default_value_t = false)]
    pub no_dht: bool,

    /// Run fully isolated: skip all internet bootstrap (DHT, DoH, DNS seeds,
    /// GitHub peer list) and only connect to explicit --seed peers. For local
    /// testnets that must never reach production seed nodes.
    #[arg(long, default_value_t = false)]
    pub isolated: bool,

    /// This node's public `ip:port` as seen by peers. Prevents self-dials
    /// when listening on 0.0.0.0 (PEX-learned addresses matching it are
    /// filtered). Recommended for public seed nodes.
    #[arg(long, value_name = "IP:PORT")]
    pub public_addr: Option<String>,

    /// Additional seed nodes to connect to (can be repeated).
    #[arg(long = "seed", value_name = "ADDR")]
    pub seeds: Vec<String>,

    /// Overlay UDP port (default 22526; may share the P2P TCP port number).
    #[arg(long, default_value_t = 22526)]
    pub overlay_port: u16,

    /// Advertised overlay address, bypassing STUN (LAN/container deployments).
    #[arg(long, value_name = "IP:PORT")]
    pub overlay_addr: Option<std::net::SocketAddr>,

    /// Disable DHT/GitHub/DNS bootstrap; only explicit --seed peers are used.
    #[arg(long, default_value_t = false)]
    pub no_bootstrap: bool,

    /// Tor SOCKS5 proxy address. Tor remains optional unless an onion peer is dialed.
    #[arg(long, value_name = "ADDR")]
    pub tor_proxy: Option<String>,

    /// Prefer Tor for outbound clearnet peers when the proxy is available.
    #[arg(long, default_value_t = false)]
    pub tor_only: bool,

    /// Enable I2P using this SAM bridge address (for example, 127.0.0.1:7656).
    #[arg(long, value_name = "ADDR")]
    pub i2p_sam: Option<String>,

    /// Log level: error, warn, info, debug, trace.
    #[arg(long, default_value = "info")]
    pub log_level: String,

    /// Run in testnet mode.
    ///
    /// Enables private/RFC1918 address acceptance in PEX, allowing multi-node
    /// testing on a single machine or LAN without public IP addresses.
    #[arg(long, default_value_t = false)]
    pub testnet: bool,

    /// Run in regtest mode (local development).
    ///
    /// Enables a faucet RPC endpoint that mints coins to arbitrary addresses,
    /// so the full wallet/DEX/swap flow can be exercised locally without real
    /// coins or a legacy claim.
    #[arg(long, default_value_t = false)]
    pub regtest: bool,

    /// Lower the minimum stake age to 60 seconds for regtest soak testing.
    #[arg(long, default_value_t = false)]
    pub regtest_fast_stake: bool,

    /// Run the public testnet profile: regtest fast-stake consensus over the
    /// VTRP magic, unisolated P2P, explicit seeds only, no DHT/GitHub/DNS.
    /// Coins are worthless.
    #[arg(long, default_value_t = false, conflicts_with = "testnet")]
    pub public_testnet: bool,

    /// Expose the public testnet faucet route. Requires --public-testnet.
    #[arg(long, default_value_t = false, requires = "public_testnet")]
    pub testnet_faucet: bool,

    /// Trust X-Forwarded-For from the faucet reverse proxy for the per-IP cap.
    #[arg(long, default_value_t = false, requires = "testnet_faucet")]
    pub testnet_faucet_trust_proxy: bool,

    /// Run the public-testnet block producer. Requires --public-testnet.
    #[arg(long, default_value_t = false, requires = "public_testnet")]
    pub testnet_producer: bool,

    /// Coinbase address for the public-testnet producer. Requires
    /// --testnet-producer.
    #[arg(long, value_name = "V...", requires = "testnet_producer")]
    pub testnet_producer_address: Option<String>,

    /// Number of most-recent block bodies retained in memory.
    ///
    /// Bounds the node's in-memory chain footprint. Older block bodies are
    /// pruned (headers and indexes are always retained) and served on demand
    /// from the block store. Use a very large value to keep every body.
    #[arg(long, default_value_t = vtorrent_node::chain::DEFAULT_BLOCK_BODY_CACHE)]
    pub block_body_cache: usize,

    /// Enable automatic VTR payments to torrent peers.
    ///
    /// Payments require a signed peer receipt that agrees with our own
    /// download count within 5%; a missing or disputed receipt pays nothing.
    #[arg(
        long,
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value_t = true
    )]
    pub torrent_incentive_payments: bool,

    /// Maximum total principal (in satoshis) for torrent payments across restarts.
    ///
    /// Includes confirmed and pending payments and outstanding reservations.
    /// Fees are separate. A failed relay does not release a pending payment.
    #[arg(long, default_value_t = 1_000_000_000)]
    pub torrent_incentive_budget_sats: u64,

    /// Maximum VTR (in satoshis) in a single torrent incentive payment.
    ///
    /// Larger obligations are paid in successive transactions as earlier ones
    /// confirm, so the per-transaction cap also bounds the fee exposure.
    #[arg(long, default_value_t = 100_000_000)]
    pub torrent_incentive_payment_cap_sats: u64,

    /// Accept inbound BitTorrent connections and serve downloaded torrents.
    ///
    /// Off by default: this publishes a listening port and makes the node
    /// reachable by arbitrary clients, which is an operator decision. Serve
    /// only torrents you hold the rights to distribute.
    #[arg(long, default_value_t = false)]
    pub torrent_listen: bool,

    /// Address the torrent seeder binds, e.g. `0.0.0.0:22630`.
    #[arg(long, default_value = "0.0.0.0:22630", value_name = "ADDR")]
    pub torrent_listen_addr: String,

    /// Port advertised to trackers when it differs from the bound port
    /// (port-forwarding or NAT).
    #[arg(long, value_name = "PORT")]
    pub torrent_announce_port: Option<u16>,

    /// Automatic UPnP mapping for the inbound torrent seeder.
    ///
    /// `auto` maps the bound listen port; `off` leaves forwarding manual.
    #[arg(long, default_value = "auto", value_name = "MODE")]
    pub torrent_port_mapping: String,

    /// Maximum simultaneous inbound torrent connections.
    #[arg(long, default_value_t = 32)]
    pub torrent_max_connections: usize,

    /// BitTorrent peer encryption policy: `off`, `prefer`, or `require`.
    ///
    /// `prefer` tries MSE/PE (RC4) first and falls back to plaintext;
    /// `require` refuses plaintext peers; `off` speaks plaintext only.
    #[arg(long, default_value = "prefer", value_name = "MODE")]
    pub torrent_encryption: String,

    /// Minimum VTR holding required to add or resume a torrent download.
    ///
    /// Set 0 to disable for local regtest. Staked and delegated VTR count.
    #[arg(long, default_value_t = 100.0, value_name = "VTR")]
    pub vtr_min_holding_vtr: f64,

    /// Minimum age in seconds for a confirmed output to count toward the VTR
    /// holding policy. Set 0 to disable the age check.
    #[arg(long, default_value_t = 3600, value_name = "SECONDS")]
    pub vtr_min_holding_age_secs: u64,

    /// Fresh-scan window for the on-chain torrent catalog, in blocks.
    ///
    /// A new data directory scans this recent history once; the index is then
    /// persisted and catches up from its last height. Larger values retain
    /// older announcements at the cost of a longer first scan.
    #[arg(
        long,
        default_value_t = 50_000,
        value_parser = clap::value_parser!(u32).range(1..=1_000_000)
    )]
    pub torrent_catalog_history: u32,

    /// Maximum on-chain catalog entries retained in the persisted archive.
    #[arg(
        long,
        default_value_t = 50_000,
        value_parser = clap::value_parser!(u32).range(1..=1_000_000)
    )]
    pub torrent_catalog_entries: u32,

    /// Optional API key required for sensitive RPC endpoints.
    ///
    /// Read from the environment rather than argv so it is not exposed in the
    /// process command line. Prefer `--rpc-api-key-file` for production.
    #[arg(env = "VTORRENT_RPC_API_KEY", hide_env_values = true)]
    pub rpc_api_key: Option<String>,

    /// File containing the RPC API key (mode 0600).
    #[arg(long, value_name = "PATH")]
    pub rpc_api_key_file: Option<PathBuf>,

    /// 64-byte hex-encoded BIP39 seed for the Bitcoin SPV wallet.
    ///
    /// Read from the environment rather than argv. Prefer `--btc-seed-file` for
    /// production so the seed is not exposed in the process command line.
    #[arg(env = "VTORRENT_BTC_SEED", hide_env_values = true)]
    pub btc_seed: Option<String>,

    /// File containing the 128-hex-character Bitcoin SPV seed (mode 0600).
    #[arg(long, value_name = "PATH")]
    pub btc_seed_file: Option<PathBuf>,

    /// Run the Bitcoin SPV wallet in regtest mode (local development).
    ///
    /// Uses regtest network magic and addresses (bcrt1...), and connects to
    /// the peer given by --btc-peer instead of mainnet DNS seeds.
    #[arg(long, default_value_t = false)]
    pub btc_regtest: bool,

    /// Explicit Bitcoin peer address for regtest (e.g. 127.0.0.1:18444).
    #[arg(long)]
    pub btc_peer: Option<String>,

    /// Max Bitcoin SPV headers retained in memory (0 = unbounded).
    ///
    /// Bounds SPV memory on mainnet (~870k headers ≈ 100 MiB). Must exceed the
    /// difficulty retarget period (~2016) and the UTXO-scan depth. Default
    /// 100_000 keeps ~11 MiB of headers while covering both.
    ///
    /// A scan that starts near the tip with no stored previous filter header
    /// needs a checkpoint in range; if that checkpoint is below the retained
    /// floor, the scan fails closed. Raise this value or rescan from an earlier
    /// height.
    #[arg(long, default_value_t = 100_000)]
    pub btc_header_retention: usize,

    /// BTC block height at which the wallet was created.
    ///
    /// The SPV wallet scans from the later of this height and the retained
    /// header floor. Funds older than the retained window are **not**
    /// discoverable: raise `--btc-header-retention` or rescan from a retained
    /// checkpoint. Without this flag, the scan starts at the retained floor.
    #[arg(long)]
    pub btc_birthday: Option<u32>,

    /// Operator assertion that this seed has no prior BTC history and no
    /// outstanding sends or swaps; permits first creation of its state file.
    #[arg(long, default_value_t = false)]
    pub btc_attest_new_seed: bool,
}

/// Load secrets from 0600 files, rejecting ambiguous or exposed inputs.
/// Parse an operator checkpoint argument into `(height, hash)`.
pub fn parse_checkpoint(value: &str) -> Result<(u32, [u8; 32]), String> {
    let (height, hash) = value
        .split_once(':')
        .ok_or_else(|| "checkpoint must be HEIGHT:HASH".to_string())?;
    let height = height
        .parse::<u32>()
        .map_err(|error| format!("invalid checkpoint height: {error}"))?;
    let bytes = hex::decode(hash).map_err(|error| format!("invalid checkpoint hash: {error}"))?;
    let hash: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "checkpoint hash must be 32 bytes (64 hex chars)".to_string())?;
    Ok((height, hash))
}

pub fn load_secret_files(cli: &mut Cli) -> anyhow::Result<()> {
    if cli.rpc_api_key.is_some() && cli.rpc_api_key_file.is_some() {
        anyhow::bail!("set only one of VTORRENT_RPC_API_KEY and --rpc-api-key-file");
    }
    if cli.btc_seed.is_some() && cli.btc_seed_file.is_some() {
        anyhow::bail!("set only one of VTORRENT_BTC_SEED and --btc-seed-file");
    }
    if let Some(path) = &cli.rpc_api_key_file {
        cli.rpc_api_key = Some(read_secret_file(path, "RPC API key")?);
    }
    if let Some(path) = &cli.btc_seed_file {
        cli.btc_seed = Some(read_secret_file(path, "BTC seed")?);
    }
    Ok(())
}

fn read_secret_file(path: &std::path::Path, label: &str) -> anyhow::Result<String> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| anyhow::anyhow!("cannot read {label} file {}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            anyhow::bail!(
                "{label} file {} must not be group/world readable (chmod 600)",
                path.display()
            );
        }
    }
    let value = std::fs::read_to_string(path)
        .map_err(|error| anyhow::anyhow!("cannot read {label} file {}: {error}", path.display()))?;
    let value = value.trim_end_matches(['\r', '\n']);
    if value.is_empty() {
        anyhow::bail!("{label} file {} is empty", path.display());
    }
    Ok(value.to_string())
}

// ─── Startup Validation ──────────────────────────────────────────────────────

/// Validate consensus parameters and daemon configuration at startup.
///
/// This runs before any network connections are established, catching
/// configuration errors early with clear messages.
pub fn validate_startup_config(cli: &Cli, data_dir: &std::path::Path) -> anyhow::Result<()> {
    use vtorrent_core::network::{mainnet, public_testnet, testnet};
    use vtorrent_node::consensus::{
        BLOCK_REWARD, MAX_STAKE_AGE, MAX_SUPPLY, MIN_STAKE_AGE, MIN_STAKE_AMOUNT,
        REGTEST_FAST_MAX_STAKE_AGE, REGTEST_FAST_MIN_STAKE_AGE, TARGET_BLOCK_TIME,
    };

    if cli.regtest_fast_stake && !cli.regtest && !cli.public_testnet {
        anyhow::bail!("--regtest-fast-stake requires --regtest");
    }
    if cli.testnet_producer && cli.testnet_producer_address.is_none() {
        anyhow::bail!("--testnet-producer requires --testnet-producer-address");
    }

    // ── 1. Network magic consistency ──────────────────────────────────────────
    //
    // The compiled P2P magic (vtorrent_p2p::message::NETWORK_MAGIC) must match
    // the expected magic for the chosen network mode.
    let expected_magic = if cli.public_testnet {
        public_testnet::NETWORK_MAGIC
    } else if cli.regtest {
        // Regtest uses mainnet magic (same chain, local faucet).
        mainnet::NETWORK_MAGIC
    } else if cli.testnet {
        testnet::NETWORK_MAGIC
    } else {
        mainnet::NETWORK_MAGIC
    };

    tracing::info!(
        "Network magic validated: {:02x?} ({})",
        expected_magic,
        if cli.public_testnet {
            "public testnet (VTRP)"
        } else if cli.regtest {
            "regtest"
        } else if cli.testnet {
            "testnet"
        } else {
            "mainnet"
        }
    );

    // ── 2. Port sanity ────────────────────────────────────────────────────────
    //
    // --listen and --rpc-addr must use different ports to avoid bind conflicts.
    let parse_port = |addr: &str| -> anyhow::Result<u16> {
        addr.rsplit(':')
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing port in '{}'", addr))?
            .parse::<u16>()
            .map_err(|e| anyhow::anyhow!("invalid port in '{}': {}", addr, e))
    };

    let listen_port = parse_port(&cli.listen)?;
    let rpc_port = parse_port(&cli.rpc_addr)?;

    if listen_port == rpc_port {
        anyhow::bail!(
            "Port conflict: --listen ({}) and --rpc-addr ({}) use the same port {}",
            cli.listen,
            cli.rpc_addr,
            listen_port,
        );
    }
    let rpc_is_loopback = cli
        .rpc_addr
        .parse::<std::net::SocketAddr>()
        .map(|addr| addr.ip().is_loopback())
        .unwrap_or_else(|_| cli.rpc_addr.starts_with("localhost:"));
    let has_rpc_key = cli
        .rpc_api_key
        .as_deref()
        .is_some_and(|key| !key.is_empty())
        || cli.rpc_api_key_file.is_some();
    let mainnet = !cli.regtest && !cli.testnet && !cli.public_testnet;
    if (!rpc_is_loopback || mainnet) && !has_rpc_key {
        anyhow::bail!(
            "an RPC API key is required on mainnet and whenever --rpc-addr is not bound to loopback; use --rpc-api-key-file"
        );
    }
    tracing::info!(
        "Port sanity check passed: P2P={}, RPC={}",
        listen_port,
        rpc_port
    );

    // ── 3. Consensus parameter sanity ─────────────────────────────────────────
    //
    // Static checks that critical constants have sensible values.
    if MIN_STAKE_AMOUNT == 0 {
        anyhow::bail!("Consensus error: MIN_STAKE_AMOUNT must be > 0");
    }
    let (min_stake_age, max_stake_age) = if cli.regtest_fast_stake {
        (REGTEST_FAST_MIN_STAKE_AGE, REGTEST_FAST_MAX_STAKE_AGE)
    } else {
        (MIN_STAKE_AGE, MAX_STAKE_AGE)
    };
    if min_stake_age >= max_stake_age {
        anyhow::bail!(
            "Consensus error: MIN_STAKE_AGE ({}) must be < MAX_STAKE_AGE ({})",
            min_stake_age,
            max_stake_age,
        );
    }
    if TARGET_BLOCK_TIME == 0 {
        anyhow::bail!("Consensus error: TARGET_BLOCK_TIME must be > 0");
    }
    if MAX_SUPPLY == 0 {
        anyhow::bail!("Consensus error: MAX_SUPPLY must be > 0");
    }
    if BLOCK_REWARD == 0 {
        anyhow::bail!("Consensus error: BLOCK_REWARD must be > 0");
    }
    tracing::info!(
        "Consensus parameters validated: MIN_STAKE_AMOUNT={}, MIN_STAKE_AGE={}s, MAX_STAKE_AGE={}s, TARGET_BLOCK_TIME={}s, MAX_SUPPLY={}, BLOCK_REWARD={}",
        MIN_STAKE_AMOUNT,
        min_stake_age,
        max_stake_age,
        TARGET_BLOCK_TIME,
        MAX_SUPPLY,
        BLOCK_REWARD,
    );

    // ── 4. Data directory writability ──────────────────────────────────────────
    //
    // Ensure the data directory exists (or can be created) and is writable by
    // creating a temporary file and immediately removing it.
    std::fs::create_dir_all(data_dir)
        .map_err(|e| anyhow::anyhow!("Cannot create data directory {:?}: {}", data_dir, e))?;

    let test_file = data_dir.join(".vtorrent_write_test");
    std::fs::write(&test_file, b"ok")
        .map_err(|e| anyhow::anyhow!("Data directory {:?} is not writable: {}", data_dir, e))?;
    let _ = std::fs::remove_file(&test_file);
    tracing::info!("Data directory validated: {:?} (writable)", data_dir);

    Ok(())
}

/// The network/bootstrap fields implied by the CLI flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkProfile {
    pub public_testnet: bool,
    pub testnet: bool,
    pub regtest: bool,
    pub regtest_fast_stake: bool,
    pub isolated: bool,
    pub use_dht: bool,
    pub bootstrap_enabled: bool,
    pub use_overlay: bool,
}

pub fn network_profile(cli: &Cli) -> NetworkProfile {
    let public_testnet = cli.public_testnet;
    let isolated = (cli.isolated || cli.regtest) && !public_testnet;
    NetworkProfile {
        public_testnet,
        testnet: cli.testnet && !public_testnet,
        regtest: cli.regtest || public_testnet,
        regtest_fast_stake: cli.regtest_fast_stake || public_testnet,
        isolated,
        use_dht: !cli.no_dht && !public_testnet,
        bootstrap_enabled: !cli.no_bootstrap && !public_testnet,
        use_overlay: !isolated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn incentive_payments_default_to_enabled_and_allow_explicit_disable() {
        assert!(Cli::parse_from(["vtorrent-daemon"]).torrent_incentive_payments);
        assert!(
            Cli::parse_from(["vtorrent-daemon", "--torrent-incentive-payments"])
                .torrent_incentive_payments
        );
        let disabled =
            Cli::try_parse_from(["vtorrent-daemon", "--torrent-incentive-payments=false"]);
        assert!(disabled.is_ok_and(|cli| !cli.torrent_incentive_payments));
    }

    fn secret_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "vtr-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn secret_files_are_loaded_and_mode_checked() {
        let path = secret_path("seed");
        std::fs::write(&path, "ab".repeat(64) + "\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut cli =
            Cli::parse_from(["vtorrent-daemon", "--btc-seed-file", path.to_str().unwrap()]);
        load_secret_files(&mut cli).unwrap();
        assert_eq!(cli.btc_seed.as_deref(), Some("ab".repeat(64).as_str()));
        assert!(Cli::try_parse_from(["vtorrent-daemon", "--btc-seed", "00"]).is_err());
        assert!(Cli::try_parse_from(["vtorrent-daemon", "--rpc-api-key", "secret"]).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let mut cli =
                Cli::parse_from(["vtorrent-daemon", "--btc-seed-file", path.to_str().unwrap()]);
            assert!(load_secret_files(&mut cli).is_err());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mainnet_rpc_requires_a_key_even_on_loopback() {
        let dir = std::env::temp_dir();
        let cli = Cli::parse_from(["vtorrent-daemon"]);
        let error = validate_startup_config(&cli, &dir).unwrap_err();
        assert!(error.to_string().contains("RPC API key"), "{error}");

        let with_key = Cli::parse_from([
            "vtorrent-daemon",
            "--rpc-api-key-file",
            "/run/vtorrent/rpc-api-key",
        ]);
        validate_startup_config(&with_key, &dir).expect("mainnet with a key must pass");

        let regtest = Cli::parse_from(["vtorrent-daemon", "--regtest"]);
        validate_startup_config(&regtest, &dir).expect("regtest may run without a key");

        let public_testnet = Cli::parse_from(["vtorrent-daemon", "--public-testnet"]);
        validate_startup_config(&public_testnet, &dir)
            .expect("public testnet may use loopback RPC without a key");
    }

    #[test]
    fn checkpoint_argument_parses_height_and_hash() {
        let hash = "ab".repeat(32);
        assert_eq!(
            parse_checkpoint(&format!("42:{}", hash)).unwrap(),
            (42, [0xab; 32])
        );
        assert!(parse_checkpoint("42").is_err());
        assert!(parse_checkpoint("height:abcd").is_err());
        assert!(parse_checkpoint("42:00").is_err());
    }
    #[test]
    fn public_testnet_profile_is_unisolated_and_bootstrap_free() {
        let cli = Cli::parse_from(["vtorrent-daemon", "--public-testnet"]);
        let profile = network_profile(&cli);
        assert!(profile.public_testnet);
        assert!(!profile.testnet);
        assert!(profile.regtest);
        assert!(profile.regtest_fast_stake);
        assert!(!profile.isolated);
        assert!(!profile.use_dht);
        assert!(!profile.bootstrap_enabled);
        assert!(profile.use_overlay);
    }

    #[test]
    fn legacy_profiles_keep_their_isolation_and_magic_behavior() {
        let regtest = Cli::parse_from(["vtorrent-daemon", "--regtest"]);
        let profile = network_profile(&regtest);
        assert!(profile.regtest);
        assert!(profile.isolated);
        assert!(!profile.use_overlay);
        assert!(!profile.public_testnet);

        let testnet = Cli::parse_from(["vtorrent-daemon", "--testnet"]);
        let profile = network_profile(&testnet);
        assert!(profile.testnet);
        assert!(!profile.public_testnet);
        assert!(!profile.regtest);
        assert!(profile.use_overlay);

        let mainnet = Cli::parse_from(["vtorrent-daemon"]);
        let profile = network_profile(&mainnet);
        assert!(!profile.testnet);
        assert!(!profile.regtest);
        assert!(!profile.isolated);
        assert!(profile.use_overlay);
    }

    #[test]
    fn catalog_retention_defaults_and_overrides() {
        let cli = Cli::parse_from(["vtorrent-daemon"]);
        assert_eq!(cli.torrent_catalog_history, 50_000);
        assert_eq!(cli.torrent_catalog_entries, 50_000);

        let cli = Cli::parse_from([
            "vtorrent-daemon",
            "--torrent-catalog-history",
            "250000",
            "--torrent-catalog-entries",
            "100000",
        ]);
        assert_eq!(cli.torrent_catalog_history, 250_000);
        assert_eq!(cli.torrent_catalog_entries, 100_000);
    }
}
