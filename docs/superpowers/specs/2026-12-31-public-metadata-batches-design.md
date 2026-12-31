# Verify public torrent metadata before asking for a peer

Status: option B selected. The experiment and limits below are proposed for approval. Base: `test/overlay-mutual-introduction` at `67837b2c`.

## Goal

A fresh Discover client can verify a trackerless listing before revealing interest in it. Replace the [three-node experiment's](2026-12-30-overlay-mutual-introduction-design.md) out-of-band public ticket with evidence the downloader verifies itself. Keep the original experiment as a control. The seed, mutual neighbor and downloader run in the same isolated Linux namespace with synthetic wallets and no external network access.

The catalog tells everyone what was published. The sensitive fact is which listing a particular downloader chose. An on-demand metadata fetch would reveal that choice before the client could inspect the [BEP 27](https://www.bittorrent.org/beps/bep_0027.html) private flag. A publisher signature or reserved catalog flag cannot establish what the hashed `info` dictionary contains.

## Approaches

| Option | What a new client needs | Cost |
| --- | --- | --- |
| A. Local verification only | An imported torrent or prior metadata | No batch traffic, but a fresh client still lacks evidence. |
| B. Selection-independent batches | Recent raw `info` dictionaries, checked locally | Bandwidth and bounded parsing work, with incomplete coverage. |
| C. Signed status manifests | Trusted operators who inspect torrents | Compact, but a mistaken or dishonest verifier can authorize disclosure. |

The maintainer chose B. It supports new clients without delegating the privacy decision to a validator. Preserve the existing catalog encoding, consensus, wallet, payment and holding policies. No public wire changes, production activation, installed-client claims, chat relay changes or UI work in this increment.

## Proposed experiment

1. Start with the two authenticated links from the earlier experiment. Give each role its own view of the same active catalog. The downloader starts without the original torrent, seed identity, seed endpoint, file bytes or preapproved ticket. Socket allowlists remain outside the authorization decision.
2. Require independent opt-in for publishing metadata, forwarding batches and receiving them. Publishing a listing alone does not opt a seed in. A consenting seed selects up to 16 of its newest eligible trackerless entries in descending block height, breaking ties by ascending transaction ID. Require live complete public registration, metadata service and the original experiment's seed lease. Verify the raw dictionary before sending. Never send outer `.torrent` fields, tracker URLs, credentials, wallet material or file contents. The raw dictionary **does** reveal file paths and piece hashes to recipients. Explain this cost when seeking publisher consent in any future UI.
3. On a fixed lab tick, the seed pushes a batch to the neighbor. The neighbor independently validates records and forwards eligible records once to its consenting downloader on that tick, without the seed identity or endpoint. Neither hop reads searches, selections, balances, favorites, cache hits or download queues to decide what to send. No requests, acknowledgments, repairs or per-listing subscriptions. Loss waits for a later scheduled batch. The downloader never forwards. This is a fixed topology, not a production gossip design.
4. The downloader validates each complete record against its own catalog. Retain only in-memory evidence keyed by network, block hash, transaction ID and info hash, with verified total size and expiry. Drop raw bytes after validation. This keeps [BEP 9](https://www.bittorrent.org/beps/bep_0009.html) retrieval and verification in the direct transfer and avoids a persistent metadata archive. Receiving a batch never creates a session, dials a peer or advertises an inventory.
5. Only an explicit Discover add may use this evidence. At dispatch, recheck the active canonical entry, trackerless status, matching evidence, role consent, unlocked wallet and existing aged holding rule. Bind authorization to that add. Recheck before the direct dial and on queued starts. Cancellation, expiry, invalidation or a replaced connection cancels pending work. Require fresh authorization and a new introduction for each retry. An authorized engine attempt follows the previous design's per-dial checks. Verify the retrieved dictionary again before persistence, payload or reseeding.

Browsing remains free. Copying or adding a raw magnet never invokes the lookup, even on an exact cache hit. On a miss or invalid record, return unavailable locally and send no listing-specific traffic. Preserve the existing explicit tracker override and ordinary add-without-tracker behavior. Never delay a request until the next batch and silently issue it. Another explicit add is required after a miss.

### Consent and queued adds

Each role enforces its own consent locally. On withdrawal, stop that role's pending work and clear its evidence. A neighbor that opts out drops new requests without forwarding. A seed that opts out stops publishing and withholds candidates and confirmations. Already distributed public metadata cannot be recalled. There is no withdrawal message or shared remote consent flag. A downloader with valid evidence may still send a request to a neighbor after remote withdrawal, and the neighbor may learn the selection. Test this limit explicitly. The downloader's own opt-out must prevent further requests immediately.

Pin an accepted add to the original verification deadline. A later batch may refresh evidence for future adds only. A queued add that reaches its deadline loses authorization even if the cache now has fresher evidence. Require a new explicit action. A retry within the original deadline still needs a live matching cache entry, fresh eligibility checks and a new introduction. After direct confirmation, apply the earlier experiment's single-attempt rule. Evidence expiry alone does not interrupt an established payload transfer.

## Verification and resource limits

These are proposed lab defaults, not measured production settings. Use a controllable monotonic clock, one round per minute and one inbound sender per receiving role. Use a separate test-only frame type over authenticated overlay data, distinct from the 512-byte introduction frames. Limit each batch to 16 records and 256 KiB of raw metadata, each dictionary to 64 KiB, each application frame to 1,200 bytes including headers, and each receiver to 320 frames per round including duplicates. Use at most 128 queued frames and one in-progress batch per receiver. Pace sends and cap reassembly at five seconds. Check lengths, counts, offsets and arithmetic before allocating. No compression, unbounded queues or tasks per frame.

Bind chunks to the authenticated sender, connection generation, network, round, batch and record. Reject stale rounds, unrelated senders, mixed generations, overlaps, conflicting headers and malformed or trailing bytes. Ignore exact duplicates without refreshing evidence. Drop incomplete records on timeout, cancellation, shutdown or disconnect. A bad record cannot authorize another record. A sender cannot advance the local clock or reset budgets by reconnecting.

Require exactly one fully consumed, bounded, unambiguous bencoded `info` dictionary. Use the existing depth guard and hash the exact received bytes as in `vtorrent-torrent/src/metainfo.rs`. Reject duplicate keys, malformed structures, inconsistent file or piece counts, unsafe paths, mismatched size or hash, and a `private` value other than absent or integer zero. Apply strict checks at the lab boundary without changing general parsing. An unresolved magnet's `is_private = false` is insufficient. A remote sender can send unwanted data; recipients cannot prevent receipt but must never cache, forward or act on rejected records.

For this lab, admit only v1 dictionaries with `name`, `piece length`, `pieces`, exactly one of `length` or `files`, and optional `private`. File entries contain only `length` and `path`. Skip unsupported extensions instead of stripping fields, which would change the info hash. Publishers must be willing to disclose the names and paths themselves. A recipient cannot tell whether a publisher put sensitive text in a filename.

Cache at most 256 verified entries for ten minutes from local verification, evicting oldest first. Only a fresh valid round can renew evidence. Clear on opt-out, shutdown or network change. Invalidate on replacement, removal or rollback, even when a later announcement reuses the hash. Require fresh evidence after rollback or restart. Use the local chain and catalog together; missing or uncertain canonical state denies authorization. Public status proves neither availability nor permission to disclose interest without consent.

## Acceptance evidence

- Extend `scripts/test-torrent-discovery.sh` with a separate Linux-only mode. Keep both existing journeys green. Use isolated replay state, only `lo`, prebound approved sockets, no bootstrap, trackers, DHT or PEX. No production changes.
- Compare identical scheduled batches with no selection, a different selection, a miss and a hit. Include at least two eligible records. Compare record sets, sizes, destinations by role and scheduled ticks before introductions. Count batch frames separately from listing requests, direct dials and TCP accepts. Zero-balance browsing and raw magnet adds cause no introduction.
- Show a cold miss, then a scheduled batch, then an explicit add. Require local verification, one mutual introduction, direct confirmation, verified BEP 9, exact bytes and reseeding. Repeat with fresh state. With forwarding disabled require no authorization or transfer.
- Reject private, ambiguous, oversized, malformed and mismatched data at both receiving roles. Test a dishonest sender directly, independent of publisher checks. Assert no forwarding of rejected records, no lookup, no TCP attempt, no file, sidecar or charge. Test expiry, opt-out, replay, saturation, reordered and lost chunks, cancellation, generation replacement, reorg, restart and a queued add whose evidence expires.
- Record byte and frame counts, cache occupancy, rejection reasons and outcomes without payloads, paths or secrets. Require independent review and exact-commit validation before publishing the unmerged test branch.

The builder chooses the frame encoding, chunk layout, test clock and module boundaries. Public deployment needs separate decisions on distribution scale, publisher disclosure, abuse controls, coverage of large or old torrents, endpoint safety and interoperability.
