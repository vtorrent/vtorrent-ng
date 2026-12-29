# Desktop CPFP eligibility benchmark

On a regtest chain with 69,626 unspent outputs, the median time to check a
split payment and serialize the desktop response fell from 1.280 ms to
0.122 ms. [Activity](fee-market-design.md#desktop-activity) checks one
selected payment every 15 seconds. That saves about 1 ms per refresh.

The [eligibility helper](../vtorrent-rpc/src/cpfp.rs) first checks whether
an owned output can use a second input within the fee limits for a signed
child. If so, one search finds the largest available coin for each wallet
script. The ordered UTXO map groups outputs by transaction ID. After the
first entry of each genesis transaction, the helper skips the remaining
outputs. Neither the genesis message nor the legacy claim markers can match
a payment script.

The search still takes time proportional to the number of other UTXOs.
It checks current mempool spends and tests vote locks and expiry at the next
block height. The helper keeps the result only for the current lookup.
If the fee requires an extra coin and the user agrees, the wallet selects
the smallest sufficient coin at [preview and confirmation](fee-market-design.md#wallet-acceleration).

## Split payment results

The [benchmark](../vtorrent-tauri/benches/cpfp_eligibility.rs) uses four
in-memory wallet keys and signed regtest payments. The split payment has
four outputs. The wallet owns outputs 0, 2, and 3 at two addresses. Their
maximum fees with an extra coin are 108,000, 20,454, and 9,000 sats, respectively.
The sparse chain has 59,385 UTXOs, including 59,376 genesis entries.
The dense chain adds 10,240 unrelated payment outputs and a block reward.

The helper timer covers `eligible_outputs` with the chain and mempool locks
already held. The command timer covers
[`cpfp_outputs`](../vtorrent-tauri/src/commands/wallet/cpfp.rs) on a mock
Tauri runtime. It includes lock acquisition, wallet address selection, and
JSON serialization after the command returns. The two paths run separately.
Neither measures webview transport, rendering, or lock contention.

Each run uses eight warmups and 100 timed calls per case and path. The table
shows the median of seven runs for each percentile and the lowest and highest
p50. Times are in **microseconds**. The benchmark prints integer nanoseconds.

| Chain | Path | Commit | p50 | p50 range | p95 | p99 |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| Sparse | Helper | `3fba4a36` | 1055.653 | 983.590 to 1129.728 | 1495.109 | 1796.413 |
| Sparse | Helper | `59af680e` | 2.276 | 2.225 to 2.507 | 2.422 | 2.442 |
| Sparse | Command | `3fba4a36` | 995.343 | 982.478 to 1078.980 | 1481.648 | 1803.939 |
| Sparse | Command | `59af680e` | 2.785 | 2.688 to 3.020 | 2.997 | 3.311 |
| Dense | Helper | `3fba4a36` | 1254.667 | 1100.076 to 2513.863 | 2614.058 | 2959.526 |
| Dense | Helper | `59af680e` | 122.394 | 117.058 to 128.298 | 139.972 | 167.063 |
| Dense | Command | `3fba4a36` | 1279.641 | 1143.160 to 1940.038 | 2430.655 | 2597.047 |
| Dense | Command | `59af680e` | 121.815 | 117.736 to 130.231 | 133.596 | 166.556 |

Both release builds used Rust 1.92.0 on a busy Linux x86-64 host. Each pair
ran on the same logical CPU with `3fba4a36` first. The order of the two chain
sizes alternated. A separate diagnostic found that the original UTXO scan
alone took about as long as the entire helper. The missing-parent control
skipped the scan in both builds and its p50 ranges overlapped. Small timing
differences are inconclusive.

The [RPC tests](../vtorrent-rpc/src/server/server_tests/cpfp.rs) check work
counts and fee boundaries without a timing threshold. In the two-output
reservation test, the original search examined 59,381 entries. The test now
allows at most seven: five ordinary outputs and one entry per genesis
transaction. A foreign payment requires no search.

## Reproduce the checks

On Linux, use the [pinned toolchain](../rust-toolchain.toml) and the desktop
build dependencies listed in the [Linux CI workflow](../.github/workflows/build.yml).
Offline builds require the locked dependencies in Cargo's cache.

Run the whole block from the root of a fresh checkout at `ba2e7031`.
The subshell copies the reviewed lockfile and gives each Cargo command a
private directory for [TOTP replay state](totp-replay.md).

```sh
(
	set -e
	umask 077
	cp release/Cargo.lock Cargo.lock
	export TMPDIR="$PWD/target/test-tmp"
	export TMP="$TMPDIR" TEMP="$TMPDIR"
	mkdir -p "$TMPDIR"
	export VTORRENT_TOTP_STATE_DIR

	VTORRENT_TOTP_STATE_DIR=$(mktemp -d)
	cargo test --offline --locked -p vtorrent-rpc --lib cpfp_poll

	VTORRENT_TOTP_STATE_DIR=$(mktemp -d)
	cargo bench --offline --locked -p vtorrent-tauri --bench cpfp_eligibility

	VTORRENT_TOTP_STATE_DIR=$(mktemp -d)
	cargo bench --offline --locked -p vtorrent-tauri --bench cpfp_eligibility -- --dense
)
```

Expect four passing polling tests, then six JSON records for the sparse
chain and six for the dense chain. `direct_ns` gives the helper times and
`command_ns` gives the command times.

To repeat the historical comparison, run the two benchmark commands at
`3fba4a36` and `59af680e`. Skip the polling tests at `3fba4a36`. Alternate
the builds for seven pairs per chain size. Pin the benchmark processes to
one logical CPU. The runs above used `taskset -c 3` on Linux.

## Check the response bytes

At `ba2e7031`, the benchmark checks output indices and maximum mixed fees.
It then checks the byte count and SHA-256 digest of the initial serialized
helper response against the table below. Both chains use the same values.
On a mismatch, the benchmark reports the case name and the actual and
expected `(bytes, sha256)` pairs. It stops before the first warmup and
prints no timing record for that case.

Both paths compare every warmup and timed response with the verified bytes.
The benchmark computes the digest once per case, outside both timers.
The `bytes` and `sha256` fields report the measured values. The `foreign`
and `absent` cases both return `[]`.

For the two historical builds, compare the printed fields with the table
manually. All 33,600 timed responses in the original comparison matched.

| Case | Bytes | SHA-256 of the serialized response |
| --- | ---: | --- |
| `large` | 144 | `18c5453e35b8a736daf037c80b0715bbfe9e2e5ab403316ed05e6865253c621a` |
| `small` | 135 | `3398c5ef363ca6b6f7e48b47c2e74b86223a48834da5b2e105913b948525b1ff` |
| `foreign` | 2 | `4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945` |
| `unused` | 141 | `72432b5a310fc2115900e97bb3e9de9bf8139dc1dd82483d94786a7dace269d5` |
| `split` | 458 | `ed726c4c50a60ff4afa0f92f64f809b96e1a7f8dbe399a225c216373721562dd` |
| `absent` | 2 | `4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945` |
