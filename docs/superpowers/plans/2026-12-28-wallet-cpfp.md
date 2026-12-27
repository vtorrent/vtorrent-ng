# Wallet CPFP implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let an operator preview and authorize one exact-fee self-payment against a pending V output.

**Architecture:** Add two protected routes and a bounded per-wallet quote store. Share eligibility and rate checks across preview and signing. Sign with the existing Rust signer and admit under chain then mempool locks.

**Tech Stack:** Rust, Axum, Tokio, Clap, existing wallet and mempool APIs.

**Spec:** [Exact-fee design](../specs/2026-12-27-wallet-cpfp-design.md)

## Global constraints

One standard input and one identical return script. Exact fee in sats, minimum 546 sats returned, 10,000 sats per byte ceiling. Five-minute single-use quotes. No key material in responses, logs or CLI arguments. Regtest fixtures only.

## Review focus

- A preview cannot change the pool or queue a transaction.
- A sibling, confirmed parent, or changed entry invalidates the quote.
- The signature size cannot increase the approved fee.
- Invalid credentials, expired quotes and replay cannot spend.
- Relay queue failure must remain distinct from admission failure.

## Task 1: Protected preview and confirmation

Files: `vtorrent-rpc/src/{lib,state,server,cpfp}.rs`, `vtorrent-rpc/src/server/server_tests.rs`.

- [ ] Add HTTP tests for `POST /api/v1/wallet/cpfp/quote` and `/api/v1/wallet/cpfp`. Assert `assert_eq!(status, StatusCode::OK)` on an owned preview and verify the fee, script, pool and queue on confirmation. Test the five review cases, bounds, authorization, and bad inputs.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib cpfp` and observe missing routes.
- [ ] Add `quote` and `confirm` Axum handlers. Store up to 64 random quote IDs per AppState. Check the input and fee before authentication, consume after authentication, revalidate the parent, sign, check actual rates, and admit atomically. Clear quotes on lock.
- [ ] Rerun the RPC tests and commit the passing routes.

## Task 2: Operator CLI and publication

Files: `vtorrent-cli/src/main.rs`.

- [ ] Add `cpfp_cli` parser tests for the two forms, missing fees, and secret flags. Run `cargo test --offline --locked -p vtorrent-cli cpfp` and observe the unknown command.
- [ ] Implement `accelerate <txid> <vout> --fee-sats N [--confirm ID]`. Prompt privately for passphrase and optional TOTP only on confirmation. Show the quoted and signed amounts and relay outcome in plain text or JSON.
- [ ] Run focused tests, commit, and obtain independent review. Validate the workspace, Clippy, formatting, frontend, and diff. Seal and push both branches after their reviews.
