//! Shared token-bucket rate limiter for torrent upload/download.

use tokio::sync::{watch, Mutex};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

struct RateState {
    tokens: f64,
    last: Instant,
}

pub struct TorrentRateLimiter {
    download_rate: watch::Sender<u64>,
    upload_rate: watch::Sender<u64>,
    download: Mutex<RateState>,
    upload: Mutex<RateState>,
}

impl TorrentRateLimiter {
    pub fn new(download_rate: u64, upload_rate: u64) -> Self {
        Self {
            download_rate: watch::channel(download_rate).0,
            upload_rate: watch::channel(upload_rate).0,
            download: Mutex::new(RateState {
                tokens: download_rate as f64,
                last: Instant::now(),
            }),
            upload: Mutex::new(RateState {
                tokens: upload_rate as f64,
                last: Instant::now(),
            }),
        }
    }

    pub fn set_rates(&self, download_rate: u64, upload_rate: u64) {
        self.download_rate.send_replace(download_rate);
        self.upload_rate.send_replace(upload_rate);
    }

    pub fn download_rate(&self) -> u64 {
        *self.download_rate.borrow()
    }

    pub fn upload_rate(&self) -> u64 {
        *self.upload_rate.borrow()
    }

    pub async fn consume_download(&self, bytes: u64, cancel: &CancellationToken) {
        consume(&self.download, &self.download_rate, bytes, cancel).await;
    }

    pub async fn consume_upload(&self, bytes: u64, cancel: &CancellationToken) {
        consume(&self.upload, &self.upload_rate, bytes, cancel).await;
    }
}

async fn consume(
    mutex: &Mutex<RateState>,
    rate: &watch::Sender<u64>,
    bytes: u64,
    cancel: &CancellationToken,
) {
    if bytes == 0 || *rate.borrow() == 0 {
        return;
    }
    let mut state = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        state = mutex.lock() => state,
    };
    let mut rates = rate.subscribe();
    let mut rate = *rates.borrow_and_update() as f64;
    let now = Instant::now();
    let elapsed = now.saturating_duration_since(state.last).as_secs_f64();
    state.tokens = (state.tokens + elapsed * rate).min(rate);
    state.last = now;
    let need = bytes as f64;
    if state.tokens >= need {
        state.tokens -= need;
        return;
    }
    let mut remaining = need - state.tokens;
    state.tokens = 0.0;
    while remaining > 0.0 && rate > 0.0 {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs_f64(remaining / rate)) => break,
            _ = rates.changed() => {
                let now = Instant::now();
                remaining -= now.duration_since(state.last).as_secs_f64() * rate;
                state.last = now;
                rate = *rates.borrow_and_update() as f64;
            }
        }
    }
    state.last = Instant::now();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unlimited_limiter_does_not_sleep() {
        let limiter = TorrentRateLimiter::new(0, 0);
        let cancel = CancellationToken::new();
        let start = Instant::now();
        limiter.consume_download(10 * 1024 * 1024, &cancel).await;
        limiter.consume_upload(10 * 1024 * 1024, &cancel).await;
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn concurrent_peers_share_the_rate_and_cancel_independently() {
        let limiter = TorrentRateLimiter::new(0, 1024);
        let active = CancellationToken::new();
        let cancelled = CancellationToken::new();
        tokio::time::pause();
        let mut first = Box::pin(limiter.consume_upload(2048, &active));
        tokio::select! {
            biased;
            _ = &mut first => panic!("first upload did not wait"),
            _ = tokio::task::yield_now() => (),
        }
        cancelled.cancel();
        tokio::time::timeout(
            Duration::from_millis(1),
            limiter.consume_upload(1024, &cancelled),
        )
        .await
        .unwrap();
        let both = async {
            tokio::join!(first, limiter.consume_upload(1024, &active));
        };
        tokio::pin!(both);
        assert!(tokio::time::timeout(Duration::from_millis(1500), &mut both)
            .await
            .is_err());
        tokio::time::timeout(Duration::from_secs(1), both)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn changing_the_limit_wakes_active_and_queued_peers() {
        let limiter = TorrentRateLimiter::new(1, 0);
        let cancel = CancellationToken::new();
        tokio::time::pause();
        let both = async {
            tokio::join!(
                limiter.consume_download(1024, &cancel),
                limiter.consume_download(1024, &cancel)
            );
        };
        tokio::pin!(both);
        assert!(tokio::time::timeout(Duration::from_secs(1), &mut both)
            .await
            .is_err());
        limiter.set_rates(1024, 0);
        assert!(tokio::time::timeout(Duration::from_millis(1500), &mut both)
            .await
            .is_err());
        limiter.set_rates(0, 0);
        tokio::time::timeout(Duration::from_millis(1), both)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn limited_limiter_sleeps_for_large_transfers() {
        let limiter = TorrentRateLimiter::new(1024, 1024);
        let cancel = CancellationToken::new();
        let start = Instant::now();
        limiter.consume_download(4096, &cancel).await;
        assert!(start.elapsed() >= Duration::from_millis(100));
    }
}
