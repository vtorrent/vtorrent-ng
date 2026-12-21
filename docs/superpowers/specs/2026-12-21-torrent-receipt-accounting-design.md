# Torrent receipts and verified transfer accounting

Approved for local implementation on 2026-12-21 from `e8fb1351`. A downloader with 1 MiB verified can dispute all of it while another 128 KiB waits in memory. A seeder can send 128 bytes and sign for only 64 when the address arrives between requests. Recreating an account can also credit 512 KiB against a previously counted acknowledgment. The last case changes reported earnings. The reproduction created no outgoing debt.

## Approaches and decisions

The user chose to include early uploads on the first valid VTR address announcement on that connection. Waiting for the peer to sign first would prove ownership earlier, but a peer waiting for our receipt could miss the transfer. A valid address tells the seeder where to direct the receipt. Only a matching signed acknowledgment can establish earnings.

The user chose to retain verified acknowledgment totals across account eviction and restart. Starting every new account at its first observed total would lose genuine first transfers. The user chose a separate, bounded private file in the network data directory. Extending the payment journal would couple earnings to debt recovery and require journal access when the daemon disables payments. The separate file costs an extra durable write when the acknowledgment advances.

The user also chose to deduct discarded bytes first, recheck agreement at settlement, settle the two directions independently, and keep useful blocks when the peer resets its counter. Only the part attributable to the new counter can become payable after that reset.

The remaining choices are implementation proposals. The design keeps the existing transfer rate, 5% agreement rule, receipt format, and payment policy. It covers torrent accounting in the shared Rust code and both hosts. Catalog publication, desktop presentation, swaps, and release work remain separate.

## Which bytes can create debt

The download engine owns piece verification. Only the task that verifies the complete piece, claims it, and writes it successfully credits the piece to its peer. The scheduler can reassign a piece. The new owner must fetch and verify its own copy.

Track accepted, unique buffered bytes separately from verified downloads. Associate them with the torrent, payment address, local account epoch, peer task, and piece. Multiple connections to the same address share one cumulative account. Keep the current assembler and account limits. A peer ID or socket address cannot identify a payment account.

1. On the first receipt, preserve the existing treatment of traffic from before the local transfer. Separate that excess from locally observed blocks. Keep the existing cap when the first receipt acknowledges fewer bytes than the verified total.
2. Deduct known discarded bytes from the peer's cumulative increase first. Carry any unmatched deduction forward within that epoch. For an established peer, a 1 MiB increase after a 128 KiB discard supports only 896 KiB. Against 1 MiB verified, this exceeds the tolerance. Wait for a later receipt.
3. Exclude buffered bytes only to the extent they explain excess above the verified total. These blocks cannot increase the payable amount or mask an unrelated shortfall. When a piece verifies and the write succeeds, release its matching buffered bytes once. An earlier settlement leaves those bytes available for the next comparison.
4. On a failed hash or write, duplicate claim, lost lease, disconnect, cancellation, or task drop, retire the affected bytes without paying them. Charge each discard against the original peer's cumulative total once. Never transfer the deduction to another owner. Retire live buffers on restart. Recover only the verified agreement supported by the saved account, without restoring partial pieces.
5. Recompute `agreed_owed` at settlement using the current eligible verified count and latest accepted receipt. Apply `agree_on_satoshis` and use the smaller amount within tolerance. If 1 MiB agreed and another 256 KiB verifies before settlement, a receipt covering only 1 MiB now fails the check. Wait for a later receipt. Preserve already settled debt.

Keep the original signed counters intact. Reject older peer epochs and duplicate or older settlement IDs. At a new peer epoch, settle any agreement from the previous epoch once, then rebase without importing old discarded bytes. The first receipt establishes the initial peer epoch. A later change applies to all connections for that account. Keep any unfinished data across this change. If 128 KiB arrived before the change and another 128 KiB arrives afterward, verify and write the full 256 KiB. Count 256 KiB toward progress and the signed download total. At most the new 128 KiB can contribute to new debt. The old half stays unpaid even if the new receipt claims more. Preserve the local receipt epoch and all pending payments.

Use the same agreement for removal checks, the shared RPC worker, and journal recovery. Give any new account fields backward-compatible defaults and test existing serialization formats.

For example, 1 MiB verified and 128 KiB buffered can agree on exactly 1 MiB. If that peer completes a 256 KiB piece, the next matching receipt can cover another 256 KiB. If the task abandons the piece and a second peer completes it, the first peer stays at 1 MiB. The second peer can receive credit for 256 KiB. Neither path credits the first 128 KiB independently.

## Uploads before identification

