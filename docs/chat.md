# Chat

Status: Phase 1 local foundation. Chat does not send network messages yet.

## What works

- Each wallet has an independent chat identity per network: a secp256k1 contact-signing key, an X25519 Noise key, and a random history key. None of these derive from the wallet seed or a spending key.
- Chat is disabled by default. Enabling it requires an unlocked wallet and the same holding policy as torrent downloads: 100 VTR on public testnet and mainnet, zero on local regtest. The VTR is not spent.
- Enabling chat creates a private `vtrchat1:` contact code. The code expires after 24 hours and can be rotated or revoked by disabling chat.
- A contact code contains the network, both public chat keys, an optional overlay node ID and endpoint, an invitation token, issue and expiry times, and a secp256k1 signature. A tampered, expired, wrong-network, or malformed code is rejected.
- Imported contacts are stored locally with an optional alias. The invitation token is discarded; only its digest is kept.
- A changed key for an existing contact is rejected unless the user confirms replacement.
- Contacts can be removed and identities blocked or unblocked. A blocked identity cannot be re-imported until it is unblocked.
- The contact profile, invitation, contacts, and block list are encrypted with ChaCha20-Poly1305. On Unix the chat, network, and profile directories are `0700` and the state file is `0600`.
- The desktop shows the active `vtrchat1:` code so the user can share it. Treat the code as a bearer secret until it expires or is rotated. The raw invitation token is never returned separately or logged.

## What is not available

- Sending or receiving messages, contact requests and acceptance, delivery acknowledgements and retries, replay protection, and presence.
- Wallet-address proofs, torrent discussions, trade conversations, and magnet sharing inside chat.
- HTTP RPC routes. Chat currently uses Tauri commands only.
- Groups, channels, offline delivery, attachments, and multi-device sync.
- Anonymity. The overlay can observe network endpoints and traffic timing. Tor and I2P are separate transports.

## Access gate

The desktop checks wallet unlock and `require_vtr_holding` before every chat read and non-disable mutation. Disabling chat requires an unlocked wallet and a running node, but not the holding threshold. The 100 VTR policy counts confirmed spendable, staking, and registered cold-stake VTR under the same age and pending-spend rules as downloads. The gate is local client policy. A modified client can skip it, and a chat recipient cannot verify the sender's balance.

A zero threshold still requires an unlocked wallet. The node must be running, and the wallet must be unlocked, before status becomes `enabled`.

## Storage and backup

The encrypted state lives at:

```text
<app-data>/chat/<network>/<profile-id>/state.enc
```

The profile ID and keys live in the encrypted wallet. Back up both the wallet file and the chat directory. Restoring a wallet seed or mnemonic alone does not restore chat keys. A 2.0.0 client cannot read a version 5 wallet after chat keys are added.

If chat data exists for a different profile, including when this wallet has its own chat keys but no store for them, the client fails closed with a `chat data exists` message. Restore the wallet backup that created the data, or move the chat directory aside before creating a new identity. The client never silently replaces missing keys, creates a second profile beside existing data, or reads another profile's history.

## Manual test

1. Start a public testnet node and unlock a wallet holding at least 100 VTR.
2. Open **Chat**. The page should offer **Enable chat**.
3. Enable chat and confirm the invitation QR, fingerprint, and expiry appear.
4. Copy the contact code and import it from a second app profile or a second data directory on the same network, or re-import it after a restart. Two wallets sharing one app data directory fail closed on the second wallet; see the backup rule above.
5. Add an alias, block the contact, check that it moves to **Blocked**, unblock it, and import the code again.
6. Disable chat. The QR should disappear and enabling again should issue a new code.
7. Lock the wallet. Chat should report locked and no longer open the profile.

## Related

- Design: [encrypted P2P chat for public testnet](superpowers/specs/2026-12-15-chat-design.md)
- Product scope: [testnet vision, section 5](testnet-vision.md#5-encrypted-p2p-messaging)
