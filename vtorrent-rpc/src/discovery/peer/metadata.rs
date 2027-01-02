use super::super::{
    agent,
    batches::wire::{frames, Receiver, Record},
    fixture,
    protocol::Link as ProtocolLink,
};

pub(super) const TAG: &[u8; 4] = b"BMT1";
use super::runtime::{fixture_barrier, PeerRuntime, PeerTiming};
use std::collections::VecDeque;
use std::future::{poll_fn, Future};
use std::sync::Arc;
use std::task::Poll;
use tokio::task::JoinSet;
use tokio::time::{Duration, Instant};

struct ActiveRound {
    round: u64,
    target: vtorrent_node::node::discovery::Link,
    packets: VecDeque<Vec<u8>>,
    records: Vec<Record>,
    consents: Vec<agent::ConsentDto>,
    next_at: Instant,
    started: Instant,
    generation: u64,
}

struct Assembly {
    route: vtorrent_node::node::discovery::Link,
    round: u64,
    receiver: Receiver,
    expire: Instant,
    generation: u64,
    forward: bool,
    find: bool,
}

#[derive(Default)]
pub(super) struct MetadataState {
    round: u64,
    last_round_at: Option<Instant>,
    active: Option<ActiveRound>,
    assembly: Option<Assembly>,
    last_completed: Option<u64>,
}

pub(super) fn expire(runtime: &PeerRuntime, state: &mut MetadataState, now: Instant) {
    if state
        .assembly
        .as_ref()
        .is_some_and(|assembly| now >= assembly.expire)
    {
        let assembly = state.assembly.take().unwrap();
        state.last_completed = Some(
            state
                .last_completed
                .map_or(assembly.round, |last| last.max(assembly.round)),
        );
        runtime.note_drop("metadata timeout");
    }
    if state
        .active
        .as_ref()
        .is_some_and(|active| now >= active.started + runtime.timing.window)
    {
        let round = state
            .active
            .as_ref()
            .map(|active| active.round)
            .unwrap_or(0);
        state.active = None;
        runtime.update_metrics(|metrics| {
            metrics.round = round;
            metrics.round_done = true;
            metrics.round_cancelled = true;
        });
        runtime.note_drop("metadata timeout");
    }
}

pub(super) fn next_deadline(
    runtime: &PeerRuntime,
    state: &MetadataState,
    now: Instant,
    timing: PeerTiming,
) -> Instant {
    let poll = Duration::from_millis(50).min(timing.round.max(Duration::from_millis(1)));
    let mut next = now + poll;
    if let Some(active) = &state.active {
        next = next.min(active.next_at);
        next = next.min(active.started + timing.window);
    }
    if let Some(assembly) = &state.assembly {
        next = next.min(assembly.expire);
    }
    if state.active.is_none() {
        if let Some(last) = state.last_round_at {
            let due = last + runtime.timing.round;
            if due > now {
                next = next.min(due);
            }
        }
    }
    if next <= now {
        now + Duration::from_millis(1)
    } else {
        next
    }
}

