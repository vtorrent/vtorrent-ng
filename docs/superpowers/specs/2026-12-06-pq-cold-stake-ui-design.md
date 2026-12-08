# PQ cold-stake Tauri/UI design

**Status: implemented 2026-12-06; withdrawal addendum 2026-12-08.** Scope: the
desktop commands and Staking page needed to create, import, fund, delegate, and
withdraw from an ML-DSA P2PQCS cold-stake contract. The wallet/offline-spend
slice was already implemented.

## Intent

The wallet can generate, export, restore, and spend a PQ cold-stake contract,
but the desktop surface still only offers P2CS. A user cannot create a PQ
contract, fund it, hand the hot key to a staking node, or start staking from a
pasted hot-key package.

v2.0.0 is PQ-native, so new cold-stake contracts default to ML-DSA/P2PQCS.
The existing P2CS flow remains available behind a clearly labelled legacy
toggle.

## Goals

- Tauri commands to create, import, and fund a P2PQCS contract.
- A hot-key package the owner can give to a staking node.
- `start_staking` accepts an imported PQ hot seed, verifies it against the
  `Q…` staking address, and starts the existing P2PQCS producer path.
- The owner’s own wallet can start or resume staking from the hot seed stored in
  `pq_cold_stake`, without re-pasting a package.
- PQ cold-stake funding can spend both `V…` P2PKH and `Q…` P2PQH UTXOs.
- UI: PQ is the default scheme; ECDSA is a legacy toggle using the existing
  commands unchanged.
- The cold spending seed never crosses IPC. Only the hot staking seed and the
  encrypted export path do.

## Withdrawal addendum (2026-12-08)

The desktop now offers an online withdrawal for a raw P2PQCS contract. The
local node selects the contract's largest unspent output and validates the
entered amount, fee, change, and contract locktime. A five-minute quote records
the exact outpoint and terms; the user reviews available/amount/fee/change,
then supplies the encrypted spending-key file and its passphrase. The backend
rechecks the outpoint, signs the cold branch, admits the transaction to the
mempool, and relays it. The spending seed never crosses IPC. The CLI remains the
offline and P2SH-wrapped path.

## Non-goals

- The web/RPC hot-wallet path. The RPC explicitly rejects `Q…` staking today.
  PQ cold-stake UI actions are Tauri-only; web mode reports that the desktop app
  is required.
- Multi-input or P2SH-wrapped desktop withdrawal. The desktop spends one raw
  P2PQCS output per withdrawal; the CLI retains the offline and P2SH paths.
- Persisting an imported session-only hot key. It is re-pasted after restart.
- P2PQCS governance vote ownership and SPV proof verification.
- Changing P2PQCS consensus, script, or producer rules.
- Replacing the P2CS wallet/export/UI paths.

## Approaches considered

1. **Parallel PQ commands, shared funding helper (chosen).** Add
   `create_pq_cold_stake`, `import_pq_cold_stake`, and `fund_pq_cold_stake`, a
   `PqColdStakeKeys` DTO, an optional `staking_pq_seed` on `start_staking`, and
   `Wallet::pq_staking_keypair_for_address`. The existing P2CS commands and
   tests stay untouched; the two funders share an internal authorization,
   mempool-admission, and broadcast helper. Clear types, no nullable secrets.
2. **Scheme-tagged unified commands.** Add `scheme` to `create_cold_stake`,
   classify either script in `fund_cold_stake`, and return a DTO with optional
   `staking_wif`/`staking_seed`. Less duplication, but nullable secrets and
   changes to the shipped P2CS DTO/tests.
3. **PQ-only panel with a link to P2CS.** Smallest backend diff, but duplicates
   funding logic and does not give the legacy toggle first-class treatment.

## Tauri command surface

```rust
#[derive(Serialize)]
pub struct PqColdStakeKeys {
    pub script_pubkey: String,
    pub script_hash: String,
    pub has_staking_key: bool,
    pub staking_seed: Option<zeroize::Zeroizing<String>>,
    pub spending_key_file: Option<String>,
    pub staking_address: String,
    pub spending_address: String,
    pub locktime: u32,
    pub label: Option<String>,
    pub created_at: u64,
}
```

`staking_seed` is `None` for an imported spend-only record and for every listing
row; `has_staking_key` says whether the wallet can stake from the record.
`spending_key_file` is known only in the response that created or imported the
record; the wallet does not store the path. The DTO never has a spending seed
field.

