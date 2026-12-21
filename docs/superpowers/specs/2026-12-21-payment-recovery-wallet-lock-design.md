# Incentive payment recovery and desktop wallet locking

Approved for local implementation on 2026-12-21. This design covers the first correction group for `75a2a36d`. A shutdown can interrupt a payment before signing, after local admission, or while the wallet waits for other work. Each case needs a different result. The user must lose access to wallet pages immediately and see when locking finishes.

## Decisions and alternatives

The user chose one worker for the desktop and daemon. Patching both copies separately would move less code, but would leave two implementations of confirmation, crash recovery, and shutdown. The daemon keeps its current default of enabled and its retry backoff. When payments are disabled, the daemon starts no worker and replays no intents. The desktop retains its existing limits and five-minute retry for recovered debts. Live accounts retain their current retry schedule.

The user also chose to keep an uncertain older charge counted against the budget. Pausing all payments would block unrelated debts. Flag the affected record for review and let unrelated payments use the remaining budget. Never infer the amount from today's cap or the unpaid balance.

The remaining choices below are implementation proposals. They require no new dependencies, wallet format changes, consensus changes, or wire changes. The work excludes swap policy, field transactions, deployment, release, and integration.

## Shared payment worker

Put the worker and its storage code in `vtorrent-rpc`, which both hosts already use. The host supplies its network directory, limits, and retry policy. The worker owns the payment queue, result drain, removal guard, and settlement loop. Keep the existing journal, ledger, and signed intent filenames. Read both hosts' previous retry fields. Keep signing in `vtorrent-wallet-service` and all sensitive material in Rust.

The durable account identity consists of the torrent info hash, peer address, and receipt epoch. Use the ledger ID or live session key to route results within the process. Check the durable identity when a live payment becomes a recovered debt. A later epoch must never inherit the earlier payment.

1. **Reserve.** Save the exact principal reserved for each account together with the charged total in one atomic ledger write. Preserve existing journal version checks. Persist the account and budget before the worker can sign. A failed write prevents dispatch. The budget includes prior payments, pending payments, and reservations. Fees remain separate.
2. **Prepare.** Save the signed transaction before admission. A failed store write must leave the in-memory store consistent with disk. Never overwrite an unresolved intent. Preparation failure can release an unused reservation. If the outcome is uncertain, retain the charge and the original transaction.
3. **Wait for confirmation.** Local admission, relay queuing, and a successful mempool save do not establish settlement. Keep the intent through five confirmations. On startup, reconcile the original ID. If it is missing, only the matching stored transaction may be submitted again. A missing body with a pending ID stays pending. No new spend can replace it.
4. **Settle.** At six confirmations, apply the matching principal once. Save the reduced debt or live account before deleting its intent. Record enough information to recognize a completed transaction if deletion failed. A crash between writes must not subtract another installment, revive an old journal snapshot, or lose the remaining debt. Retain the removal guard while any payable, pending, or unresolved debt remains.

On startup, reconcile the intent, pending ID, reservation, and account before selecting work. Release an exact reservation once only when neither a pending transaction nor a signed intent exists. Write the lower journal total before replacing the ledger with the lower total and retired reservation. On an increase, write the ledger first. This preserves the larger previous total across interrupted writes. Do not dispatch between those writes. Preserve the larger legacy total on import. Treat a conflicting identity, invalid transaction, or inconsistent total as an error. Never log a signed transaction or expose an account file to the UI.

If an older confirmed intent lacks proof that its installment still needs to be deducted, hold that debt for review. Retain the budget charge. A manual retry must not remove this hold. Other debts can proceed. For a definitive first admission failure, restore the budget only after checking that the transaction is absent from the chain and mempool and durably retiring the unsubmitted intent. This exception never applies to recovery of an earlier attempt.

## Shutdown and wallet access

Stop new work before the final snapshot. Both hosts close the payment queue, apply results, and flush recovery data. Preserve the 15-second drain limit. On timeout, join cancelled tasks and rely on the saved reservations and intents. End daemon RPC admission, stop torrent producers, and join the node and periodic saver before the final mempool save. Let admitted recovery writes finish. Do not shorten the BTC scan timeout.

Use one desktop lock operation for the navigation button and the post-restore callback. The wallet provider immediately replaces all routes and notifications with an accessible locking status. It ignores repeat clicks and late refresh results. During locking, Rust rejects new wallet actions, clears wallet access, and drains the old node under the existing lifecycle guards. Signal torrent cancellation before waiting on commands that read session state. Drain tracked commands and recovery writes before a new node can start.

Once the backend starts locking, stop new payment selection and cancel unsigned work before it can reach admission. A payment with a persisted intent can finish or recover as the same transaction. Keep normal node stop separate from locking. Preserve the existing requirement to stop the node before restoring a backup. Do not initiate a restore or automatically stop the node to authorize one.

Show Welcome only after the backend confirms the lock and shutdown. If access revocation or service shutdown fails, keep protected content hidden. Show a safe error and a retry action. Retrying must tolerate an already stopped node and must never repeat a restore or payment. A failed snapshot or payment timeout after the node has stopped must not undo a lock. Report a separate warning and retain the recovery records.

## Payment settings

Read the settlement notice from the active network ledger. Distinguish unreadable state from no recorded failures. Show a review warning for an older uncertain charge. The browser displays daemon enablement and effective startup limits as read-only values. An older daemon without these fields shows an unavailable state. Saving unrelated settings must never claim to update those limits. Keep desktop editing, persistence, and the next-start notice.

## Verification

Use temporary directories, synthetic accounts, and isolated local services. Keep real wallets, backups, recovery files, and prior evidence untouched.

- Exercise live and recovered debts on both host policies. Simulate interruption before signing, after admission without a relay, between writes, and after confirmation before cleanup. Repeat startup twice. Verify the original ID, the remaining principal, and the exact budget at five and six confirmations.
- Hold payment preparation through timeout. Mix a partial payment, other completed charges, a retained intent, and an older record without an amount. Change the cap on restart. Check retry and removal rules.
- Test failed intent and ledger writes, a failed final mempool save, a slow seeder, a stalled BTC read, bootstrap, and a throttled download with a queued retry. Restart and verify that the old services released their resources.
- Test repeated lock requests, navigation, late responses, backend errors, retry, and restore. Check browser settings against actual HTTP responses and desktop settings against the selected network directory.

The implementer chooses internal types, helper boundaries, and test fixtures. Keep the reviewed branch and the separate test-only branch unchanged. Reserve the release check for a new clean final candidate.
