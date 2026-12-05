//! Post-quantum authorisation witnesses.
//!
//! ML-DSA keys and signatures are far larger than `MAX_PUSH_SIZE`, so they
//! travel beside the script instead of inside it. `OP_CHECKSIG_PQ` reads an
//! entry from this list by index.

use serde::{Deserialize, Serialize};

/// An ML-DSA authorisation witness.
///
/// The transaction carries these in `auth`; the spending script names one by
/// index. The wire layout is part of the transaction encoding, so this type is
/// defined once here and re-exported by the node and SPV mirrors rather than
/// copied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AuthWitness {
    /// Encoded ML-DSA-65 verifying key.
    pub public_key: Vec<u8>,
    /// Encoded ML-DSA-65 signature over the input's sighash.
    pub signature: Vec<u8>,
}