pub(super) async fn poll(runtime: &Arc<PeerRuntime>, state: &mut MetadataState, now: Instant) {
    if let Some(mut active) = state.active.take() {
        if now < active.next_at {
            state.active = Some(active);
            return;
        }
        let settings = runtime.state.discovery.local().settings;
        let good = settings.share
            && !runtime.state.discovery.suspended()
            && runtime.state.discovery.generation() == active.generation
            && runtime.listener_live()
            && fixture::agent_publisher_consents_active(&runtime.state, &active.consents)
                .unwrap_or(false);
        if !good {
            finish_round(runtime, active.round, true);
            return;
        }
        let Some(packet) = active.packets.pop_front() else {
            finish_round(runtime, active.round, false);
            return;
        };
        let slot = packet.get(13).copied().unwrap_or(0) as usize;
        let keys = super::super::batches::cache::canonical(&runtime.state).await;
        if runtime.stop.is_cancelled()
            || !active
                .records
                .get(slot)
                .is_some_and(|record| keys.iter().any(|key| key.matches(record)))
        {
            finish_round(runtime, active.round, true);
            return;
        }
        let len = packet.len();
        if fixture::charge(&runtime.state, false, true, len).is_err()
            || send_publisher(
                runtime,
                active.target,
                &packet,
                &active.consents,
                active.generation,
            )
            .await
            .is_err()
        {
            finish_round(runtime, active.round, true);
            return;
        }
        let rate = fixture::rate(&runtime.state, false, settings).max(1) as f64;
        let delay = Duration::from_secs_f64(len as f64 * 4.0 / (3.0 * rate));
        let round = active.round;
        let empty = active.packets.is_empty();
        active.next_at = now + delay;
        runtime.update_metrics(|metrics| {
            metrics.metadata_sent += len as u64;
            metrics.round = round;
            if empty {
                metrics.round_done = true;
                metrics.round_cancelled = false;
            }
        });
        if !empty {
            state.active = Some(active);
        }
        return;
    }
    let (settings, generation, suspended) = {
        let local = runtime.state.discovery.local();
        (local.settings, local.generation, local.suspended)
    };
    if !settings.share || suspended {
        return;
    }
    let Some(target_id) = runtime.topology.metadata_target.as_deref() else {
        return;
    };
    if state
        .last_round_at
        .is_some_and(|last| now < last + runtime.timing.round)
    {
        return;
    }
    let Some(target) = PeerRuntime::peer_id(target_id).and_then(|id| runtime.transport.link(id))
    else {
        return;
    };
    let capacity = (fixture::rate(&runtime.state, false, settings) as usize).saturating_mul(3);
    let entries = fixture::approved_records(&runtime.state, capacity).await;
    if entries.is_empty() {
        return;
    }
    let (records, consents): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
    let round = state.round.saturating_add(1);
    let packets = frames(round, &records);
    if packets.is_empty() {
        return;
    }
    state.round = round;
    let started = now;
    let active = ActiveRound {
        round,
        target,
        packets: packets.into_iter().collect(),
        records,
        consents,
        next_at: started,
        started,
        generation,
    };
    runtime.update_metrics(|metrics| {
        metrics.round = round;
        metrics.round_done = false;
        metrics.round_cancelled = false;
    });
    let still_active = || {
        let (share, suspended, current) = {
            let local = runtime.state.discovery.local();
            (local.settings.share, local.suspended, local.generation)
        };
        share
            && !suspended
            && current == generation
            && runtime.listener_live()
            && fixture::agent_publisher_consents_active(&runtime.state, &active.consents)
                .unwrap_or(false)
    };
    let deadline = started + runtime.timing.window;
    match fixture_barrier(
        runtime.barrier_dir.as_deref(),
        "withdraw-round",
        still_active,
        &runtime.stop,
        deadline,
    )
    .await
    {
        Ok(true) => {
            state.last_round_at = Some(started);
            state.active = Some(active);
        }
        Ok(false) | Err(_) => {
            finish_round(runtime, round, true);
        }
    }
}

fn finish_round(runtime: &PeerRuntime, round: u64, cancelled: bool) {
    runtime.update_metrics(|metrics| {
        metrics.round = round;
        metrics.round_done = true;
        metrics.round_cancelled = cancelled;
    });
}

