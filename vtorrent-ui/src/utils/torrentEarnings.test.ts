// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  buildTorrentEarningsCsv,
  downloadTorrentEarningsCsv,
  summarizeTorrentEarnings,
} from './torrentEarnings'
import type { TorrentSession } from '../hooks/useNode'

const base: TorrentSession = {
  id: 'torrent-1',
  name: 'payload',
  infoHash: 'abc123',
  state: 'Seeding',
  progress: 100,
  sizeBytes: 1024,
  downloadedBytes: 1024,
  uploadedBytes: 1024 ** 3,
  downloadSpeed: 0,
  uploadSpeed: 0,
  peerCount: 0,
  error: null,
  files: [],
  selectedBytesTotal: 0,
  selectedBytesDone: 0,
  etaSecs: null,
  peers: [],
  trackers: [],
  downloadLimitBytesPerSec: 0,
  uploadLimitBytesPerSec: 0,
  sequential: false,
  vtrEarnedSatoshis: 500,
  vtrPaidSatoshis: 200,
  vtrPendingEarnedSatoshis: 100,
  vtrPendingOwedSatoshis: 20,
  vtrSettledEarnedSatoshis: 500,
  vtrSettledPaidSatoshis: 200,
}

function session(overrides: Partial<TorrentSession>): TorrentSession {
  return { ...base, ...overrides }
}

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('torrent earnings', () => {
  it('sums lifetime, pending, paid, and yield across sessions', () => {
    const summary = summarizeTorrentEarnings([
      session({}),
      session({
        id: 'torrent-2',
        state: 'Error',
        uploadedBytes: 0.5 * 1024 ** 3,
        vtrEarnedSatoshis: 250,
        vtrPaidSatoshis: 0,
        vtrPendingEarnedSatoshis: 50,
        vtrPendingOwedSatoshis: 0,
        vtrSettledEarnedSatoshis: 250,
        vtrSettledPaidSatoshis: 0,
      }),
    ])

    expect(summary.lifetimeEarnedSats).toBe(750)
    expect(summary.pendingEarnedSats).toBe(150)
    expect(summary.pendingOwedSats).toBe(20)
    expect(summary.paidSats).toBe(200)
    expect(summary.uploadedGiB).toBe(1.5)
    expect(summary.yieldSatsPerGiB).toBe(500)
    expect(summary.seeding).toBe(1)
    expect(summary.errored).toBe(1)
  })

  it('reports zero yield before any upload', () => {
    const summary = summarizeTorrentEarnings([
      session({ uploadedBytes: 0, vtrEarnedSatoshis: 0 }),
    ])
    expect(summary.yieldSatsPerGiB).toBe(0)
  })

  it('quotes CSV fields and preserves failure text', () => {
    const csv = buildTorrentEarningsCsv([
      session({
        name: 'a,b"c',
        error: 'line1\nline2',
      }),
    ])
    expect(csv.split('\n')[0]).toContain('"id","name","info_hash"')
    expect(csv).toContain('"a,b""c"')
    expect(csv).toContain('"line1\nline2"')
  })

  it('downloads the CSV as an anchor click', () => {
    const createObjectURL = vi.fn(() => 'blob:earnings')
    const revokeObjectURL = vi.fn()
    vi.stubGlobal('URL', { createObjectURL, revokeObjectURL })
    const click = vi
      .spyOn(HTMLAnchorElement.prototype, 'click')
      .mockImplementation(() => {})

    downloadTorrentEarningsCsv([session({})])

    expect(createObjectURL).toHaveBeenCalledOnce()
    expect(click).toHaveBeenCalledOnce()
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:earnings')
  })
})
