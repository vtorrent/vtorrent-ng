//! `vtorrent-create-torrent`: build a BEP-3 torrent from a file or directory.

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::Parser;
use vtorrent_torrent_tools::creator::{
    create_torrent, parse_piece_length, CreateOptions, DEFAULT_PIECE_LENGTH,
};

#[derive(Debug, Parser)]
#[command(
    name = "vtorrent-create-torrent",
    version,
    about = "Create a deterministic BEP-3 .torrent file"
)]
struct Args {
    /// File or directory to include in the torrent.
    input: PathBuf,

    /// Primary tracker announce URL.
    #[arg(long)]
    announce: String,

    /// Extra tracker tier (comma-separated URLs). Repeat for multiple tiers.
    #[arg(long = "announce-list", value_name = "URL[,URL...]")]
    announce_list: Vec<String>,

    /// Piece length in bytes, or with a K/KiB/M/MiB suffix.
    #[arg(
        long,
        default_value_t = DEFAULT_PIECE_LENGTH,
        value_parser = parse_piece_length_arg
    )]
    piece_length: u64,

    /// Mark the torrent as private (BEP-27: no DHT/PEX).
    #[arg(long)]
    private: bool,

    /// Optional comment stored in the torrent.
    #[arg(long)]
    comment: Option<String>,

    /// Output path. A directory receives `<name>.torrent`.
    #[arg(long, short)]
    output: Option<PathBuf>,

    /// Print one machine-readable JSON object instead of the summary lines.
    #[arg(long)]
    json: bool,
}

fn parse_piece_length_arg(raw: &str) -> Result<u64, String> {
    parse_piece_length(raw).map_err(|error| error.to_string())
}

fn parse_tiers(values: &[String]) -> Result<Vec<Vec<String>>> {
    let mut tiers = Vec::with_capacity(values.len());
    for value in values {
        let tier: Vec<String> = value
            .split(',')
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if tier.is_empty() {
            bail!("--announce-list tier {value:?} contains no URLs");
        }
        tiers.push(tier);
    }
    Ok(tiers)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    if args.announce.trim().is_empty() {
        bail!("--announce must not be empty");
    }
    let announce_list = parse_tiers(&args.announce_list)?;
    let options = CreateOptions {
        announce: Some(args.announce.trim().to_string()),
        announce_list,
        piece_length: args.piece_length,
        private: args.private,
        comment: args.comment,
        output: args.output,
        ..CreateOptions::default()
    };

    let created = create_torrent(&args.input, &options)
        .with_context(|| format!("creating torrent for {}", args.input.display()))?;

    if args.json {
        let payload = serde_json::json!({
            "info_hash": created.info_hash_hex(),
            "name": created.name,
            "piece_count": created.piece_count,
            "piece_length": options.piece_length,
            "total_size": created.total_size,
            "file_count": created.file_count,
            "output": created.path.display().to_string(),
        });
        println!("{payload}");
        return Ok(());
    }

    println!("info hash: {}", created.info_hash_hex());
    println!(
        "pieces: {} x {} bytes",
        created.piece_count, options.piece_length
    );
    println!(
        "total size: {} bytes in {} file(s)",
        created.total_size, created.file_count
    );
    println!("name: {}", created.name);
    println!("output: {}", created.path.display());
    Ok(())
}
