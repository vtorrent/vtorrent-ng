# VTR holding gate

Date: 2026-12-14
Status: implemented
Scope: `vtorrent-rpc`, `vtorrent-daemon`, `vtorrent-tauri`, `vtorrent-ui`

## Intent

Give VTR a practical holding use case without charging per download or message.
Browsing stays free. Adding or resuming a torrent download requires a confirmed
holding of 100 VTR. Chat will reuse the same check.

## Qualifying balance

`qualifying_vtr_balance` sums confirmed outputs owned by the wallet:

- Spendable outputs at the hot wallet change and PQ addresses;
- Staking-address P2PKH or P2PQH outputs;
- P2CS scripts registered to this wallet in the cold-stake registry.

A P2CS output matched only by the staking address is not counted. A staking
service cannot qualify with delegated funds it cannot spend. Outpoints are
deduplicated.

Each output must be at least `vtr_min_holding_age_secs` old. Unconfirmed outputs
do not count. Mempool inputs spending a qualifying output are subtracted from the
balance. The check does not subtract swap reservations or incentive debt.

## Enforcement

- `add_torrent_metainfo` calls `require_vtr_holding` after the wallet unlock
  checks and before creating a session.
- `resume_torrent_session` calls it only when the session is incomplete. A
  complete session may resume to seed.
- `spawn_torrent_engine` checks before every engine attempt and runs a 60-second
  watcher while the engine is active. If the balance falls, it cancels the
  engine and pauses the session with the shortfall.
- A failed check leaves the session paused and starts no engine.
- The error states the required and current balances, for example:
  "Adding a torrent requires holding at least 100.00 VTR; this wallet has 0.00 VTR.
  Staked and delegated VTR count."

## Configuration

| Surface | Holding | Age | Overrides |
|---|---|---|---|
| RPC library tests | 0 | 0 | Set the `AppState` fields |
| Daemon | 100 VTR | 1 hour | `--vtr-min-holding-vtr`, `--vtr-min-holding-age-secs` |
| Desktop public testnet | 100 VTR | 1 hour | `VTR_MIN_HOLDING_VTR`, `VTR_MIN_HOLDING_AGE_SECS` |
| Desktop mainnet | 100 VTR | 24 hours | Same |
| Desktop local regtest | 0 | 0 | Same |

The threshold and age are plain fields in `AppState`. The daemon converts the
decimal VTR flag once at startup. The desktop does the same after building the
RPC state.

## Hard limit

This is a local policy in an open-source client. A modified client can skip it.
Hard enforcement requires an on-chain bond or seeders and trackers that verify a
holding proof. The current layers close the cheap bypasses: moving the same coins
between wallets, moving funds after the download starts, counting delegated
staking funds, and spending the balance while the download runs.

## UI

`GET /api/v1/torrent/settings` includes `vtr_min_holding_sats` and
`vtr_min_holding_age_secs`. The desktop add form shows the requirement and age.
The server error shows the shortfall when an add or resume fails. The wallet page
remains the place to read the current balance.

## Tests

- `confirmed_wallet_funds_satisfy_the_holding_policy` funds a wallet address with
  a coinbase block and asserts the qualifier and gate pass with an age threshold.
- `holding_age_filters_outputs_that_are_too_new` asserts a large age threshold
  excludes the output.
- `staking_pool_delegations_do_not_count_without_the_spending_key` funds a P2CS
  delegated to the staking address, asserts it does not count, then registers the
  script and asserts it does.
- `holding_policy_reports_the_shortfall` asserts a zero-balance wallet is rejected
  with the required and current amounts.
- `holding_watch_reports_a_shortfall` advances the clock and asserts the
  continuous check returns the shortfall.
- `resume_requires_the_configured_vtr_holding` asserts a failed resume leaves the
  session paused.
- `add_torrent_requires_the_configured_vtr_holding` asserts the add path returns
  the gate error and creates no session.
- The Torrent page test confirms the requirement is shown in the add form.

## Open issues

- Subtract swap reservations and outstanding incentive debt if the policy should
  count only free funds.
- Decide whether 100 VTR should unlock the wallet or reserve one active download
  slot per 100 VTR.
- Reuse the helper for chat sends when the messaging surface lands.
- Hard enforcement beyond the local client needs an on-chain bond or service-side
  holding proofs.