async fn send_publisher(
    runtime: &PeerRuntime,
    target: vtorrent_node::node::discovery::Link,
    packet: &[u8],
    consents: &[agent::ConsentDto],
    generation: u64,
) -> Result<(), String> {
    let mut send = std::pin::pin!(runtime.transport.send(target, packet));
    poll_fn(|cx| {
        if runtime.stop.is_cancelled() || runtime.transport.observed(target).is_none() {
            return Poll::Ready(Err("stale".into()));
        }
        let local = runtime.state.discovery.local();
        let allowed = local.settings.share
            && !local.suspended
            && local.generation == generation
            && runtime.listener_live()
            && consents
                .iter()
                .all(|consent| fixture::approval_active(&local, consent));
        if !allowed {
            return Poll::Ready(Err("stale".into()));
        }
        match send.as_mut().poll(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(_)) => Poll::Ready(Err("send".into())),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

async fn send_forward(
    runtime: &PeerRuntime,
    target: vtorrent_node::node::discovery::Link,
    packet: &[u8],
    generation: u64,
) -> Result<(), String> {
    let mut send = std::pin::pin!(runtime.transport.send(target, packet));
    poll_fn(|cx| {
        if runtime.stop.is_cancelled() || runtime.transport.observed(target).is_none() {
            return Poll::Ready(Err("stale".into()));
        }
        let local = runtime.state.discovery.local();
        if !local.settings.help || local.suspended || local.generation != generation {
            return Poll::Ready(Err("stale".into()));
        }
        match send.as_mut().poll(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(_)) => Poll::Ready(Err("send".into())),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

pub(super) async fn handle_inbox(
    runtime: &Arc<PeerRuntime>,
    state: &mut MetadataState,
    forwards: &mut JoinSet<()>,
    route: vtorrent_node::node::discovery::Link,
    bytes: Vec<u8>,
    now: Instant,
) {
    if !bytes.starts_with(TAG) {
        return;
    }
    if runtime.transport.observed(route).is_none() || bytes.len() < 12 || bytes.len() > 1200 {
        runtime.note_drop("stale frame");
        return;
    }
    let sender = hex::encode(route.0);
    let (settings, generation, suspended) = {
        let local = runtime.state.discovery.local();
        (local.settings, local.generation, local.suspended)
    };
    let forward = settings.help
        && !suspended
        && runtime.topology.forward_from.as_deref() == Some(sender.as_str());
    let find = settings.find
        && !suspended
        && runtime.topology.metadata_source.as_deref() == Some(sender.as_str());
    if !forward && !find {
        runtime.note_drop("stale frame");
        return;
    }
    let round = u64::from_be_bytes(bytes[4..12].try_into().unwrap());
    if round == 0 {
        runtime.note_drop("stale frame");
        return;
    }
    runtime.update_metrics(|metrics| {
        metrics.metadata_received += bytes.len() as u64;
    });
    if state.assembly.is_none() {
        if state.last_completed.is_some_and(|last| round <= last) {
            runtime.note_drop("stale frame");
            return;
        }
        let link = ProtocolLink(route.0, route.1);
        state.assembly = Some(Assembly {
            route,
            round,
            receiver: Receiver::new(link, round, now),
            expire: now + runtime.timing.window,
            generation,
            forward,
            find,
        });
    }
    let Some(assembly) = state.assembly.as_mut() else {
        return;
    };
    if assembly.route != route || assembly.round != round || assembly.generation != generation {
        runtime.note_drop("stale frame");
        return;
    }
    assembly
        .receiver
        .push(ProtocolLink(route.0, route.1), now, &bytes);
    if !assembly.receiver.done() {
        return;
    }
    let done = state.assembly.take().unwrap();
    let records = done.receiver.finish();
    let keys = super::super::batches::cache::canonical(&runtime.state).await;
    let valid: Vec<Record> = records
        .into_iter()
        .filter(|record| keys.iter().any(|key| key.matches(record)))
        .collect();
    if valid.is_empty() {
        runtime.note_drop("stale frame");
        state.last_completed = Some(round);
        return;
    }
    if done.find
        && settings.find
        && !suspended
        && runtime.state.discovery.generation() == done.generation
    {
        let local = runtime.state.discovery.local();
        for key in keys
            .iter()
            .filter(|key| valid.iter().any(|record| key.matches(record)))
        {
            local.cache.insert(*key, runtime.now());
        }
    }
    let mut forwarded = false;
    if done.forward
        && settings.help
        && !suspended
        && runtime.state.discovery.generation() == done.generation
    {
        if let Some(target_id) = runtime.topology.forward_to.as_deref() {
            if let Some(target) =
                PeerRuntime::peer_id(target_id).and_then(|id| runtime.transport.link(id))
            {
                if forwards.is_empty() {
                    let runtime = runtime.clone();
                    let records = valid.clone();
                    forwards.spawn(async move {
                        forward_round(runtime, target, round, records, done.generation).await;
                    });
                    forwarded = true;
                } else {
                    runtime.note_drop("stale frame");
                }
            }
        }
    }
    state.last_completed = Some(round);
    runtime.update_metrics(|metrics| {
        metrics.round = round;
        if !forwarded {
            metrics.round_done = true;
            metrics.round_cancelled = false;
        }
    });
}

async fn forward_round(
    runtime: Arc<PeerRuntime>,
    target: vtorrent_node::node::discovery::Link,
    round: u64,
    records: Vec<Record>,
    generation: u64,
) {
    let packets = frames(round, &records);
    if packets.is_empty() {
        return;
    }
    let mut packets = packets.into_iter();
    for record in &records {
        for _ in 0..record.raw.len().div_ceil(1024) {
            let Some(packet) = packets.next() else {
                return;
            };
            if runtime.stop.is_cancelled() {
                return;
            }
            let keys = super::super::batches::cache::canonical(&runtime.state).await;
            if !keys.iter().any(|key| key.matches(record)) {
                return;
            }
            let (settings, suspended, current_generation) = {
                let local = runtime.state.discovery.local();
                (local.settings, local.suspended, local.generation)
            };
            if !settings.help
                || suspended
                || current_generation != generation
                || runtime.transport.observed(target).is_none()
            {
                return;
            }
            let len = packet.len();
            if fixture::charge(&runtime.state, false, true, len).is_err()
                || send_forward(&runtime, target, &packet, generation)
                    .await
                    .is_err()
            {
                return;
            }
            runtime.update_metrics(|metrics| {
                metrics.metadata_forwarded += len as u64;
                metrics.round = round;
            });
            let rate = fixture::rate(&runtime.state, false, settings).max(1) as f64;
            let delay = Duration::from_secs_f64(len as f64 * 4.0 / (3.0 * rate));
            let deadline = Instant::now() + delay;
            while Instant::now() < deadline {
                let (help, suspended, current_generation) = {
                    let local = runtime.state.discovery.local();
                    (local.settings.help, local.suspended, local.generation)
                };
                if !help || suspended || current_generation != generation {
                    return;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                tokio::select! {
                    _ = runtime.stop.cancelled() => return,
                    _ = tokio::time::sleep(remaining.min(Duration::from_millis(10))) => {}
                }
            }
        }
    }
    finish_round(&runtime, round, false);
}

#[cfg(test)]
mod tests {
    use crate::discovery::Rate;
    use tokio::time::Instant;

    #[tokio::test(start_paused = true)]
    async fn oversized_input_debits_its_bucket_and_counts_rejected_bytes() {
        use crate::{discovery::fixture::charge, state::AppState};
        let state = AppState::new();
        assert!(charge(&state, true, false, 513).is_err());
        assert!(charge(&state, true, false, 1).is_err());
        assert!(charge(&state, true, true, 1201).is_err());
        assert!(charge(&state, true, true, 1).is_err());
        assert_eq!(state.discovery.local().bytes, [0, 1716]);
        assert_eq!(state.discovery.local().drops, 4);
        assert!(charge(&state, false, true, 1200).is_ok());
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        assert!(charge(&state, true, false, 512).is_ok());
        assert!(charge(&state, true, true, 1200).is_ok());
    }

    #[test]
    fn metadata_rate_buckets_do_not_borrow_between_classes() {
        let now = Instant::now();
        let mut rate = Rate::default();
        assert!(rate.take(now, 1024, true, 1200));
        assert!(!rate.take(now, 1024, true, 1));
        assert!(rate.take(now, 1024, false, 512));
        assert!(!rate.take(now, 1024, false, 1));
    }
}
