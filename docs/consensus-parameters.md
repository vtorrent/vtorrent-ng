# Consensus Parameter Sign-Off

**Date:** 2026-12-07
**Status:** Frozen values for the mainnet rules. Mainnet is on hold; see the
[release decision](mainnet-readiness.md#release-decision). These values are
consensus-critical after launch.

## Network Identity

| Parameter | Value | Source |
|---|---|---|
| Network magic | `0x56 0x54 0x52 0x58` (`"VTRX"`) | `vtorrent-core/src/network.rs:43` |
| P2P port | `22526` | `vtorrent-core/src/network.rs:46` |
| RPC port | `22527` (daemon default `22525`) | `vtorrent-core/src/network.rs:49`, `vtorrent-daemon/src/config.rs:23` |
| Protocol version | `5` (bincode wire; hard boundary for the 2 MB PQ block rules) | `vtorrent-p2p/src/message.rs:107` |

## Address Format

| Parameter | Value | Source |
|---|---|---|
| Address prefix | `70` (Base58Check -> `V...`) | `vtorrent-core/src/network.rs:37` |
| WIF version byte | `198` (uncompressed keys start `7...`; compressed keys start `W...`) | `vtorrent-core/src/network.rs:40`, `vtorrent-core/src/keys.rs:82` |
| Checksum | Double-SHA256 first 4 bytes | `vtorrent-core/src/address.rs` |

## Consensus Rules

| Parameter | Value | Source |
|---|---|---|
| Target block time | 60 seconds | `vtorrent-node/src/consensus.rs:173` |
| Annual reward rate | 5% (5/100) | `vtorrent-node/src/consensus.rs:148` |
| Min stake amount | 1 VTR (100,000,000 sats) | `vtorrent-node/src/consensus.rs:163` |
| Min stake age | 6 hours (21,600 s) | `vtorrent-node/src/consensus.rs:151` |
| Max stake age | 6 days (518,400 s) | `vtorrent-node/src/consensus.rs:154` |
| Max supply | 20,000,000 VTR (2 x 10^15 sats) | `vtorrent-node/src/consensus.rs:166` |
| Max block size | 2,000,000 bytes (`MAX_BLOCK_SIZE`); genesis is exempt | `vtorrent-node/src/consensus.rs:19` |
| Max block sigops | 40,000 (`MAX_BLOCK_SIZE / 50`, legacy rule) | `vtorrent-node/src/consensus.rs:22` |
| Max future block drift | 5 seconds (`MAX_FUTURE_BLOCK_DRIFT`), relative to `max(wall clock, parent timestamp)` | `vtorrent-node/src/consensus.rs:42` |
| Minimum block spacing | 55 seconds (60 - 5 s drift); enforced for production blocks, waived for test/regtest fixtures | `vtorrent-node/src/consensus.rs:50` |
| Difficulty | Fixed: each block's `bits` must equal its parent's | `vtorrent-node/src/consensus.rs:460` |
| Genesis bits | `0x1e0fffff` | `vtorrent-node/src/genesis.rs:27` |
| Genesis timestamp | `1700000000` | `vtorrent-node/src/genesis.rs:24` |

`OP_CHECKSIG_PQ` counts as **2 sigops**. The 2 MB limit is a post-genesis
rule: the genesis block is about 3.09 MB and is never relayed. Protocol version
5 prevents 1 MB and 2 MB images from peering and then rejecting each other's
blocks.

There is **no activation height for the PQ block rules**. The v2.0.0 genesis
and every node use 2 MB / 40,000 sigops / protocol 5 from height 1. A
pre-existing 1 MB soak chain cannot be mixed with these rules; the next
soak starts from a fresh image and a fresh chain. Governance has its own fixed
activation height; see [governance and state rent](#governance-and-state-rent).

## Genesis Block

| Property | Value |
|---|---|
| Hash | `6dd3b9daba14b55ee4c1e57c99a6d013f24600330cf2fca98e193255dc51ec35` |
| UTXO root | `f0ad69a9b506de11c1e3922c0201b7d1c43b78efec50295331b32ce50b58838b` |
| Merkle root | `785c6e70d3d389d6c8741547b4b10b943823388575a5b8457fe91299d09ea270` |
| Coinbase txid | `2c540b2be245e53d77c0c9daa7b1ad01d3d34cda2bba126e03de85a83b181514` |
| Legacy distribution txid | `df003ca5fcd0ab2fda64cc2ba33fc37f58748e88f14f359562f8c9f9697564d7` |
| Snapshot addresses | 59,375 |
| Snapshot total supply | 11,589,746.63136877 VTR (1,158,974,663,136,877 sats) |
| Snapshot format | Binary blob (`genesis_snapshot.bin`, 2,493,754 bytes) |

Both version 1 genesis transactions end with `claim_address`, `claim_signature`,
and `auth`. The two claim fields are `None`. In each transaction, `bincode`
encodes the length of the empty `auth` vector as eight zero bytes. Omitting
those bytes changes both transaction IDs, both roots, and the block hash.
The verifier correction at `2a4fc611` left the node's genesis block and
snapshot unchanged.

## Checkpoints

`--checkpoint HEIGHT:HASH` pins one main-chain block. The daemon rejects any
block at that height with a different hash and refuses a reorg whose fork point
is below it. It is not a consensus rule and is optional on testnets; mainnet
nodes should use the checkpoint published after launch
(`docs/checkpoints.md`). Without it, a new node can be fed a long-range forged
chain from genesis, which minimum block spacing limits in rate but cannot
prevent.

## Minimal CLTV scripts

New P2CS and VTR HTLC scripts encode locktimes with `OP_0`/`OP_n`/minimal
pushes. The parser accepts the legacy fixed `PUSH4` shape, but pre-change nodes
do not recognize the minimal shape. Mainnet starts on the new code; for an
existing testnet/soak chain, upgrade every node before creating or spending a
new cold-stake or swap script. A mixed fleet can classify the same output
differently.

## Fork choice

The main chain is the branch with the greatest cumulative work (one unit per
PoS block). If a fork has **equal** work at the same height, the branch whose
tip block hash is lexicographically lower wins; a node reorgs to it. Without
this tie-break, two stakers producing at the same height can build on their own
tips indefinitely, because neither branch has strictly greater work. Nodes
request headers from equal-height peers and relay validated fork blocks, so the
tie-break can run after a partition, not only for blocks a node happens to
receive directly.

## Verification

### Verify the genesis block

Use the [standalone verifier](../scripts/verify-genesis.py) from `2a4fc611` or
later. Earlier copies could print `PASS` for the old encoding because they
also checked the old expected hashes. Run this command from the repository
root with Python 3. It needs only the standard library and the checked-in snapshot.

```sh
python3 scripts/verify-genesis.py
```

The verifier checks the snapshot length, address count, uniqueness, and total
supply. It validates the checksum and prefix 70 of each Base58Check address,
rebuilds both transactions, and prints the five hashes in the [genesis table](#genesis-block).
If the UTXO root and block hash match the script's own expected values, it
prints `PASS: independent genesis hash and UTXO root match` and exits with status 0.

To compare all five values with the node on Linux, put `python3` on `PATH`.
In a fresh checkout with the Rust dependencies cached, run:

```sh
cp release/Cargo.lock Cargo.lock
cargo test --offline --locked -p vtorrent-node --lib genesis::tests::
```

All 12 [genesis tests](../vtorrent-node/src/genesis.rs) passed on Linux at
`2a4fc611`. `independent_genesis_verifier_matches_node` requires the Python
command to succeed and report each hash exactly once. It compares all five
values with the block built by `create_genesis_block()`. The other tests
check `GENESIS_HASH`, snapshot decoding, the address count, uniqueness, and
the total supply. The [Linux CI job](../.github/workflows/build.yml) runs
the comparison in the library suite and the Python command separately.

`GET /api/v1/blockchain/block/height/0` returns `hash` and `merkle_root`.
The [block response](../vtorrent-rpc/src/models.rs) omits `utxo_root`.
Use the local comparison above to verify the UTXO root.

### Other checks

- Address/WIF prefix verified end-to-end via wallet import + send on soak
- Release build with `overflow-checks = true` verified clean

## Launch-time floor

Production blocks must respect the launch-time floor. At height 1 the block
timestamp must be at or after `LAUNCH_TIME`; later blocks may be as much as
`MAX_PAST_DRIFT` seconds earlier than `LAUNCH_TIME`:

- `LAUNCH_TIME = 1_796_515_200` (2026-12-06T00:00:00Z)
- `MAX_PAST_DRIFT = 7_200` seconds (two hours)

The check is `timestamp >= LAUNCH_TIME` at `height <= 1`, and
`timestamp >= LAUNCH_TIME - MAX_PAST_DRIFT` at later heights. Test and regtest
fixtures bypass the floor through `allow_pow`; the source also allows later
blocks relative to `max(wall clock, parent timestamp)` for future drift. This
is a consensus floor, not a launch date or release approval. A production
deployment whose height-1 block predates `LAUNCH_TIME` is rejected. Rebuilding
with a later value after blocks exist is a consensus change. The floor exists
because genesis is years older than launch: without it, the bootstrap claimer
could walk chain time forward in six-day steps and mint the early reward
stream in seconds. See `docs/2026-11-26_ai-security-review-4ce7d31.md` and the
[production launch decision](mainnet-readiness.md#release-decision).

## Governance and state rent

Governance activates at fixed height **120** without version-bit signalling.
`GOVERNANCE_ACTIVATION_HEIGHT` is defined in
`vtorrent-node/src/deployments.rs:47`; the chain applies it in
`vtorrent-node/src/chain.rs:459`. Proposals require a 100 VTR deposit, which is
burned (`vtorrent-node/src/governance.rs:25`). The governance parameter set
allows votes on the annual rate, reward age cap, stake age bounds, minimum
stake, target block time, and state-rent lifetime. The proposal and activation
windows are validated in `vtorrent-node/src/governance.rs:125`.

State rent is **disabled by default** (`state_rent_expiry_blocks` defaults to
zero in `vtorrent-node/src/consensus.rs:229`). It does not activate with
governance and no state-rent proposal is pending. If enabled by a future
proposal, the lifetime must be between **525,600 and 21,024,000 blocks**
(one to forty years at a 60-second target). A proposal cannot set zero.
After activation, a later proposal may only set an equal or higher value; it
cannot shorten or disable the lifetime (`vtorrent-node/src/governance.rs:75-79`).
The expiry height is creation height plus the active lifetime
(`vtorrent-node/src/chain.rs:441-447`). An input whose expiry has passed is
rejected (`vtorrent-node/src/chain/chain_reorg.rs:674-682`). State rent has
never been active on a public chain.
