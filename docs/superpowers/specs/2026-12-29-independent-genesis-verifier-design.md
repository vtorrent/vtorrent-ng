# Independent genesis verification

The node and `scripts/verify-genesis.py` both passed their checks at
`e74f9060` while identifying different chains. Commit `7354fd81` added
`Transaction.auth` to the wire format. The verifier still ends each genesis
transaction after `claim_signature` and checks the old hash and UTXO root.

## Approaches

Use a direct comparison. A Linux test in the node's existing genesis unit
tests runs the standalone Python command. It compares both transaction IDs,
the Merkle root, the UTXO root, and the block hash with the block built by
`create_genesis_block()`. The script must exit successfully and report each
value once. This catches a stale verifier even when its own checks pass.

The Linux node tests need Python 3, which the CI library job already uses.
A shared file of expected values would keep Rust tests independent of Python,
but would add a required input to the standalone check. Direct comparison
also tests the actual command output against the running Rust code.

## Serialization and checks

Encode the empty `auth` vector after the two claim fields in both version 1
transactions. Its length occupies eight zero bytes. Keep the Python snapshot
decoder, hash calculations, output labels, and failure exits. Pin the current
UTXO root and block hash in Python independently of the Rust source. Keep
the node's existing `GENESIS_HASH` test.

First reproduce the false pass with the new test. After the fix, verify
that stale output fails the comparison and that a wrong expected root or
hash makes the standalone command fail. Keep production Rust, the snapshot,
consensus, wallet behavior, and the CI workflow unchanged.

## Delivery

Use the established independent review, locked offline validation, private
evidence seals, and publication to both remotes. Update the active consensus
and readiness references in a separate reviewed branch. Distinguish the
block hash and Merkle root visible through the height-zero RPC from the UTXO
root checked locally. Preserve historical records. No merge, release tag,
deployment, seed or soak operations, live wallet access, or broadcasts.
