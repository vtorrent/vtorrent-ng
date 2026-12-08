# Regtest Smoke Tests

End-to-end smoke tests that exercise the vTorrent daemon against a local
regtest network. They are shell scripts (no test framework) so they can be run
standalone or wired into CI once GitHub Actions billing is restored.

## Prerequisites

- A built daemon binary: `cargo build -p vtorrent-daemon`
- `curl`
- For `bip158.sh` only: Docker + a Bitcoin Core regtest node

## CI status

`two-node.sh` runs in the CI `integration` lane and in `scripts/test-fast.sh`.
`vtr-swap.sh` runs in the fast lane but is **not** gated in CI: it passes
locally yet fails intermittently on the CI runner at the DEX match step, and a
test that is not reliable is not a gate. `vtr-refund.sh` is not run anywhere —
see "Known broken" below.

## Running

```bash
# Build the daemon first
cargo build -p vtorrent-daemon

# Two-node P2P connectivity + block propagation
./scripts/smoke/two-node.sh

# VTR-side atomic swap (fund + claim)
./scripts/smoke/vtr-swap.sh

# VTR-side refund (mocktime + refund)
./scripts/smoke/vtr-refund.sh

# Bitcoin BIP-158 UTXO scan (requires a bitcoind regtest container)
./scripts/smoke/bip158.sh

# Overlay PEX discovery + hybrid handshake (requires Docker + node image)
./scripts/smoke/overlay-discovery.sh
```

Each script starts its own daemon(s) on fixed localhost ports, cleans up on
exit (via a trap), and exits non-zero on failure.

## Overlay discovery smoke

`overlay-discovery.sh` brings up
`docker/testnet/docker-compose.overlay-smoke.yml`: two daemons on a private
bridge network with fixed addresses. `node-b` seeds from `node-a` over P2P;
the only overlay candidates come from the `overlayaddr` PEX exchange. Each
node pins its advertised overlay endpoint with `--overlay-addr`, so the test
does not depend on STUN, DNS, DHT, or GitHub bootstrap (`--no-bootstrap`,
`--no-dht`). A pass requires an `Authenticated hole punch established` line on
the responder, a `Hole punch succeeded` line on the initiator, and an
`Overlay: peer connected` event on both.

```bash
git archive HEAD | docker build -f docker/Dockerfile -t vtorrent/node:pq-overlay -
./scripts/smoke/overlay-discovery.sh
```

Override the image with `VTORRENT_OVERLAY_IMAGE`. The script always removes
its compose project and volumes on exit.

## Bitcoin regtest node (for `bip158.sh`)

```bash
docker run -d --name vtr-btc-regtest -p 18444:18444 \
  ruimarinho/bitcoin-core:latest \
  -regtest -printtoconsole -server=1 \
  -rpcuser=user -rpcpassword=pass -rpcallowip=0.0.0.0/0 -rpcbind=0.0.0.0 \
  -fallbackfee=0.0002 -blockfilterindex=1 -peerblockfilters=1

# Create a wallet and mine some blocks
docker exec vtr-btc-regtest bitcoin-cli -regtest -rpcuser=user -rpcpassword=pass createwallet test
docker exec vtr-btc-regtest bitcoin-cli -regtest -rpcuser=user -rpcpassword=pass \
  -rpcwallet=test generatetoaddress 101 <address>
```

The `-blockfilterindex=1` and `-peerblockfilters=1` flags are **required**: the
former builds the compact-filter index, the latter serves it to peers. Without
them the daemon's BIP-158 scan will fail with `P2P error: early eof`. You can
verify a container has the index enabled with:

```bash
docker exec vtr-btc-regtest bitcoin-cli -regtest -rpcuser=user -rpcpassword=pass \
  getblockfilter 0000000000000000000000000000000000000000000000000000000000000000
# Should return a filter JSON, NOT "Index is not enabled for filtertype basic"
```

If the index is missing, recreate the container:

```bash
docker rm -f vtr-btc-regtest
docker run -d --name vtr-btc-regtest -p 18444:18444 \
  ruimarinho/bitcoin-core:latest \
  -regtest -printtoconsole -server=1 \
  -rpcuser=user -rpcpassword=pass -rpcallowip=0.0.0.0/0 -rpcbind=0.0.0.0 \
  -fallbackfee=0.0002 -blockfilterindex=1 -peerblockfilters=1
docker exec vtr-btc-regtest bitcoin-cli -regtest -rpcuser=user -rpcpassword=pass createwallet test
docker exec vtr-btc-regtest bitcoin-cli -regtest -rpcuser=user -rpcpassword=pass \
  -rpcwallet=test generatetoaddress 101 "$(docker exec vtr-btc-regtest bitcoin-cli -regtest -rpcuser=user -rpcpassword=pass -rpcwallet=test getnewaddress)"
```

## Test key material

The VTR smoke tests use deterministic, regtest-only keys (defined in
`lib.sh`). They are not secret and must never be used on mainnet. `TAKER_PQ_ADDR`
is the `Q…` claim key derived from `TAKER_WIF`; the DEX match request must send
it because the PQ swap path requires both taker addresses.

## `vtr-swap.sh`

The match request now includes `taker_pq_address`. Without it the handler
rejects the request before funding the HTLC, which is the failure that used to
surface as a non-zero `dex/match` exit.

## Known broken: `vtr-refund.sh`

Three API changes broke it; the first two are fixed (the refund endpoint needs
the wallet `passphrase` and `leg`, and the HTLC funding must be confirmed before
a spend can be built — `mine_blocks` does that). The remaining problem is the
expiry itself:

- `MIN_HTLC_LOCKTIME` is **3600 seconds**, so a short expiry cannot be used to
  make the test quick — the daemon rejects anything under an hour.
- `/api/v1/debug/mocktime` does not help. Mined blocks carry wall-clock
  timestamps (verified: mocktime was set 4 hours ahead and the mined block still
  used the real time), and `CHECKLOCKTIMEVERIFY` compares against the chain's
  median time past.

So the "refund before expiry is rejected" half runs quickly, but "refund after
expiry succeeds" requires the chain to genuinely pass a one-hour locktime. Making
this a gate needs a two-phase run (set up, wait out the hour, complete) or a
test-only override of `MIN_HTLC_LOCKTIME`. Until then it stays out of CI and out
of the fast lane.
