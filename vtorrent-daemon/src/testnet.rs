//! Public-testnet block producer.
//!
//! One seed runs this loop; it confirms ordinary mempool transactions and the
//! faucet mint blocks without requiring a staker.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, Mutex};
use vtorrent_node::block::Block;
use vtorrent_node::chain::Chain;
use vtorrent_node::consensus::COIN;
use vtorrent_node::mempool::Mempool;
use vtorrent_node::testnet::build_testnet_block;

pub const PRODUCER_INTERVAL: Duration = Duration::from_secs(5);

pub async fn produce_once(
    chain: &Arc<Mutex<Chain>>,
    mempool: &Arc<Mutex<Mempool>>,
    block_submit: &Option<mpsc::Sender<Block>>,
    script_pubkey: &[u8],
    amount: u64,
) -> anyhow::Result<u32> {
    let (block, height) = {
        let mut chain = chain.lock().await;
        let mut mempool = mempool.lock().await;
        build_testnet_block(&mut chain, &mut mempool, script_pubkey, amount)
            .map_err(|error| anyhow::anyhow!("{error}"))?
    };
    if let Some(sender) = block_submit {
        let _ = sender.try_send(block);
    }
    Ok(height)
}

pub fn spawn_producer(
    chain: Arc<Mutex<Chain>>,
    mempool: Arc<Mutex<Mempool>>,
    block_submit: Option<mpsc::Sender<Block>>,
    script_pubkey: Vec<u8>,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        loop {
            ticker.tick().await;
            match produce_once(&chain, &mempool, &block_submit, &script_pubkey, COIN).await {
                Ok(height) => tracing::debug!(height, "public-testnet block produced"),
                Err(error) => tracing::warn!("public-testnet producer failed: {error}"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn producer_step_appends_a_block_and_submits_it() {
        let chain = Arc::new(Mutex::new(Chain::new_regtest_fast().unwrap()));
        let mempool = Arc::new(Mutex::new(Mempool::new(1_000)));
        let (tx, mut rx) = mpsc::channel(1);
        let script = vtorrent_core::address::Address::parse("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k")
            .unwrap()
            .p2pkh_script_pubkey();
        let height = produce_once(&chain, &mempool, &Some(tx), &script, COIN)
            .await
            .unwrap();
        assert_eq!(height, 1);
        assert_eq!(chain.lock().await.best_height(), 1);
        assert!(rx.try_recv().is_ok());
    }
}
