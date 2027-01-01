# Multi-process discovery withdrawal and recovery

## Goal

Prove what happens when a publisher withdraws consent or either desktop loses contact during a download. Use the two packaged Linux desktops and the private coordinator from [the first proof](2026-12-31-multiprocess-discovery-design.md). Keep [the existing consent rules](2026-12-31-opt-in-torrent-discovery-design.md#controls-and-disclosure). A connected peer may finish sending the file. Each new connection requires current permission, including a second connection for payload data and an encryption fallback.

## Approaches

Native tests can check cancellation and repeated consent with precise timing. They miss process death, UI state, and the files a restarted desktop opens. Use both native tests and WebDriver journeys. Keep the coordinator as a private fixture. Removing it requires a separate design for how peers establish trust.

## Consent lifetime

Bind a publisher approval to a single live seed, canonical listing, and activation. Withdrawal cancels outstanding work. Sharing the same seed again creates a new approval. Stale introductions cannot use it. Preserve the original deadline, local checks, one attempt per explicit action, and independent settings for unrelated seeds. Keep this identity inside Rust.

After the receiver clicks **Add**, stop sharing before the first connection. Check that the session pauses without any connection to the seed. Share again and check that the receiver waits for **Try again**. After the metadata connection, withdraw and re-enable consent before the pending payload dial. Check that this attempt also pauses. A new explicit retry can connect. Withdraw during transfer and let that connection finish. Verify one 524,288-byte file, reseeding, and one payment of 24,414 base units.

Use bounded, fixture-only waits to position the UI actions. A release marker can only end a wait. Every normal eligibility check still runs. Count connection attempts at the fixture address and check the count against the coordinator and the actual file.

## Interruption and recovery

Start each case with fresh profiles and synthetic wallets. Limit the first upload to interrupt after one verified 16,384-byte piece, before a signed receipt. Check that no payment occurred. Exercise publisher loss, receiver process death, receiver wallet lock, and coordinator loss separately. With the coordinator down, cancel the existing transfer and attempt an explicit retry. It must pause without another TCP connection. Locking the wallet stops the desktop node and its agent.

Reopen the same profiles with a fresh coordinator. Require the two chains to match the original three-block fixture tip. Replay those blocks into the middle node without new funding or publication. Restore one paused Discover download with the same listing and partial bytes. An unclean exit can leave a magnet and no resume file. Recover only matching owned pieces after fresh metadata validation. Restore no discovery privileges. Check the paused state before opt-in and again after the new metadata round. Require an explicit retry. Check the completed file against the publisher, the sender's newly uploaded bytes, the payment recipient, six confirmations, and the ledger. The recovered transfer covers 507,904 newly served bytes, worth 23,651 base units. The first unreceipted piece does not authorize payment.

## Boundaries

Use the existing non-default features, owner-only fixture directories, and a loopback-only network namespace. Signal only the processes launched for the test after checking their identities. No external peer, tracker, bootstrap, DHT, wallet, or network traffic. Keep public endpoint validation and existing wallet, holding, and settlement policy. Leave ordinary startup inactive. No release, merge, deployment, or soak. This proof excludes crashes during payment submission, public negotiation, NAT traversal, and non-Linux clients.
