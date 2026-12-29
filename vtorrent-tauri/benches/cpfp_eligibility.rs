use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{hint::black_box, sync::Arc, time::Instant};
use tauri::Manager;
use tokio::sync::Mutex;
use vtorrent_core::{address::Address, keys::PrivateKey};
use vtorrent_node::{
    block::{TxOutput, TxType},
    chain::Chain,
    mempool::Mempool,
    testnet::build_testnet_block,
};
use vtorrent_rpc::{cpfp::eligible_outputs, state::AppState as RpcState};
use vtorrent_tauri_lib::{
    commands::wallet::cpfp_outputs,
    state::{AppState, NodeHandle, NodeTasks},
};
use vtorrent_wallet::{
    tx_builder::{output_script_for_address, sign_custom_transaction},
    wallet::Wallet,
};

const WARMUP: usize = 8;
const SAMPLES: usize = 100;

// Response lengths and SHA-256 digests come from docs/cpfp-eligibility-benchmark.md.
const EMPTY_RESPONSE: (usize, &str) = (
    2,
    "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945",
);

fn parent(chain: &mut Chain, pool: &mut Mempool, outputs: &[(&str, u64)]) -> String {
    let key = PrivateKey::from_bytes([37; 32], true).unwrap();
    let sender = Address::from_pubkey(&key.public_key().unwrap(), true, 70).to_string();
    let fee = 1_000.max(outputs.len() as u64 * 50);
    let amount = outputs.iter().map(|(_, value)| value).sum::<u64>() + fee;
    let id = chain.mint_to_address(&sender, amount).unwrap();
    let funding = chain.get_utxo(&id, 0).unwrap();
    let mut tx = chain
        .get_block_at_height(funding.height)
        .unwrap()
        .transactions[0]
        .clone();
    tx.tx_type = TxType::Standard;
    tx.inputs[0].prev_txid = id;
    tx.inputs[0].prev_vout = 0;
    tx.inputs[0].script_sig.clear();
    tx.outputs = outputs
        .iter()
        .map(|(address, value)| TxOutput {
            value: *value,
            script_pubkey: output_script_for_address(address).unwrap(),
        })
        .collect();
    let signed =
        sign_custom_transaction(tx, std::slice::from_ref(funding), &key.to_wif(198)).unwrap();
    let txid = hex::encode(signed.txid());
    assert_eq!(pool.admit_with_chain_fee(chain, signed).unwrap(), fee);
    txid
}

