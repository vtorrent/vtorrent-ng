// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import TorrentFilesPanel from './TorrentFilesPanel'
import { moveTorrent, setTorrentFilePriorities, setTorrentSequential, type TorrentSession } from '../hooks/useNode'

vi.mock('../hooks/useNode', () => ({
  moveTorrent: vi.fn(),
  setTorrentFilePriorities: vi.fn(),
  setTorrentSequential: vi.fn(),
}))

const torrent: TorrentSession = {
  id: 'torrent-1',
  name: 'Test torrent',
  infoHash: 'abc123',
  state: 'Paused',
  progress: 50,
  sizeBytes: 8,
  downloadedBytes: 4,
  uploadedBytes: 0,
  downloadSpeed: 0,
  uploadSpeed: 0,
  peerCount: 1,
  error: null,
  files: [
    { index: 0, path: 'a.bin', length: 4, priority: 'normal' },
    { index: 1, path: 'b.bin', length: 4, priority: 'normal' },
  ],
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

function choosePriority(file: string, option: string) {
  fireEvent.click(screen.getByLabelText(`Priority for ${file}`))
  fireEvent.click(screen.getByRole('option', { name: option }))
}

describe('TorrentFilesPanel', () => {
  afterEach(cleanup)

  it('saves the whole priority list when one file changes', async () => {
    const onSaved = vi.fn()
    render(<TorrentFilesPanel torrent={torrent} onSaved={onSaved} />)
    choosePriority('b.bin', 'Skip')
    await waitFor(() =>
      expect(setTorrentFilePriorities).toHaveBeenCalledWith('torrent-1', ['normal', 'skip']),
    )
    expect(onSaved).toHaveBeenCalled()
  })

  it('moves downloaded data to a chosen directory', async () => {
    const onSaved = vi.fn()
    const prompt = vi.spyOn(window, 'prompt').mockReturnValue('/tmp/moved')
    render(<TorrentFilesPanel torrent={torrent} onSaved={onSaved} />)
    fireEvent.click(screen.getByTestId('torrent-move'))
    await waitFor(() =>
      expect(moveTorrent).toHaveBeenCalledWith('torrent-1', '/tmp/moved'),
    )
    expect(onSaved).toHaveBeenCalled()
    prompt.mockRestore()
  })

  it('saves the sequential download setting', async () => {
    const onSaved = vi.fn()
    render(<TorrentFilesPanel torrent={torrent} onSaved={onSaved} />)
    fireEvent.click(screen.getByTestId('torrent-sequential'))
    await waitFor(() =>
      expect(setTorrentSequential).toHaveBeenCalledWith('torrent-1', true),
    )
    expect(onSaved).toHaveBeenCalled()
  })

  it('refuses to skip every file', async () => {
    render(<TorrentFilesPanel torrent={torrent} onSaved={vi.fn()} />)
    choosePriority('a.bin', 'Skip')
    await waitFor(() => expect(screen.getByLabelText('Priority for b.bin')).toBeEnabled())
    choosePriority('b.bin', 'Skip')
    expect(await screen.findByText('Select at least one file')).toBeInTheDocument()
  })
})
