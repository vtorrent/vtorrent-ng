# Finding a torrent seed through a mutual overlay neighbor

Status: proposed isolated experiment. The maintainer chose option C. The limits and trust model below are proposals for approval. Public activation requires a separate decision.

## Goal

Prove that a downloader can fetch a trackerless catalog torrent from a seed it has never contacted. Both peers already have authenticated UDP connections to one mutual neighbor. The neighbor introduces them. The downloader fetches metadata and file bytes directly from the seed over TCP.

The experiment uses three local overlay identities, synthetic wallets and an isolated Linux network namespace. It must work with trackers, external bootstrap, BEP-5 and other peer sources disabled. No production profile, wallet format, catalog record, chat relay, consensus rule or public wire protocol changes.

## Approaches

| Option | What the downloader learns | Cost |
| --- | --- | --- |
| A. Ask direct neighbors for public offers | Which connected neighbors can serve a torrent | A seed outside that group remains invisible. |
| B. Receive periodic public offers | The same information without asking | Seeders repeatedly disclose inventory to direct neighbors. |
| C. Ask one mutual neighbor for an introduction | A candidate beyond the downloader's current connections | The neighbor and contacted peers learn which listing the downloader wants. |

C reaches a seed outside the initial neighbor set. The experiment limits forwarding to one intermediary. It cannot guarantee connectivity through NAT or find a seed elsewhere in the network.

## Consent and public status

Each role opts in independently in the fixture. The downloader explicitly selects a trackerless listing. Use the existing wallet and aged holding checks before sending anything. Browsing, copying a magnet and adding a raw magnet never trigger an introduction.

A listing signature cannot establish whether the metadata is private. An unresolved magnet defaults to `is_private = false` in `vtorrent-torrent/src/metainfo.rs`. Treat this as unknown. A separate fixture verifier parses the original torrent, checks its exact info hash and public flag, and authorizes only the matching catalog transaction ID and hash. Give the downloader this pair alone. Keep metadata, seed identity, endpoint and file bytes out of its initial state. Reject unknown, mismatched, removed and private listings before lookup. This fixture authority has no production equivalent yet.

The seed opts in per listing. It must have a live registered, complete public session, an active TCP listener and the exact raw `info_dict` needed to answer BEP-9. Verify the dictionary hash, public flag and metadata size against existing engine limits. Recheck eligibility when answering. Withdraw on pause, cancellation, removal, loss of registration or listener shutdown.

## Introduction protocol

Use a test-only adapter around `Overlay::send_on` and `OverlayEvent::DataReceived`. Keep protocol state in memory. Authenticate every hop and pin each outstanding exchange to the current `ConnectionId`. Use distinct request, forward, candidate, challenge and confirmation messages. Reject other frame types, malformed lengths and trailing bytes. The adapter owns encoding, expiry and quotas. No frame carries a wallet address, tracker URL, filename or file bytes.

1. The downloader creates a fresh random request ID and asks one connected neighbor for the selected transaction ID. Bind the ID to the local session, listing pair, network and deadline. Send no hash query for an unverified listing.
2. The neighbor forwards the request once to up to four consenting direct peers, excluding the requester. It adds the downloader identity observed on the authenticated link. Recipients cannot forward it again. Only a qualifying seed may answer. The seed binds the request to the downloader identity, listing, network, neighbor connection and expiry. The neighbor returns at most one candidate with the seed's overlay identity and observed UDP endpoint. It never chooses the TCP target.
3. Treat the candidate as untrusted. For the lab, restrict UDP attempts to the fixture's prebound sockets, enforced by the transport outside the discovery logic. Never use a referred address directly for TCP. Establish an authenticated direct overlay connection to the proposed identity. Send a fresh challenge bound to the original request and listing. The seed must recognize its still-live forwarded request and recheck the lease. Its direct authenticated reply echoes the challenge and listing and supplies only its torrent TCP port. This direct proof replaces a transferable signed referral.
4. Accept one matching reply. Derive the IP from the observed direct session for that identity and connection generation. Reject self, synthetic node addresses, unrelated IPs, stale generations and zero or unapproved ports. Limit TCP targets to the test listener through the fixture's transport guard. Assign public-format addresses to loopback inside the namespace to preserve the engine's public-target checks. Never use `overlay_peer_addr` or infer a TCP port from UDP.
5. Feed the candidate to the existing peer checks before metadata retrieval in `vtorrent-torrent/src/engine.rs`. Verify the returned metadata hash and reject private metadata before sidecar writes, payload requests, peer exchange or reseeding. The normal engine verifies each piece. The neighbor never carries torrent bytes.

The seed checks the direct challenger's authenticated identity against the forwarded identity before consuming a request. The confirmation authorizes one engine attempt for this session and exact endpoint. The attempt can open separate metadata and payload connections. Before each TCP dial, check cancellation and the direct connection generation. Discard the candidate on exit, pause, disconnect or retry. A fresh attempt needs another introduction. The seed checks its lease at confirmation. It can stop serving afterward. A dishonest seed can misrepresent availability, so a confirmed candidate can still fail at TCP or metadata verification.

Allow one pending lookup per session, at most 128 per node, and five seconds for the introduction including direct authentication. Limit each role to eight new requests per authenticated peer and 64 total per minute. Cap frames at 512 bytes and queue depth at 128. Bound duplicate tracking and keep consumed IDs through expiry. Drop excess traffic without starting tasks or dialing. Cancellation, disconnect, expiry and shutdown invalidate pending introductions. A failed lookup returns no peer. Preserve the ordinary unresolved-magnet outcome without enabling other discovery methods.

## Acceptance evidence

Extend the isolated journey pattern in `scripts/test-torrent-discovery.sh`. Keep existing tracker and omission controls intact. Use fresh replay state and no external routes. Record counts and outcomes without sensitive payloads.

Bind UDP and TCP on the same namespace-local public-format IP at the seed. `Overlay::start_loopback_for_test` requires a literal loopback address. Keep its checks intact. Use a separate test-only constructor for the namespace fixture with an explicit advertised address to skip STUN. Require a namespace containing only `lo` and matching prebound sockets before starting it.

- Start with exactly two overlay links and no downloader-to-seed connection or cached metadata. Without forwarding, require zero torrent connections and no file, sidecar or charge.
- Enable the introduction. Observe the two hops, direct authenticated confirmation, first TCP accept at the seed, verified BEP-9 metadata, byte equality and seeding registration. Verify no tracker or DHT calls. Repeat after dropping the original direct connection to rule out cached success.
- Require zero lookup traffic for unqualified downloads, missing authorization, private torrents and raw magnets. Require zero TCP attempts for stale, forged, unsolicited, duplicate-only, over-limit or expired replies and a challenger with the wrong identity. A compliant seed must withhold confirmation for missing metadata service or a withdrawn lease. A duplicate of a valid reply must never start another attempt.
- Test malicious metadata separately after a permitted dial. Require no persistence or payload requests. Test queue saturation, cancellation, peer replacement and shutdown with deterministic clocks where possible.

The builder chooses the test module layout, encoding and clock injection. Keep any engine adapter optional and inactive in normal builds. A future public design must separately resolve trusted public status, safe UDP introductions beyond the lab, endpoint consent, abuse controls and mixed-version behavior. This experiment cannot establish installed-client or public-network readiness.
