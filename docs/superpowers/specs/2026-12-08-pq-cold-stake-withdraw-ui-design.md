# Desktop PQ cold-stake withdrawal

**Status: implemented 2026-12-08.** Adds a Withdraw action for P2PQCS contracts
to the Staking page. The offline `vtorrent-cli cold-stake spend-pq` path stays
unchanged; this is the online desktop path.

## Intent

A desktop user can create, import, fund, and delegate a P2PQCS contract, but
cannot withdraw from it. The CLI can sign offline with the encrypted spending
seed, but that requires copying the funding transaction and an attestation out
of the app. When the local node is running, the app already knows the contract's
UTXO and can verify it directly, so the desktop should offer a normal
preview-then-broadcast withdrawal.

## Goals

- Withdraw from one P2PQCS contract output using the encrypted spending-key
  file, with the running local node.
- Show available amount, destination, amount, fee, and change before signing.
- Never send the spending seed over IPC. The backend loads the file, signs, and
  returns only the txid.
- Reuse `build_p2pqcs_spend`; no consensus, script, or daemon change.
- Add backend, UI, and Tauri tests.

## Non-goals

- Offline spends or attestation-file handling (the CLI path).
- Multi-input withdrawals; one funding output per withdrawal.
- P2SH-wrapped P2PQCS withdrawal from the desktop. Desktop-created contracts are
  raw P2PQCS; the CLI retains the `--redeem-script` path for wrapped contracts.
- P2CS desktop withdrawal; this slice is P2PQCS only.
- Web/RPC wallet support; PQ cold-stake actions remain desktop-only.
- Changing the P2PQCS script, locktime, or producer rules.

## Approaches considered

1. **Two-step quote then spend (chosen).** `quote_pq_cold_stake_spend` selects
   the largest unspent contract output, validates the entered amount/fee/change,
   and stores a short-lived quote. `spend_pq_cold_stake` rechecks the outpoint,
   loads the encrypted spending key, verifies it against the script, signs,
   admits to the mempool, and relays. The UI reviews the quote before asking for
   the spending-key passphrase.
2. **One-shot command.** Simpler, but signs before the user sees the exact
   change and fee. Rejected for a cold-key flow.
3. **Shared wallet-service builder plus an RPC endpoint.** Better for a future
   web wallet, but adds daemon/RPC surface and a remote authorization model.
   Rejected for the desktop scope.

## Flow

1. The PQ contract row gets a **Withdraw** action.
2. The form defaults the destination and change address to the wallet's default
   `V…` address and the fee to 10,000 sat. Destination may be `V…` or `Q…`;
   change may be left blank to use the default address.
3. **Review** calls the quote command. The node must be running. The quote
   returns the selected outpoint, available amount, amount, fee, change, and
   destination, and stores the terms under a random quote id for five minutes.
4. The review panel shows those values and the contract label. Continuing asks
   for the encrypted spending-key file and its passphrase.
5. **Sign and broadcast** consumes the quote, rechecks that the outpoint is
   still unspent in the chain and mempool, rebuilds with
   `build_p2pqcs_spend`, admits with the chain fee, relays via `tx_submit`, and
   returns the txid. The panel shows the txid and the contract's remaining
   unspent balance.

The transaction locktime is the contract's `locktime`, so a timelocked P2PQCS
output can be spent once the chain reaches it. The builder still enforces the
script locktime, dust, minimum fee, and exact-sum rule when no change output is
created.

## Backend

New Tauri commands in `vtorrent-tauri/src/commands/wallet.rs`:

- `quote_pq_cold_stake_spend(script_pubkey, to_address, amount_satoshis,
  fee_satoshis, change_address?) -> PqColdStakeSpendQuote`
- `spend_pq_cold_stake(quote_id, spending_key_path,
  spending_key_passphrase) -> txid`

`PqColdStakeSpendQuote` returns `quote_id`, selected `utxo_txid`/`utxo_vout`,
`available_satoshis`, `amount_satoshis`, `fee_satoshis`, `change_satoshis`,
`change_address`, `lock_time`, and `network`.

Quote selection filters chain UTXOs by the contract script and drops any
outpoint already spent in the mempool. It selects the largest output. If the
wallet's default address is unavailable, the UI must supply a change address.
The quote also refuses a fee above 10% of the selected output, matching the CLI
safety cap.

The quote is stored in a new `prepared_pq_spends` map (five-minute TTL, random
128-bit id). The map is cleared wherever `prepared_sends` is cleared: create,
open, lock, and restore/replace wallet. The confirm step pops the quote,
rechecks the selected outpoint, and rejects if it was spent. The quote does not
contain a signature or the spending seed.

The spending-key file is loaded with
`vtorrent_wallet::pq_cold_stake_export::load_pq_spending_key`. The seed is
decoded, the `Q…` address is checked against the contract's spending hash by
`build_p2pqcs_spend`, and the passphrase buffer is zeroized. No wallet passphrase
or 2FA is required: the cold key file is the spending authority, and the wallet
does not hold that key.

## UI

`StakingPage`'s `ColdStakePanel` gains a `PqWithdrawPanel` for the selected PQ
contract. It uses `output_script_for_address` for destination validation and
shows the quote before enabling the file picker and signing step. The existing
desktop gate applies; web mode reports that the desktop app is required.

## Tests

- Tauri: create and fund a P2PQCS contract in the existing regtest harness,
  quote, spend with the exported key, admit, mine, and assert the contract UTXO
  is spent on chain.
- Tauri: no node, no unspent output, amount plus fee above available, and an
  expired/spent quote are refused with actionable errors.
- Tauri: a spending key that does not match the contract is refused before
  admission.
- UI: the Withdraw panel renders, review shows the quote values, and confirm
  invokes the spend command with the selected quote id.
- Full Tauri test-util suite, UI tests, fmt, and clippy.

## Rollout

No daemon or RPC change, so the eventual soak image is unaffected. Update
`docs/superpowers/specs/2026-12-06-pq-cold-stake-ui-design.md`, the mainnet
readiness PQ withdrawal item, and the release notes to say the desktop path is
available alongside the CLI.

## Open decisions settled

- Online, sign and broadcast: chosen.
- Two-step preview: chosen.
- One output per withdrawal: accepted for this slice.
- File path is requested on each withdrawal because the wallet does not store
  it.

## Verification

- `cargo test -p vtorrent-tauri --features test-util` — full Tauri suite passed,
  including the quote/spend, spent-outpoint, wrong-key, expired-quote, locktime,
  and quote-lifecycle tests.
- `cargo clippy -p vtorrent-tauri --features test-util --all-targets -- -D
  warnings` and `cargo fmt --all -- --check` — clean.
- UI `pnpm test` — 86 passed; lint and `tsc --noEmit` clean.
