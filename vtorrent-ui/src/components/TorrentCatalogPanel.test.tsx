// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TorrentCatalogPanel from './TorrentCatalogPanel'

const backend = vi.hoisted(() => ({
  list: vi.fn(),
  announce: vi.fn(),
  add: vi.fn(),
  sessions: vi.fn(),
}))

vi.mock('../hooks/useTorrentCatalog', () => ({
  listTorrentCatalog: backend.list,
  announceTorrentCatalog: backend.announce,
}))

vi.mock('../hooks/useNode', () => ({
  useTorrentSessions: backend.sessions,
  addTorrent: backend.add,
}))

const seed = {
  id: 'session-1',
  name: 'demo.bin',
  infoHash: 'aa'.repeat(20),
  state: 'Seeding',
  sizeBytes: 4_194_304,
  catalogPreview: { name: 'demo.bin', tracker: 'https://tracker.example/announce' },
}

function choose(label: string, option: string | RegExp) {
  fireEvent.click(screen.getByLabelText(label))
  fireEvent.click(screen.getByRole('option', { name: option }))
}

function selectSeed(option?: string | RegExp) {
  fireEvent.click(screen.getByLabelText('Session'))
  const target = option
    ? screen.getByRole('option', { name: option })
    : screen.getAllByRole('option')[1]
  fireEvent.click(target)
}

const wallet = vi.hoisted(() => ({ unlock: vi.fn() }))

vi.mock('../hooks/useWallet', () => ({
  formatVTR: (sats: number) => `${sats / 100_000_000} VTR`,
  useWallet: () => ({ unlock: wallet.unlock }),
}))