```rust
pub async fn create_pq_cold_stake(
    state: State<'_, AppState>,
    locktime: u32,
    label: Option<String>,
    spending_key_passphrase: String,
    export_path: Option<String>,
) -> Result<PqColdStakeKeys>;

pub async fn import_pq_cold_stake(
    state: State<'_, AppState>,
    spending_key_path: String,
    spending_key_passphrase: String,
    label: Option<String>,
) -> Result<PqColdStakeKeys>;

pub async fn get_pq_cold_stake_contracts(
    state: State<'_, AppState>,
) -> Result<Vec<PqColdStakeKeys>>;

pub async fn reveal_pq_cold_stake_package(
    state: State<'_, AppState>,
    script_pubkey: String,
) -> Result<PqColdStakeKeys>;

pub async fn fund_pq_cold_stake(
    state: State<'_, AppState>,
    script_pubkey: String,
    amount_satoshis: u64,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<String>;
```

`get_pq_cold_stake_contracts` maps `Wallet::pq_cold_stake_keys()` and always
returns `staking_seed: None`; it reports `has_staking_key` so the UI knows
whether a package can be revealed. `reveal_pq_cold_stake_package` looks up the
contract by its script and returns the hot seed only for a record that stores
one; a spend-only record is an error. The UI calls it only from “Show package”.
The listing is used to select, inspect, fund, or start staking an existing
contract after a restart.

`create_pq_cold_stake` follows the P2CS create sequence: validate the locktime
(0 or `<= 2_100_000_000`), generate without recording, export with the dedicated
passphrase, decrypt the export and require an exact round-trip, register the
script hash, record, persist the wallet, and add the script to the session
`cold_stake_scripts` set. The set is scheme-agnostic.

`import_pq_cold_stake` loads the export, calls
`Wallet::restore_pq_cold_stake_from_export(export, label)`, registers the hash,
persists, and adds the script to the session set. The resulting record is
spend-only. The restore helper takes the optional label so the imported record
keeps the operator’s name instead of being hardcoded to `None`.

`fund_pq_cold_stake` validates `P2PQCS` and the locktime ceiling, requires the
wallet passphrase and 2FA when enabled, requires the script to be in the
registry, the session set, or `Wallet::has_pq_cold_stake_script`, then spends
both `V…` and `Q…` UTXOs. Change goes to the wallet’s default `V…` address.
It shares one internal funder with `fund_cold_stake`: authorization, mempool
admission, broadcast, and activity-journal recording are identical; only script
validation and the UTXO/key sources differ.

`vtorrent-wallet-service` gains:

```rust
pub fn build_payment_to_script_with_keys_and_pq(
    utxos: &[vtorrent_node::chain::Utxo],
    script_pubkey: Vec<u8>,
    change_address: &str,
    amount_satoshis: u64,
    fee_rate: u64,
    wifs: &[&str],
    pq_keys: Vec<PqKeypair>,
) -> Result<Transaction, WalletError>;
```

## Staking start

`start_staking` gains:

```rust
staking_pq_seed: Option<String>
```

For a `Q…` address:

- `staking_wif` must be absent.
- If `staking_pq_seed` is supplied, decode the 32-byte seed, build
  `PqKeypair`, and require its address to equal the requested address. Use that
  key; mark the key imported.
- Otherwise resolve `Wallet::pq_staking_keypair_for_address(address)`, which
  checks `pq_keys` first and then the hot seeds in `pq_cold_stake`.
- If neither resolves, return the existing “not owned by this wallet” error.

For a `V…` address, the path is unchanged.

`resume_pq_staking` (the `start_node` hook) uses
`pq_staking_keypair_for_address`, so an owner who starts the node with the
wallet unlocked resumes staking on their own P2PQCS contract. `open_wallet`
keeps its current `StakingCommand::Stop`: unlocking a wallet does not silently
restart staking. An imported session-only key is not persisted and must be
re-pasted; the UI already states this.

`get_staking_status` treats a `Q…` staking address as owned when
`pq_staking_keypair_for_address` resolves it, in addition to the existing
`wallet_change_address` and imported-key checks. This keeps the readiness card,
dashboard, and “not owned” warning honest for owner-resolved cold-stake keys
whose change address is a `V…` address. `staking_key_imported` stays true only
for a pasted key, so the persisted intent does not mislabel an owner start.

## UI

`ColdStakeScheme = 'pq' | 'ecdsa'`, default `'pq'`.

- The panel header gets a two-button scheme toggle:
  “Post-quantum (recommended)” and “Legacy ECDSA”.
