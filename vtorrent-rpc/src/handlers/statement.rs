//! Wallet period statements: deterministic balance/flows summary and
//! date-ranged transaction export over the bounded wallet history scan.

use axum::{
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::error::{RpcError, RpcResult};
use crate::handlers::earnings::{compute_earnings, EarningsSummary};
use crate::handlers::wallet::{
    csv_field, format_unix_utc, wallet_history_addresses, wallet_history_scripts,
};
use crate::handlers::wallet_meta::{load_meta_for_wallet, WalletMeta};
use crate::state::AppState;
use vtorrent_node::chain::{WalletStatementScan, WalletStatementTx};

const COIN: u64 = 100_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatementFormat {
    Json,
    Csv,
}

#[derive(Debug, Clone)]
pub struct StatementOptions {
    pub from: Option<u64>,
    pub to: Option<u64>,
    pub include_notes: bool,
    format: StatementFormat,
}

impl StatementOptions {
    pub fn from_params(params: &HashMap<String, String>) -> RpcResult<Self> {
        let from = parse_timestamp(params.get("from"), "from")?;
        let to = parse_timestamp(params.get("to"), "to")?;
        validate_range(from, to)?;
        let format = parse_format(params.get("format").map(String::as_str).unwrap_or("json"))?;
        let include_notes = parse_bool_flag(params.get("include_notes"), "include_notes")?;
        Ok(Self {
            from,
            to,
            include_notes,
            format,
        })
    }

    pub fn json(from: Option<u64>, to: Option<u64>, include_notes: bool) -> RpcResult<Self> {
        validate_range(from, to)?;
        Ok(Self {
            from,
            to,
            include_notes,
            format: StatementFormat::Json,
        })
    }

    pub fn export(
        from: Option<u64>,
        to: Option<u64>,
        include_notes: bool,
        format: &str,
    ) -> RpcResult<Self> {
        validate_range(from, to)?;
        Ok(Self {
            from,
            to,
            include_notes,
            format: parse_format(format.trim())?,
        })
    }
}

fn parse_format(raw: &str) -> RpcResult<StatementFormat> {
    match raw {
        "" | "json" => Ok(StatementFormat::Json),
        "csv" => Ok(StatementFormat::Csv),
        other => Err(RpcError::BadRequest(format!(
            "unsupported statement format '{other}' (use json or csv)"
        ))),
    }
}

fn parse_timestamp(raw: Option<&String>, name: &str) -> RpcResult<Option<u64>> {
    let Some(raw) = raw.map(|value| value.trim()) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    raw.parse::<u64>()
        .map(Some)
        .map_err(|_| RpcError::BadRequest(format!("{name} must be a Unix timestamp in seconds")))
}

fn parse_bool_flag(raw: Option<&String>, name: &str) -> RpcResult<bool> {
    match raw
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") | Some("0") | Some("false") | Some("no") | Some("off") => Ok(false),
        Some("1") | Some("true") | Some("yes") | Some("on") => Ok(true),
        Some(other) => Err(RpcError::BadRequest(format!(
            "{name} must be a boolean flag (got '{other}')"
        ))),
    }
}

