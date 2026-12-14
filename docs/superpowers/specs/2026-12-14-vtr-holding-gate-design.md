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
- Outputs at the staking address, including P2CS contracts delegated to it;
- Registered cold-stake scripts.

Outpoints are deduplicated, so a change address that is also the staking address
counts once. Unconfirmed outputs do not count. The check does not subtract swap
reservations or incentive debt.

## Enforcement

- `add_torrent_metainfo` calls `require_vtr_holding` after the wallet unlock
  checks and before creating a session.
- `resume_torrent_session` calls it only when the session is incomplete. A
  complete session may resume to seed.
- A failed check leaves the session paused and starts no engine.
- An active transfer is not interrupted if the balance later falls. The next add
  or resume is blocked.
- The error states the required and current balances, for example:
  "Adding a torrent requires holding at least 100.00 VTR; this wallet has 0.00 VTR.
  Staked and delegated VTR count."

## Configuration

| Surface | Default | Override |
|---|---|---|
| RPC library tests | 0 | Set `AppState.vtr_min_holding_sats` |
| Daemon | 100 VTR | `--vtr-min-holding-vtr` |
| Desktop public testnet and mainnet | 100 VTR | `VTR_MIN_HOLDING_VTR` |
| Desktop local regtest | 0 | `VTR_MIN_HOLDING_VTR` |

The threshold is a plain `u64` satoshi count in `AppState`. The daemon converts
the decimal VTR flag once at startup. The desktop does the same after building
the RPC state.

## UI

`GET /api/v1/torrent/settings` includes `vtr_min_holding_sats`. The desktop add
form shows the requirement. The server error shows the shortfall when an add or
resume fails. The wallet page remains the place to read the current balance.

## Tests

- `confirmed_wallet_funds_satisfy_the_holding_policy` funds a wallet address with
  a coinbase block and asserts the qualifier and gate pass.
- `holding_policy_reports_the_shortfall` asserts a zero-balance wallet is rejected
  with the required and current amounts.
- `resume_requires_the_configured_vtr_holding` asserts a failed resume leaves the
  session paused.
- `add_torrent_requires_the_configured_vtr_holding` asserts the add path returns
  the gate error and creates no session.
- The Torrent page test confirms the requirement is shown in the add form.

## Open issues

- Subtract swap reservations and outstanding incentive debt if the policy should
  count only free funds.
- Recheck before a retry starts a new transfer, not only at add and resume.
- Reuse the helper for chat sends when the messaging surface lands.
