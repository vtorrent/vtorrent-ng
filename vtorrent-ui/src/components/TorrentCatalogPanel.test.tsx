// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TorrentCatalogPanel from './TorrentCatalogPanel'

const backend = vi.hoisted(() => ({
  list: vi.fn(),
  announce: vi.fn(),
  add: vi.fn(),
}))

vi.mock('../hooks/useTorrentCatalog', () => ({
  listTorrentCatalog: backend.list,
  announceTorrentCatalog: backend.announce,
}))

vi.mock('../hooks/useNode', () => ({
  useTorrentSessions: () => ({
    data: [
      {
        id: 'session-1',
        name: 'demo.bin',
        infoHash: 'aa'.repeat(20),
        state: 'Seeding',
        progress: 100,
        sizeBytes: 4_194_304,
        downloadedBytes: 4_194_304,
        uploadedBytes: 0,
        downloadSpeed: 0,
        uploadSpeed: 0,
        peerCount: 1,
        vtrEarnedSatoshis: 0,
        vtrPaidSatoshis: 0,
        vtrPendingEarnedSatoshis: 0,
        vtrPendingOwedSatoshis: 0,
        vtrSettledEarnedSatoshis: 0,
        vtrSettledPaidSatoshis: 0,
        vtrFailedPaymentPeers: 0,
        vtrLastPaymentError: null,
        vtrNextPaymentRetryAt: 0,
      },
    ],
    loading: false,
    error: null,
    refresh: vi.fn(),
  }),
  addTorrent: backend.add,
}))

const wallet = vi.hoisted(() => ({ unlock: vi.fn() }))

vi.mock('../hooks/useWallet', () => ({
  formatVTR: (sats: number) => `${sats / 100_000_000} VTR`,
  useWallet: () => ({ unlock: wallet.unlock }),
}))

describe('TorrentCatalogPanel', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    Object.assign(navigator, {
      clipboard: { writeText: vi.fn().mockResolvedValue(undefined) },
    })
    backend.list.mockResolvedValue([
      {
        infoHash: 'bb'.repeat(20),
        name: 'catalog.bin',
        totalSize: 2_048,
        category: 'other',
        publisher: null,
        tracker: 'http://tracker.example/announce',
        txid: 'tx-1',
        blockHeight: 12,
        blockHash: 'cc'.repeat(32),
        announcedAt: 1,
      },
    ])
    backend.announce.mockResolvedValue({
      txid: 'deadbeef',
      infoHash: 'aa'.repeat(20),
      totalSize: 4_194_304,
      name: 'demo.bin',
      feeSatoshis: 1_000,
    })
  })
  afterEach(cleanup)

  it('lists announcements and adds one as a magnet', async () => {
    render(<TorrentCatalogPanel />)
    expect(await screen.findByText('catalog.bin')).toBeInTheDocument()
    fireEvent.click(screen.getByTestId('torrent-catalog-add'))
    await waitFor(() =>
      expect(backend.add).toHaveBeenCalledWith(
        `magnet:?xt=urn:btih:${'bb'.repeat(20)}&dn=catalog.bin&tr=http%3A%2F%2Ftracker.example%2Fannounce`,
        'magnet',
        '',
      ),
    )
  })

  it('copies a magnet with the tracker and shows the tracker host', async () => {
    render(<TorrentCatalogPanel />)
    expect(await screen.findByText(/tracker tracker.example/)).toBeInTheDocument()
    fireEvent.click(await screen.findByTestId('torrent-catalog-copy'))
    await waitFor(() =>
      expect(navigator.clipboard.writeText).toHaveBeenCalledWith(
        `magnet:?xt=urn:btih:${'bb'.repeat(20)}&dn=catalog.bin&tr=http%3A%2F%2Ftracker.example%2Fannounce`,
      ),
    )
    expect(await screen.findByText('Copied')).toBeInTheDocument()
  })

  it('announces the selected live session with the passphrase', async () => {
    render(<TorrentCatalogPanel />)
    fireEvent.change(screen.getByTestId('torrent-catalog-passphrase'), {
      target: { value: 'wallet-pass' },
    })
    fireEvent.click(screen.getByTestId('torrent-catalog-announce'))
    await waitFor(() =>
      expect(backend.announce).toHaveBeenCalledWith(
        'aa'.repeat(20),
        'demo.bin',
        4_194_304,
        'wallet-pass',
        undefined,
        'other',
      ),
    )
    expect(await screen.findByTestId('torrent-catalog-result')).toHaveTextContent('deadbeef')
  })

  it('shows a catalog load error instead of pretending it is empty', async () => {
    backend.list.mockRejectedValue({ message: 'catalog unavailable' })
    render(<TorrentCatalogPanel />)
    expect(await screen.findByTestId('torrent-catalog-error')).toHaveTextContent(
      'catalog unavailable',
    )
  })
})
