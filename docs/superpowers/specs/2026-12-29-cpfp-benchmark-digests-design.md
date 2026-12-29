# CPFP benchmark response checks

The [desktop benchmark](../../../vtorrent-tauri/benches/cpfp_eligibility.rs)
uses the first `eligible_outputs` response as its reference. The desktop
command calls that same helper. If both return the same wrong `value_sats`,
the existing index, fee and sample checks can all pass.

## Approaches

Use the [published byte counts and SHA-256 values](../../cpfp-eligibility-benchmark.md#check-the-response-bytes).
They cover every serialized field and its order. Complete JSON fixtures would
show which field changed, but would duplicate the responses in the repository.
The selected approach keeps the existing field checks for targeted diagnostics.

## Behavior

In the benchmark, associate each case with its fixed byte count and digest.
Use the same expectations for sparse and dense chains. Check `large`, `small`,
`foreign`, `unused`, `split` and `absent` separately. Both `foreign` and
`absent` must serialize to `[]`.

Before timing a case, serialize the initial helper result and compute its
SHA-256 once. If the length or digest differs, fail the release benchmark
with the case name and expected and actual values. Do not print timing data
for the failing case. Keep comparing every warmup and sample from both paths
with the verified bytes. Print the measured length and digest on success.

## Verification and limits

In a disposable checkout, change a returned amount by one satoshi without
changing its digit count. Show that the previous benchmark accepts it and
the new one rejects it. Check the length and digest failures independently.
Run both original fixture sizes and verify all six records against the
published table. Keep the existing eight warmups, 100 samples, timer
boundaries and JSON fields. This change makes no performance claim.

Use only the in-memory regtest fixtures. Keep production code, dependencies,
CI and the release lock unchanged. The implementer chooses how to store
the constants. Update the reproduction instructions separately after the
benchmark passes review and publication. Preserve the historical results.