- PQ mode:
  - generate uses `createPqColdStake`;
  - shows the raw P2PQCS script, script hash, hot `Q…` address, cold `Q…`
    address, hot-key package, and export path;
  - the package is JSON:
    ```json
    {
      "version": 1,
      "kind": "vtorrent-cold-stake-pq-staking",
      "staking_address": "Q…",
      "script_pubkey": "<hex>",
      "staking_seed": "<hex>",
      "locktime": 0
    }
    ```
  - funding is disabled until the user confirms the spending-key file is saved
    offline, then calls `fundPqColdStake`;
  - an “Import spending-key file” form takes the path, its passphrase, and an
    optional label and calls `importPqColdStake`;
  - an “Existing contracts” list loads `getPqColdStakeContracts()`. Selecting a
    contract shows its script, addresses, locktime, and label. It offers
    “Start staking” (calls `startStaking(address)` so the backend resolves the
    stored hot seed), “Fund” (prefills the raw script), and “Show package” when
    `has_staking_key` is true. Show package calls
    `revealPqColdStakePackage(script)` and only then receives the hot seed;
  - the “Run a staking node” tab accepts the package, requires the exact
    `kind`, and calls `startStaking(address, undefined, stakingSeed)`.
- ECDSA mode keeps the current commands, copy, package kind, and tests. It is
  not silently mixed with PQ state.
- PQ actions are Tauri-only. In web mode, `createPqColdStake`,
  `importPqColdStake`, `fundPqColdStake`, and PQ `startStaking` reject with
  “PQ cold staking requires the desktop app”.
- The UI keeps the existing warning: fund the raw script, not a P2SH label.
  A P2SH-wrapped P2PQCS is spendable but not stakeable.

## Security

- The spending seed is never in a Tauri DTO; only `spending_key_file` is
  returned. The encrypted export remains the only copy.
- The hot staking seed is exposed in `create_pq_cold_stake` and the package
  because the owner must give it to the node. The contract listing omits it;
  `reveal_pq_cold_stake_package` returns it only for an explicit
  “Show package” action. It is wrapped in `Zeroizing` in backend code and never
  logged.
- `start_staking` verifies an imported hot seed reproduces the requested `Q…`
  address before handing it to the producer.
- Funding reuses the P2CS passphrase, 2FA, replay, ownership, mempool, and
  activity-journal rules.
- The import path re-verifies the spending seed against the spending address
  and rebuilt P2PQCS script inside `restore_pq_cold_stake_from_export`.

## Test plan

Backend:

- create exports a PQ spending seed that decrypts, records a P2PQCS script, and
  returns a hot seed matching the staking address;
- create rejects a locktime above the ceiling and an export path that cannot be
  written;
- import restores a spend-only record, registers the script, preserves the
  supplied label, and rejects a wrong passphrase;
- `get_pq_cold_stake_contracts` returns the stored script, addresses, locktime,
  and label; `staking_seed` is `None` for every listing row, and
  `has_staking_key` distinguishes an owner record from a spend-only import;
- `reveal_pq_cold_stake_package` returns the hot seed for an owner record and
  rejects a spend-only record or an unknown script;
- `fund_pq_cold_stake` builds a P2PQCS output from a `V…` UTXO and from a `Q…`
  UTXO, rejects an unregistered/foreign script, requires the wallet passphrase,
  and rejects a replayed 2FA code;
- `start_staking` accepts a package seed that matches the address, rejects a
  mismatched seed, a PQ seed for a non-`Q…` address, and a WIF for a `Q…`
  address, and resolves an owner record from `pq_cold_stake`;
- `get_staking_status` reports `owned = true` for a wallet-resolved `Q…` staking
  address and for a pasted key, and `false` for a foreign address;
- `resume_pq_staking` resumes from a `pq_cold_stake` hot seed, and
  `open_wallet` still stops staking instead of auto-resuming;
- `pq_staking_keypair_for_address` prefers `pq_keys` then `pq_cold_stake` and
  returns `None` for a spend-only record;
- existing P2CS create/import/fund/start tests stay green.

UI:

- PQ is selected by default;
- generating calls `createPqColdStake` and shows a package containing
  `staking_seed`, never a spending seed;
- funding stays disabled until the spending file is acknowledged;
- the import form calls `importPqColdStake` and shows a spend-only contract;
- the existing-contracts list loads after restart and “Start staking” calls
  `startStaking(address)` without a seed;
- delegate parses the PQ package and calls `startStaking` with the seed;
- switching to legacy ECDSA calls the existing `createColdStake` path;
- PQ actions in web mode show the desktop-only error.

## Documentation

Update `docs/pq-cold-staking-design.md` (remaining list), `docs/pq-wallet-design.md`
(still-ECDSA list), `docs/mainnet-readiness.md` (format 4 and cold-stake UI
status), and `docs/post-quantum-migration.md` (what is true today).

## Risks

- The hot seed crosses IPC by design. It is a hot key, not the spending key,
  but it must not be logged or persisted by the Tauri layer.
- Funding from `Q…` UTXOs adds PQ witness size to the fee estimate; the
  builder already charges `P2PQH_INPUT_SIZE`.
- The P2CS and PQ panels share visual components; a scheme-conditioned field
  that is not reset on toggle could submit the wrong scheme. Tests must toggle
  both directions.