fn validate_range(from: Option<u64>, to: Option<u64>) -> RpcResult<()> {
    if let (Some(from), Some(to)) = (from, to) {
        if from > to {
            return Err(RpcError::BadRequest(
                "from must be less than or equal to to".into(),
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct StatementTransaction {
    pub txid: String,
    pub block_height: u32,
    pub timestamp: u32,
    pub date: String,
    pub confirmations: u32,
    pub direction: String,
    pub category: String,
    pub amount_sats: u64,
    pub amount_vtr: String,
    pub fee_sats: u64,
    pub fee_vtr: String,
    pub net_sats: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counterparty: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct WalletStatement {
    pub from: Option<u64>,
    pub to: Option<u64>,
    pub as_of_height: u32,
    pub as_of_timestamp: u32,
    pub scan_from_height: u32,
    pub history_truncated: bool,
    pub opening_balance_sats: i64,
    pub closing_balance_sats: i64,
    pub total_in_sats: u64,
    pub total_out_sats: u64,
    pub total_fees_sats: u64,
    pub earnings: EarningsSummary,
    pub transactions: Vec<StatementTransaction>,
}

fn format_vtr_8dp(sats: u64) -> String {
    format!("{}.{:08}", sats / COIN, sats % COIN)
}

fn category_for(row: &WalletStatementTx) -> &'static str {
    match row.tx_type.as_str() {
        "coinstake" => "stake_reward",
        "legacy_claim" => "legacy_claim",
        "atomic_swap" => "swap",
        "torrent_incentive" => {
            if row.direction == "receive" {
                "torrent_earned"
            } else {
                "torrent_paid"
            }
        }
        _ if row.direction == "send" => "send",
        _ => "receive",
    }
}

pub(crate) fn assemble_statement(
    scan: WalletStatementScan,
    tip_height: u32,
    tip_timestamp: u32,
    options: &StatementOptions,
    meta: &WalletMeta,
    earnings: EarningsSummary,
) -> WalletStatement {
    let contacts: HashMap<&str, &str> = meta
        .contacts
        .iter()
        .map(|contact| (contact.address.as_str(), contact.name.as_str()))
        .collect();
    let mut opening_balance_sats: i64 = 0;
    let mut period_net_sats: i64 = 0;
    let mut total_in_sats: u64 = 0;
    let mut total_out_sats: u64 = 0;
    let mut total_fees_sats: u64 = 0;
    let mut transactions = Vec::new();
    let scan_floor = scan.scan_floor;
    let history_truncated = scan_floor > 0 || scan.missing_block_bodies > 0;

    for row in scan.rows {
        let timestamp = u64::from(row.timestamp);
        let net = row.received as i64 - row.sent as i64;
        if options.from.is_some_and(|from| timestamp < from) {
            opening_balance_sats += net;
            continue;
        }
        if options.to.is_some_and(|to| timestamp > to) {
            continue;
        }
        period_net_sats += net;
        let direction = if row.direction == "send" { "out" } else { "in" };
        let fee_sats = if direction == "out" { row.fee } else { 0 };
        if direction == "out" {
            total_out_sats = total_out_sats.saturating_add(row.amount);
            total_fees_sats = total_fees_sats.saturating_add(fee_sats);
        } else {
            total_in_sats = total_in_sats.saturating_add(net.max(0) as u64);
        }
        let counterparty = row.counterparty.as_deref().map(|address| {
            contacts
                .get(address)
                .map(|name| (*name).to_string())
                .unwrap_or_else(|| address.to_string())
        });
        let note = if options.include_notes {
            meta.notes.get(&row.txid).cloned()
        } else {
            None
        };
        let category = category_for(&row).to_string();
        transactions.push(StatementTransaction {
            txid: row.txid,
            block_height: row.height,
            timestamp: row.timestamp,
            date: format_unix_utc(row.timestamp),
            confirmations: tip_height.saturating_sub(row.height) + 1,
            direction: direction.to_string(),
            category,
            amount_sats: row.amount,
            amount_vtr: format_vtr_8dp(row.amount),
            fee_sats,
            fee_vtr: format_vtr_8dp(fee_sats),
            net_sats: net,
            counterparty,
            note,
        });
    }

    WalletStatement {
        from: options.from,
        to: options.to,
        as_of_height: tip_height,
        as_of_timestamp: tip_timestamp,
        scan_from_height: scan_floor,
        history_truncated,
        opening_balance_sats,
        closing_balance_sats: opening_balance_sats + period_net_sats,
        total_in_sats,
        total_out_sats,
        total_fees_sats,
        earnings,
        transactions,
    }
}

pub async fn build_wallet_statement(
    state: &AppState,
    addresses: &[String],
    scripts: &[Vec<u8>],
    wallet_path: Option<&Path>,
    options: &StatementOptions,
) -> RpcResult<WalletStatement> {
    let meta = load_meta_for_wallet(wallet_path);
    let window = if options.from.is_some() || options.to.is_some() {
        "custom".to_string()
    } else {
        "all".to_string()
    };
    let earnings = compute_earnings(
        state,
        window,
        options.from,
        options.to,
        Some(addresses),
        Some(scripts),
    )
    .await;
    let (scan, tip_height, tip_timestamp) = {
        let chain = state.chain.lock().await;
        let tip = chain.best_height();
        let timestamp = chain
            .get_header_at_height(tip)
            .map(|header| header.timestamp)
            .unwrap_or(0);
        let scan = chain.get_wallet_statement_rows(addresses, scripts);
        (scan, tip, timestamp)
    };
    Ok(assemble_statement(
        scan,
        tip_height,
        tip_timestamp,
        options,
        &meta,
        earnings,
    ))
}

pub fn render_statement_csv(statement: &WalletStatement) -> String {
    let mut csv = String::from(
        "date,txid,direction,counterparty,amount_vtr,fee_vtr,confirmations,block_height,category,note\n",
    );
    for tx in &statement.transactions {
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{}\n",
            csv_field(&tx.date),
            csv_field(&tx.txid),
            csv_field(&tx.direction),
            csv_field(tx.counterparty.as_deref().unwrap_or("")),
            csv_field(&tx.amount_vtr),
            csv_field(&tx.fee_vtr),
            tx.confirmations,
            tx.block_height,
            csv_field(&tx.category),
            csv_field(tx.note.as_deref().unwrap_or("")),
        ));
    }
    csv
}

fn render_statement(statement: &WalletStatement, format: StatementFormat) -> RpcResult<String> {
    match format {
        StatementFormat::Csv => Ok(render_statement_csv(statement)),
        StatementFormat::Json => serde_json::to_string_pretty(statement)
            .map_err(|error| RpcError::Internal(format!("statement serialize failed: {error}"))),
    }
}

/// Build a deterministic backend-rendered statement export for RPC/Tauri.
pub async fn build_wallet_statement_export(
    state: &AppState,
    addresses: &[String],
    scripts: &[Vec<u8>],
    wallet_path: Option<&Path>,
    options: &StatementOptions,
) -> RpcResult<String> {
    let statement = build_wallet_statement(state, addresses, scripts, wallet_path, options).await?;
    render_statement(&statement, options.format)
}

/// GET /api/v1/wallet/statement
pub async fn get_wallet_statement(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> RpcResult<Response> {
    let options = StatementOptions::from_params(&params)?;
    let addresses = wallet_history_addresses(&state).await;
    let scripts = wallet_history_scripts(&state).await;
    let statement = build_wallet_statement(
        &state,
        &addresses,
        &scripts,
        state.wallet_path.as_deref(),
        &options,
    )
    .await?;

    if options.format == StatementFormat::Csv {
        return Ok((
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"vtorrent-statement.csv\"".to_string(),
                ),
                (header::CACHE_CONTROL, "no-store".to_string()),
            ],
            render_statement(&statement, StatementFormat::Csv)?,
        )
            .into_response());
    }

    Ok((
        [
            (header::CONTENT_TYPE, "application/json".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        render_statement(&statement, StatementFormat::Json)?,
    )
        .into_response())
}

/// Shared JSON builder for Tauri's statement command.
pub async fn build_wallet_statement_response(
    state: &AppState,
    addresses: &[String],
    scripts: &[Vec<u8>],
    wallet_path: Option<&Path>,
    from: Option<u64>,
    to: Option<u64>,
    include_notes: bool,
) -> RpcResult<Json<WalletStatement>> {
    let options = StatementOptions::json(from, to, include_notes)?;
    Ok(Json(
        build_wallet_statement(state, addresses, scripts, wallet_path, &options).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        txid: &str,
        height: u32,
        timestamp: u32,
        direction: &str,
        amount: u64,
        received: u64,
        sent: u64,
    ) -> WalletStatementTx {
        WalletStatementTx {
            txid: txid.into(),
            height,
            timestamp,
            tx_type: if direction == "stake" {
                "coinstake".into()
            } else {
                "transfer".into()
            },
            direction: direction.into(),
            amount,
            fee: sent.saturating_sub(received).saturating_sub(amount),
            received,
            sent,
            counterparty: None,
        }
    }

    fn scan(rows: Vec<WalletStatementTx>) -> WalletStatementScan {
        WalletStatementScan {
            rows,
            scan_floor: 0,
            missing_block_bodies: 0,
        }
    }

    fn empty_earnings() -> EarningsSummary {
        EarningsSummary {
            window: "custom".into(),
            staking: crate::handlers::earnings::StakingEarnings {
                rewards_sats: 0,
                blocks: 0,
            },
            torrents: crate::handlers::earnings::TorrentEarnings {
                earned_sats: 0,
                paid_sats: 0,
                sessions: 0,
                uploaded_bytes: 0,
                downloaded_bytes: 0,
                failed_sessions: 0,
            },
            swaps: crate::handlers::earnings::SwapEarnings {
                completed: 0,
                open: 0,
            },
            total_earned_sats: 0,
            as_of_height: 4,
        }
    }

    #[test]
    fn period_statement_balances_and_categories_are_consistent() {
        let mut receive = row("aa", 1, 100, "receive", 10_000, 10_000, 0);
        receive.counterparty = Some("Vsource".into());
        let send = row("bb", 2, 200, "send", 4_000, 5_500, 10_000);
        let stake = row("cc", 3, 300, "stake", 250, 10_000, 9_750);
        let after = row("dd", 4, 400, "receive", 1_000, 1_000, 0);
        let options = StatementOptions::json(Some(150), Some(350), false).unwrap();
        let meta = WalletMeta {
            contacts: vec![crate::handlers::wallet_meta::Contact {
                name: "Alice".into(),
                address: "Vdestination".into(),
                note: None,
                created_at: 1,
            }],
            notes: [("bb".to_string(), "rent".to_string())]
                .into_iter()
                .collect(),
        };
        let statement = assemble_statement(
            scan(vec![receive, send, stake, after]),
            4,
            400,
            &options,
            &meta,
            empty_earnings(),
        );
        assert_eq!(statement.opening_balance_sats, 10_000);
        assert_eq!(statement.total_in_sats, 250);
        assert_eq!(statement.total_out_sats, 4_000);
        assert_eq!(statement.total_fees_sats, 500);
        assert_eq!(statement.closing_balance_sats, 5_750);
        assert_eq!(
            statement.opening_balance_sats + statement.total_in_sats as i64
                - statement.total_out_sats as i64
                - statement.total_fees_sats as i64,
            statement.closing_balance_sats
        );
        assert_eq!(statement.transactions.len(), 2);
        assert_eq!(statement.transactions[0].category, "send");
        assert_eq!(statement.transactions[0].direction, "out");
        assert_eq!(statement.transactions[0].amount_vtr, "0.00004000");
        assert_eq!(statement.transactions[0].fee_vtr, "0.00000500");
        assert_eq!(statement.transactions[0].net_sats, -4_500);
        assert_eq!(statement.transactions[1].category, "stake_reward");
        assert_eq!(statement.transactions[1].direction, "in");
        assert_eq!(statement.transactions[1].net_sats, 250);
        assert!(statement.transactions.iter().all(|tx| tx.note.is_none()));
    }

    #[test]
    fn notes_are_opt_in_and_counterparty_uses_contact_name() {
        let mut receive = row("aa", 1, 100, "receive", 10_000, 10_000, 0);
        receive.counterparty = Some("Vsource".into());
        let meta = WalletMeta {
            contacts: vec![crate::handlers::wallet_meta::Contact {
                name: "Alice, Inc".into(),
                address: "Vsource".into(),
                note: None,
                created_at: 1,
            }],
            notes: [("aa".to_string(), "invoice \"42\"".to_string())]
                .into_iter()
                .collect(),
        };

        let hidden = assemble_statement(
            scan(vec![receive.clone()]),
            1,
            100,
            &StatementOptions::json(None, None, false).unwrap(),
            &meta,
            empty_earnings(),
        );
        let shown = assemble_statement(
            scan(vec![receive]),
            1,
            100,
            &StatementOptions::json(None, None, true).unwrap(),
            &meta,
            empty_earnings(),
        );
        assert_eq!(
            hidden.transactions[0].counterparty.as_deref(),
            Some("Alice, Inc")
        );
        assert!(hidden.transactions[0].note.is_none());
        assert_eq!(
            shown.transactions[0].note.as_deref(),
            Some("invoice \"42\"")
        );
        let csv = render_statement_csv(&shown);
        assert!(csv.starts_with(
            "date,txid,direction,counterparty,amount_vtr,fee_vtr,confirmations,block_height,category,note\n"
        ));
        assert!(csv.contains("\"Alice, Inc\""));
        assert!(csv.contains("\"invoice \"\"42\"\"\""));
        assert!(csv.contains("0.00010000"));
    }

    #[test]
    fn missing_block_bodies_mark_history_truncated() {
        let statement = assemble_statement(
            WalletStatementScan {
                rows: Vec::new(),
                scan_floor: 0,
                missing_block_bodies: 1,
            },
            10,
            100,
            &StatementOptions::json(None, None, false).unwrap(),
            &WalletMeta::default(),
            empty_earnings(),
        );
        assert!(statement.history_truncated);
    }

    #[test]
    fn statement_options_reject_invalid_ranges_and_formats() {
        let mut params = HashMap::from([
            ("from".to_string(), "10".to_string()),
            ("to".to_string(), "20".to_string()),
            ("format".to_string(), "json".to_string()),
            ("include_notes".to_string(), "true".to_string()),
        ]);
        let options = StatementOptions::from_params(&params).unwrap();
        assert_eq!(options.from, Some(10));
        assert_eq!(options.to, Some(20));
        assert!(options.include_notes);
        assert_eq!(options.format, StatementFormat::Json);

        params.insert("from".into(), "30".into());
        assert!(StatementOptions::from_params(&params).is_err());
        params.insert("from".into(), "10".into());
        params.insert("format".into(), "pdf".into());
        assert!(StatementOptions::from_params(&params).is_err());
        params.insert("format".into(), "csv".into());
        params.insert("from".into(), "not-a-number".into());
        assert!(StatementOptions::from_params(&params).is_err());
        params.insert("from".into(), "10".into());
        params.insert("include_notes".into(), "maybe".into());
        assert!(StatementOptions::from_params(&params).is_err());
    }
}
