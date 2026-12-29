# Chat receiver retry interval implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Catch a change to the 20 ms interval between attempts to bind a restarted receiver's address.

**Architecture:** Exercise the existing bind helper with real loopback sockets and paused Tokio time. Release a competing socket between retry deadlines so the result is independent of poll order at a shared deadline.

**Tech Stack:** Rust 1.92.0, Tokio UDP and `test-util`.

**Spec:** [UDP socket ownership in chat tests](../specs/2026-12-29-chat-overlay-test-sockets-design.md#receiver-restart)

## Global Constraints

- Start at `503e371e`. Add one RPC test. Keep the bind helper, production code, dependencies, CI, release lock, and all existing tests unchanged.
- Use locked offline Cargo, private temporary storage, and separate replay state per command. Keep the eight-second deadline, receiver identity, original address, and delivery assertions.

## Review Focus

- An early retry must fail the timing check.
- A late first retry must fail even if the receiver recovers within eight seconds.
- A change to the second delay must fail even when the first delay is correct.
- A different port must fail the address check.
- Wall-clock scheduling and a simultaneous release must not decide the outcome.

---

### Task 1: Check the first two retries

**Files:** `vtorrent-rpc/src/handlers/chat.rs`, in `mod tests` beside the two paused receiver tests.

**Interfaces:** Call `async fn bind_chat_socket(addr: SocketAddr) -> std::io::Result<UdpSocket>` unchanged.

- [ ] Add `receiver_restart_retries_every_20_ms` with `#[tokio::test(start_paused = true)]`. For `(hold_ms, expected_ms)` in `[(1, 20), (21, 40)]`, hold `EPHEMERAL_LOOPBACK` and read its assigned address. Join the bind with a timed release. Check `assert_eq!(socket.local_addr().unwrap(), addr)` and `assert_eq!(start.elapsed(), Duration::from_millis(expected_ms))` using Tokio's clock.
- [ ] In a disposable checkout, run `cargo test --offline --locked -p vtorrent-rpc --lib handlers::chat::tests::receiver_restart_` with a 19 ms delay, a 21 ms delay, then a longer second delay only. Require the new assertion to fail each time while both previous tests pass. Keep those changes out of the branch.
- [ ] Run the same command against the unchanged helper. Require three passes. Run `cargo test --offline --locked -p vtorrent-rpc --lib handlers::chat::tests::` and require all 23 cases to pass. Commit the test.

## Delivery

- [ ] Independently review the range. Validate the exact commit, compare named results with the predecessor, seal private evidence and verify `test/chat-receiver-retry-interval` on both remotes.
- [ ] Separately update the revision and count in `docs/chat.md`. Verify its commands in a clean checkout, review, seal and verify both documentation publications. Preserve all historical field material. No merge, tag, deployment, seed, soak or field activity.
