// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import TorrentLimitsPanel from './TorrentLimitsPanel'
import { setTorrentLimits, type TorrentSession } from '../hooks/useNode'

vi.mock('../hooks/useNode', () => ({
  setTorrentLimits: vi.fn(),
}))

const torrent: TorrentSession = {
  id: 'torrent-1',
  name: 'Test torrent',
  infoHash: 'abc123',
  state: 'Downloading',
  progress: 50,
  sizeBytes: 8,
  downloadedBytes: 4,
  uploadedBytes: 0,
  downloadSpeed: 1024,
  uploadSpeed: 0,
  peerCount: 1,
  error: null,
  files: [],
  selectedBytesTotal: 8,
  selectedBytesDone: 4,
  etaSecs: 4,
  peers: [],
  trackers: [],
  downloadLimitBytesPerSec: 0,
  uploadLimitBytesPerSec: 0,
  sequential: false,
  vtrEarnedSatoshis: 0,
  vtrPaidSatoshis: 0,
  vtrPendingEarnedSatoshis: 0,
  vtrPendingOwedSatoshis: 0,
  vtrSettledEarnedSatoshis: 0,
  vtrSettledPaidSatoshis: 0,
  vtrFailedPaymentPeers: 0,
  vtrLastPaymentError: null,
  vtrNextPaymentRetryAt: 0,
}

describe('TorrentLimitsPanel', () => {
  afterEach(cleanup)

  it('saves per-torrent limits in bytes per second', async () => {
    const onSaved = vi.fn()
    render(<TorrentLimitsPanel torrent={torrent} onSaved={onSaved} />)
    fireEvent.change(screen.getByLabelText('Download (KB/s)'), { target: { value: '256' } })
    fireEvent.change(screen.getByLabelText('Upload (KB/s)'), { target: { value: '64' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save limits' }))
    await waitFor(() =>
      expect(setTorrentLimits).toHaveBeenCalledWith('torrent-1', 262_144, 65_536),
    )
    expect(onSaved).toHaveBeenCalled()
  })
})
