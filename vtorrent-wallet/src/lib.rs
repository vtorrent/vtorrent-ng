pub mod atomic_file;
pub mod cold_stake_export;
pub mod cold_stake_registry;
pub mod encryption;
/// vtorrent-wallet: Wallet management, 2FA/TOTP, and key encryption for vTorrent 2.0.
///
/// This crate provides:
/// - Wallet creation and management
/// - TOTP-based 2FA (compatible with Google Authenticator / Authy)
/// - Argon2id key derivation for strong passphrase protection
/// - ChaCha20-Poly1305 authenticated encryption for wallet storage
/// - Legacy wallet.dat migration support
pub mod error;
pub mod hd;
pub mod otp;
pub mod pq_cold_stake_export;
pub mod tx_builder;
pub mod wallet;