Count every successfully sent block once in the session total and seed ratio. Before identification, keep one unsent receipt total on the connection. Never merge accounts by BitTorrent peer ID. When the first valid `ut_vtr` address arrives on the advertised extension, assign that total once to the address. Leave the session total unchanged. Ignore a repeated or changed address. If the connection closes anonymously, keep only the transfer statistics.

Queue a cumulative receipt even if no further request arrives. Use the existing one-second retry tick to combine adjacent requests. Keep the 30-second send interval after a successful receipt and the current verification limits. Preserve ordinary anonymous service, duplicate request suppression, upload throttling, ratio limits, and cancellation. On reconnect, a newly identified peer can continue its own cumulative totals. It cannot claim bytes left anonymous on another connection.

## Acknowledgment history

Both hosts open `torrent-acknowledgments` in the selected network directory before restoring sessions or accepting peers. The session manager shares one history across inbound and outbound transfers. The file contains a format version, a flag for incomplete earlier history, and at most 65,536 entries. Each key is a digest of the network, local wallet address, torrent info hash, and peer payment address. Encode fields unambiguously. Store only the latest verified peer epoch, settlement ID, and cumulative acknowledged download count for that key. A digest limits incidental disclosure. Anyone with the source identifiers can check a match. Keep the file private, mode `0600` on Unix, and exclude it from the UI, exports, and logs.

Validate the signed envelope, participants, torrent, time bounds, and replay rules before advancing history. Within an epoch, a newer ID with the same total adds zero. Reject a lower total. A higher peer epoch starts a new counter. An older epoch cannot displace it. A new local account retains the peer's previous acknowledgment limit but inherits no balance, payment state, or local epoch.

Credit at most the new acknowledgment increase and the uploads still awaiting acknowledgment when the receipt arrived. Never save surplus credit for future uploads. Combine multiple valid increases before the next settlement without consuming an increase twice. Keep pending estimates separate from settled earnings.

At the normal settlement time, the shared worker credits valid upload acknowledgments independently of the download agreement. If the peer overstates its uploads, clear the disputed claim and keep its verified acknowledgment of our uploads. Withhold the disputed payment. Preserve the existing checks on the envelope and signature for both directions. With automatic payments disabled, record observations without starting the worker, settling balances, or replaying payments.

On a fresh profile with complete history, the first matching acknowledgment can count up to the actual upload. If the first total exceeds all locally attributable uploads without a known baseline, record it as a baseline only. When the history file is missing beside earlier torrent or incentive state, mark history incomplete. For an unknown key in that profile, use the first verified count as the baseline. This can leave a genuine first upload pending. Keep entries across torrent removal and re-addition. At capacity, preserve existing entries and withhold new earnings for untracked keys. Never evict an entry and assume its replacement has no history.

Serialize updates for each identity across connections. Save the new counter durably before exposing its increase for settlement. Recheck the session and local account epoch after waiting. Do no disk I/O under a session or wallet lock. Join admitted writes on shutdown, including when payments are disabled. A crash between saving the count and showing earnings may omit an estimate. It must never count the acknowledgment again. This file cannot authorize a payment, clear a debt, or replace payment recovery data.

Bound file reads and reject malformed or unsupported records. If a history read, lock, or durable write fails, preserve the file and warn without identifying the peer. Withhold uncertain earnings. Preserve transfers and existing payment recovery. The implementation must prevent a second writer and protect previous durable data during interrupted writes.

## Verification and scope

- Reproduce the three accounting observations before correction. Exercise first and subsequent receipts, the exact tolerance boundary, an unexplained excess, lag, previous traffic, both settlement orders, and both completion paths above. Check discarded bytes against a lagging receipt, a counter reset during assembly on another connection, cancellation, and failed writes. Assert exact payable bytes and rounded amounts.
- Exercise early, late, invalid, repeated, and missing address announcements. Check the signed total and session total, including two connections with the same peer ID. Verify the recipient, torrent, signature, throttles, and behavior when the account table is full.
- Repeat acknowledgments before and after eviction, session removal, and two restarts. Check a valid acknowledgment alongside a disputed payment. Cover equal, smaller, and larger counters, epoch changes, concurrent receipts, separate wallets and networks, disabled payments, old files, capacity, and interrupted persistence. Preserve the original payment identity, budget, and six-confirmation rule.
- Use disposable state, offline locked builds, and isolated loopback tests. Recheck both hosts, workspace tests, formatting, and Clippy. Keep previous evidence and branches intact. No new dependencies, wallet format changes, consensus changes, or wire changes.

The implementer chooses the internal types, storage encoding, locking strategy, and test fixtures within these constraints. Update [torrent seeding](../../torrent-seeding.md) to explain early uploads, history retention, and limits. This design grants no publication, integration, deployment, or soak approval.