describe('TorrentCatalogPanel', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    backend.sessions.mockReturnValue({ data: [seed], loading: false, error: null })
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
      relayed: true,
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
    expect(screen.getByLabelText('Session')).toHaveTextContent('Choose a torrent')
    selectSeed()
    const preview = screen.getByTestId('torrent-catalog-preview')
    expect(preview).toHaveTextContent(seed.infoHash)
    expect(preview).toHaveTextContent('https://tracker.example/announce')
    expect(preview).toHaveTextContent('4194304 bytes')
    expect(preview).toHaveTextContent(/wallet/i)
    expect(preview).toHaveTextContent(/2 sat/i)
    choose('Category', 'books')
    expect(preview).toHaveTextContent('books')
    fireEvent.change(screen.getByTestId('torrent-catalog-passphrase'), {
      target: { value: 'wallet-pass' },
    })
    fireEvent.click(screen.getByTestId('torrent-catalog-announce'))
    await waitFor(() =>
      expect(backend.announce).toHaveBeenCalledWith({
        infoHash: seed.infoHash,
        name: 'demo.bin',
        totalSize: 4_194_304,
        passphrase: 'wallet-pass',
        otpCode: undefined,
        category: 'books',
        selection: { sessionId: seed.id, tracker: seed.catalogPreview.tracker },
      }),
    )
    expect(await screen.findByTestId('torrent-catalog-result')).toHaveTextContent('deadbeef')
  })

  it.each([
    { type: 'WalletLocked' },
    { type: 'Torrent', message: 'Wallet locked' },
  ])('requires fresh approval after a wallet lock ($type)', async rejection => {
    backend.announce.mockRejectedValueOnce(rejection)
    render(<TorrentCatalogPanel />)
    await screen.findByText('catalog.bin')
    selectSeed()
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'wallet-pass' } })
    fireEvent.change(screen.getByLabelText(/2FA code/), { target: { value: '123456' } })
    const button = screen.getByTestId('torrent-catalog-announce')
    fireEvent.click(button)
    await screen.findByTestId(/^torrent-catalog-(announce-error|result)$/)
    expect(backend.announce).toHaveBeenCalledTimes(1)
    expect(wallet.unlock).not.toHaveBeenCalled()
    expect(screen.queryByTestId('torrent-catalog-result')).not.toBeInTheDocument()
    expect(screen.getByTestId('torrent-catalog-announce-error')).toHaveTextContent(/unlock.*review/i)
    expect(screen.getByLabelText('Session')).toHaveTextContent('Choose a torrent')
    expect(screen.getByLabelText('Wallet passphrase')).toHaveValue('')
    expect(screen.getByLabelText(/2FA code/)).toHaveValue('')
    expect(button).toBeDisabled()
  })

  it('excludes unverified, private and older sessions with no public preview', async () => {
    backend.sessions.mockReturnValue({ data: [
      { ...seed, name: 'private.bin', catalogPreview: null },
      { ...seed, id: 'magnet', name: 'hint.bin', state: 'Queued', catalogPreview: null },
      { ...seed, id: 'legacy', name: 'legacy.bin', catalogPreview: undefined },
    ] })
    render(<TorrentCatalogPanel />)
    await screen.findByText('catalog.bin')
    expect(screen.queryByLabelText('Session')).not.toBeInTheDocument()
    expect(screen.queryByTestId('torrent-catalog-announce')).not.toBeInTheDocument()
    expect(screen.getByText(/complete public/i)).toBeInTheDocument()
  })

  it('warns before a trackerless announcement and shows only the encoded name in the preview', async () => {
    backend.sessions.mockReturnValue({ data: [{
      ...seed, name: 'é'.repeat(26), trackers: ['https://tracker.example/announce?token=synthetic'],
      catalogPreview: { name: 'é'.repeat(21), tracker: null },
    }] })
    render(<TorrentCatalogPanel />)
    await screen.findByText('catalog.bin')
    selectSeed()
    const preview = screen.getByTestId('torrent-catalog-preview')
    expect(preview).toHaveTextContent('é'.repeat(21))
    expect(preview).not.toHaveTextContent('é'.repeat(22))
    expect(preview).toHaveTextContent(/no tracker/i)
    expect(preview).toHaveTextContent(/may not find peers/i)
    expect(preview).toHaveTextContent(/1 sat/i)
    expect(screen.queryByText(/synthetic/)).not.toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'wallet-pass' } })
    expect(screen.getByTestId('torrent-catalog-announce')).toBeEnabled()
    fireEvent.click(screen.getByTestId('torrent-catalog-announce'))
    await screen.findByTestId('torrent-catalog-result')
    expect(backend.announce).toHaveBeenCalledWith(expect.objectContaining({
      name: 'é'.repeat(26), selection: { sessionId: seed.id, tracker: null },
    }))
  })

  it('does not transfer authorization to a different session when polling removes a selection', async () => {
    const { rerender } = render(<TorrentCatalogPanel />)
    await screen.findByText('catalog.bin')
    selectSeed()
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'wallet-pass' } })
    fireEvent.change(screen.getByLabelText(/2FA code/), { target: { value: '123456' } })
    const other = { ...seed, id: 'replacement' }
    backend.sessions.mockReturnValue({ data: [other] })
    rerender(<TorrentCatalogPanel />)
    expect(screen.getByLabelText('Session')).toHaveTextContent('Choose a torrent')
    choose('Session', /demo\.bin/)
    expect(screen.getByLabelText('Wallet passphrase')).toHaveValue('')
    expect(screen.getByLabelText(/2FA code/)).toHaveValue('')
    expect(screen.getByTestId('torrent-catalog-announce')).toBeDisabled()
    expect(backend.announce).not.toHaveBeenCalled()
  })

  it('invalidates the selection if a session poll fails with stale data', async () => {
    const { rerender } = render(<TorrentCatalogPanel />)
    await screen.findByText('catalog.bin')
    selectSeed()
    backend.sessions.mockReturnValue({ data: [seed], error: 'Sessions unavailable' })
    rerender(<TorrentCatalogPanel />)
    expect(screen.getByText(/Sessions unavailable/)).toBeInTheDocument()
    expect(screen.queryByTestId('torrent-catalog-announce')).not.toBeInTheDocument()
    backend.sessions.mockReturnValue({ data: [seed] })
    rerender(<TorrentCatalogPanel />)
    expect(screen.getByLabelText('Session')).toHaveTextContent('Choose a torrent')
  })

  it('keeps authorization only while the public fields stay the same', async () => {
    const { rerender } = render(<TorrentCatalogPanel />)
    await screen.findByText('catalog.bin')
    selectSeed()
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'wallet-pass' } })
    backend.sessions.mockReturnValue({ data: [{ ...seed, uploadedBytes: 4096 }] })
    rerender(<TorrentCatalogPanel />)
    expect(screen.getByTestId('torrent-catalog-announce')).toBeEnabled()
    backend.sessions.mockReturnValue({ data: [{ ...seed, catalogPreview: { name: seed.name, tracker: null } }] })
    rerender(<TorrentCatalogPanel />)
    expect(screen.getByLabelText('Session')).toHaveTextContent('Choose a torrent')
    expect(screen.getByLabelText('Wallet passphrase')).toHaveValue('')
    expect(screen.getByTestId('torrent-catalog-announce')).toBeDisabled()
  })

  it('keeps the last submitted receipt while clearing stale authorization after a poll failure', async () => {
    const { rerender } = render(<TorrentCatalogPanel />)
    await screen.findByText('catalog.bin')
    selectSeed()
    fireEvent.change(screen.getByTestId('torrent-catalog-passphrase'), {
      target: { value: 'wallet-pass' },
    })
    fireEvent.change(screen.getByTestId('torrent-catalog-otp'), {
      target: { value: '123456' },
    })
    fireEvent.click(screen.getByTestId('torrent-catalog-announce'))
    expect(await screen.findByTestId('torrent-catalog-result')).toHaveTextContent('deadbeef')
    backend.sessions.mockReturnValue({ data: [seed], loading: false, error: 'Offline' })
    rerender(<TorrentCatalogPanel />)
    expect(screen.getByText('Offline')).toBeVisible()
    expect(screen.getByTestId('torrent-catalog-result')).toHaveTextContent('deadbeef')
    backend.sessions.mockReturnValue({ data: [seed], loading: false, error: null })
    rerender(<TorrentCatalogPanel />)
    expect(screen.getByLabelText('Session')).toHaveTextContent('Choose a torrent')
    expect(screen.getByTestId('torrent-catalog-passphrase')).toHaveValue('')
    expect(screen.getByTestId('torrent-catalog-result')).toHaveTextContent('deadbeef')
    expect(screen.getByTestId('torrent-catalog-result')).toHaveTextContent('0.00001 VTR')
    expect(backend.announce).toHaveBeenCalledTimes(1)
  })

  it('associates the trackerless warning and cost with both controls', async () => {
    backend.sessions.mockReturnValue({
      data: [{
        ...seed,
        name: 'é'.repeat(26),
        catalogPreview: { name: 'é'.repeat(21), tracker: null },
      }],
    })
    render(<TorrentCatalogPanel />)
    await screen.findByText('catalog.bin')
    selectSeed()
    for (const testId of ['torrent-catalog-passphrase', 'torrent-catalog-announce']) {
      const control = screen.getByTestId(testId)
      expect(control).toHaveAccessibleDescription(/No tracker will be published/)
      expect(control).toHaveAccessibleDescription(/1 sat/)
    }
  })

  it('reports local admission differently when relaying is unavailable', async () => {
    backend.announce.mockResolvedValueOnce({
      txid: 'deadbeef',
      infoHash: 'aa'.repeat(20),
      totalSize: 4_194_304,
      name: 'demo.bin',
      feeSatoshis: 1_000,
      relayed: false,
    })
    render(<TorrentCatalogPanel />)
    await screen.findByText('catalog.bin')
    selectSeed()
    fireEvent.change(screen.getByTestId('torrent-catalog-passphrase'), {
      target: { value: 'wallet-pass' },
    })
    fireEvent.click(screen.getByTestId('torrent-catalog-announce'))
    const result = await screen.findByTestId('torrent-catalog-result')
    expect(result).toHaveTextContent(/admitted locally/i)
    expect(result).toHaveTextContent(/relay is unavailable/i)
    expect(result).not.toHaveTextContent(/appears after it is mined/i)
    expect(backend.announce).toHaveBeenCalledTimes(1)
  })

  it('shows a catalog load error instead of pretending it is empty', async () => {
    backend.list.mockRejectedValue({ message: 'catalog unavailable' })
    render(<TorrentCatalogPanel />)
    expect(await screen.findByTestId('torrent-catalog-error')).toHaveTextContent(
      'catalog unavailable',
    )
  })
})
