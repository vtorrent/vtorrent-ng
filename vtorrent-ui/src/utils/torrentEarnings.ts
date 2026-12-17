import type { TorrentSession } from '../hooks/useNode'

export interface TorrentEarningsSummary {
  lifetimeEarnedSats: number
  pendingEarnedSats: number
  pendingOwedSats: number
  paidSats: number
  settledEarnedSats: number
  settledPaidSats: number
  uploadedBytes: number
  uploadedGiB: number
  yieldSatsPerGiB: number
  seeding: number
  errored: number
}

/// Aggregate the per-session incentive fields. `vtrEarnedSatoshis` is lifetime
/// earned and already includes pending amounts; do not add pending on top.
export function summarizeTorrentEarnings(sessions: TorrentSession[]): TorrentEarningsSummary {
  const total = (pick: (session: TorrentSession) => number) =>
    sessions.reduce((sum, session) => sum + pick(session), 0)
  const lifetimeEarnedSats = total(session => session.vtrEarnedSatoshis)
  const uploadedBytes = total(session => session.uploadedBytes)
  const uploadedGiB = uploadedBytes / 1024 ** 3
  return {
    lifetimeEarnedSats,
    pendingEarnedSats: total(session => session.vtrPendingEarnedSatoshis),
    pendingOwedSats: total(session => session.vtrPendingOwedSatoshis),
    paidSats: total(session => session.vtrPaidSatoshis),
    settledEarnedSats: total(session => session.vtrSettledEarnedSatoshis),
    settledPaidSats: total(session => session.vtrSettledPaidSatoshis),
    uploadedBytes,
    uploadedGiB,
    yieldSatsPerGiB: uploadedGiB > 0 ? lifetimeEarnedSats / uploadedGiB : 0,
    seeding: sessions.filter(session => session.state === 'Seeding').length,
    errored: sessions.filter(session => session.state === 'Error').length,
  }
}

function csvField(value: string | number | null | undefined): string {
  const text = String(value ?? '')
  return `"${text.replace(/"/g, '""')}"`
}

export function buildTorrentEarningsCsv(sessions: TorrentSession[]): string {
  const header = [
    'id',
    'name',
    'info_hash',
    'state',
    'size_bytes',
    'downloaded_bytes',
    'uploaded_bytes',
    'earned_satoshis',
    'paid_satoshis',
    'pending_earned_satoshis',
    'pending_owed_satoshis',
    'settled_earned_satoshis',
    'settled_paid_satoshis',
    'error',
    'vtr_failed_payment_peers',
    'vtr_last_payment_error',
    'vtr_next_payment_retry_at',
  ]
  const rows = sessions.map(session =>
    [
      session.id,
      session.name,
      session.infoHash,
      session.state,
      session.sizeBytes,
      session.downloadedBytes,
      session.uploadedBytes,
      session.vtrEarnedSatoshis,
      session.vtrPaidSatoshis,
      session.vtrPendingEarnedSatoshis,
      session.vtrPendingOwedSatoshis,
      session.vtrSettledEarnedSatoshis,
      session.vtrSettledPaidSatoshis,
      session.error ?? '',
      session.vtrFailedPaymentPeers,
      session.vtrLastPaymentError ?? '',
      session.vtrNextPaymentRetryAt,
    ]
      .map(csvField)
      .join(','),
  )
  return [header.map(csvField).join(','), ...rows].join('\n')
}

export function downloadTorrentEarningsCsv(sessions: TorrentSession[]): void {
  const blob = new Blob([buildTorrentEarningsCsv(sessions)], {
    type: 'text/csv;charset=utf-8',
  })
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = `vtorrent-earnings-${new Date().toISOString().slice(0, 10)}.csv`
  anchor.click()
  URL.revokeObjectURL(url)
}