fn percentiles(mut ns: Vec<u128>) -> Value {
    ns.sort_unstable();
    let percentile = |p: usize| ns[(ns.len() * p).div_ceil(100) - 1];
    json!({"p50": percentile(50), "p95": percentile(95), "p99": percentile(99)})
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let mut wallet = Wallet::create("local-regtest").unwrap();
    let [first, second, unused] = [41, 42, 43].map(|byte| {
        let key = PrivateKey::from_bytes([byte; 32], true).unwrap();
        wallet.import_wif(&key.to_wif(198), None).unwrap()
    });
    let foreign = Address::from_hash160(&[11; 20], 70).unwrap().to_string();
    let mut chain = Chain::new_regtest_fast().unwrap();
    let mut pool = Mempool::new(100);
    for value in [8_545, 8_546, 7_000] {
        chain.mint_to_address(&first, value).unwrap();
    }
    chain.mint_to_address(&second, 20_000).unwrap();
    let mut make = |outputs: &[(&str, u64)]| parent(&mut chain, &mut pool, outputs);
    let cases = [
        (
            "large",
            make(&[(&first, 9_999_000)]),
            vec![(0, None)],
            (
                144,
                "18c5453e35b8a736daf037c80b0715bbfe9e2e5ab403316ed05e6865253c621a",
            ),
        ),
        (
            "small",
            make(&[(&first, 1_000)]),
            vec![(0, Some(9_000))],
            (
                135,
                "3398c5ef363ca6b6f7e48b47c2e74b86223a48834da5b2e105913b948525b1ff",
            ),
        ),
        (
            "foreign",
            make(&[(&foreign, 100_000)]),
            vec![],
            EMPTY_RESPONSE,
        ),
        (
            "unused",
            make(&[(&unused, 100_000)]),
            vec![(0, None)],
            (
                141,
                "72432b5a310fc2115900e97bb3e9de9bf8139dc1dd82483d94786a7dace269d5",
            ),
        ),
        (
            "split",
            make(&[
                (&first, 100_000),
                (&foreign, 100_000),
                (&second, 1_000),
                (&first, 1_000),
            ]),
            vec![(0, Some(108_000)), (2, Some(20_454)), (3, Some(9_000))],
            (
                458,
                "ed726c4c50a60ff4afa0f92f64f809b96e1a7f8dbe399a225c216373721562dd",
            ),
        ),
        ("absent", "00".repeat(32), vec![], EMPTY_RESPONSE),
    ];
    if std::env::args().any(|arg| arg == "--dense") {
        let mut background = Mempool::new(32);
        for _ in 0..20 {
            parent(
                &mut chain,
                &mut background,
                &[(foreign.as_str(), 10_000); 512],
            );
        }
        build_testnet_block(&mut chain, &mut background, &[0x51], 1).unwrap();
        assert_eq!(chain.get_utxos_for_address(&foreign).len(), 10_240);
    }
    let utxos = chain.get_utxo_set().len();
    let addresses: Vec<_> = wallet.addresses().into_iter().map(str::to_owned).collect();
    *state.wallet.lock().unwrap() = Some(wallet);
    let rpc = RpcState::new_with_shared(Arc::new(Mutex::new(chain)), Arc::new(Mutex::new(pool)));
    let (stop, _rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc.clone(),
        network: "vtorrent-regtest".into(),
        start_time: Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });
    for (case, id, expected, expected_response) in cases {
        let chain = rpc.chain.lock().await;
        let pool = rpc.mempool.lock().await;
        let rows = eligible_outputs(&chain, &pool, &addresses, &id);
        let reference = serde_json::to_vec(&rows).unwrap();
        assert_eq!(rows.len(), expected.len());
        for (row, (vout, maximum)) in rows.iter().zip(expected) {
            assert_eq!(row.vout, vout);
            let mixed = &serde_json::to_value(row).unwrap()["mixed"];
            assert_eq!(mixed["maximum_fee_sats"], json!(maximum));
        }
        let digest = hex::encode(Sha256::digest(&reference));
        assert_eq!(
            (reference.len(), digest.as_str()),
            expected_response,
            "{case}: actual vs expected (bytes, sha256)"
        );
        let mut direct = Vec::with_capacity(SAMPLES);
        for i in 0..WARMUP + SAMPLES {
            let start = Instant::now();
            let rows = black_box(eligible_outputs(&chain, &pool, &addresses, black_box(&id)));
            let elapsed = start.elapsed().as_nanos();
            assert_eq!(serde_json::to_vec(&rows).unwrap(), reference);
            if i >= WARMUP {
                direct.push(elapsed);
            }
        }
        drop(pool);
        drop(chain);
        let mut command = Vec::with_capacity(SAMPLES);
        for i in 0..WARMUP + SAMPLES {
            let start = Instant::now();
            let rows = cpfp_outputs(state.clone(), id.clone()).await.unwrap();
            let response = serde_json::to_vec(&rows).unwrap();
            let elapsed = start.elapsed().as_nanos();
            assert_eq!(response, reference);
            if i >= WARMUP {
                command.push(elapsed);
            }
        }
        println!(
            "{}",
            json!({
                "case": case, "utxos": utxos, "keys": addresses.len(), "n": SAMPLES,
                "bytes": reference.len(), "sha256": digest,
                "direct_ns": percentiles(direct), "command_ns": percentiles(command),
            })
        );
    }
}
