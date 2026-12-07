use vtorrent_pq::{verify_digest, PqKeypair};

#[derive(serde::Deserialize)]
struct Kat {
    seed: String,
    public_key: String,
    digest: String,
    signature: String,
}

fn kat() -> Kat {
    serde_json::from_str(include_str!("vectors/ml_dsa_65_kat.json")).unwrap()
}

#[test]
fn pinned_ml_dsa_65_vector_verifies_and_is_unmoved() {
    let kat = kat();
    let seed: [u8; 32] = hex::decode(&kat.seed).unwrap().try_into().unwrap();
    let digest: [u8; 32] = hex::decode(&kat.digest).unwrap().try_into().unwrap();
    let key = PqKeypair::from_seed(seed);
    assert_eq!(hex::encode(key.public_key_bytes()), kat.public_key);
    assert_eq!(hex::encode(key.sign_digest(&digest)), kat.signature);
    verify_digest(
        &key.public_key_bytes(),
        &digest,
        &hex::decode(&kat.signature).unwrap(),
    )
    .unwrap();
}

#[test]
fn rejects_a_tampered_pinned_vector() {
    let kat = kat();
    let key = PqKeypair::from_seed(hex::decode(&kat.seed).unwrap().try_into().unwrap());
    let digest: [u8; 32] = hex::decode(&kat.digest).unwrap().try_into().unwrap();
    let mut signature = hex::decode(&kat.signature).unwrap();
    signature[0] ^= 0xff;
    assert!(verify_digest(&key.public_key_bytes(), &digest, &signature).is_err());
}

#[test]
#[ignore]
fn generate_ml_dsa_65_kat() {
    let key = PqKeypair::from_seed([0x01; 32]);
    let digest = [0x02; 32];
    let json = serde_json::json!({
        "seed": hex::encode([0x01u8; 32]),
        "public_key": hex::encode(key.public_key_bytes()),
        "digest": hex::encode(digest),
        "signature": hex::encode(key.sign_digest(&digest)),
    });
    std::fs::write(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/vectors/ml_dsa_65_kat.json"
        ),
        serde_json::to_vec_pretty(&json).unwrap(),
    )
    .unwrap();
}
