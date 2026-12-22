// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom'
import { afterEach, describe, expect, it, vi } from 'vitest'
import TorrentPage from './TorrentPage'
import { addTorrent, pauseTorrent, recheckTorrent, removeTorrent, forceRemoveTorrent } from '../hooks/useNode'

const torrent = vi.hoisted(() => ({
  id: 'torrent-1',
  name: 'Test torrent',
  infoHash: 'ab'.repeat(20),
  state: 'Downloading',
  progress: 25,
  sizeBytes: 1024,
  downloadedBytes: 256,
  uploadedBytes: 0,
  downloadSpeed: 0,
  uploadSpeed: 0,
  peerCount: 2,
  error: null as string | null,
  files: [
    { index: 0, path: 'a.bin', length: 512, priority: 'normal' as const },
    { index: 1, path: 'b.bin', length: 512, priority: 'normal' as const },
  ],
  selectedBytesTotal: 1024,
  selectedBytesDone: 256,
  etaSecs: 90,
  peers: [
    { ip: '1.2.3.4', port: 6881, peerId: null },
    { ip: '2001:db8::1', port: 51413, peerId: null },
  ],
  trackers: ['http://tracker.example/announce'],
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
  vtrLastPaymentError: null as string | null,
  vtrNextPaymentRetryAt: 0,
}))

const sessionRequest = vi.hoisted((): { loading: boolean; error: string | null } => ({
  loading: false,
  error: null,
}))

const pageMocks = vi.hoisted(() => ({
  refresh: vi.fn(),
  retryPayment: vi.fn(),
  paymentsEnabled: vi.fn<() => boolean | undefined>(() => true),
  settingsError: vi.fn<() => string | null>(() => null),
}))

vi.mock('../hooks/useNode', () => ({
  useTorrentSessions: () => ({
    data: sessionRequest.loading ? [] : [torrent],
    ...sessionRequest,
    refresh: pageMocks.refresh,
  }),
  addTorrent: vi.fn(),
  pauseTorrent: vi.fn(),
  resumeTorrent: vi.fn(),
  recheckTorrent: vi.fn(),
  setTorrentFilePriorities: vi.fn(),
  setTorrentLimits: vi.fn(),
  removeTorrent: vi.fn(),
  forceRemoveTorrent: vi.fn(),
  setTorrentSeeding: vi.fn(),
  useTorrentSettings: () => ({
    data: {
      downloadDir: '/tmp/downloads',
      downloadLimitBytesPerSec: 0,
      uploadLimitBytesPerSec: 0,
      seedRatioTarget: 0,
      incentiveBudgetSats: 1_000_000_000,
      incentivePaymentCapSats: 100_000_000,
      incentivePaymentsEnabled: pageMocks.paymentsEnabled(),
      seeding: false,
      seededTorrents: 0,
      vtrMinHoldingSats: 10_000_000_000,
      vtrMinHoldingAgeSecs: 0,
      torrentEncryption: 'prefer',
    },
    loading: false,
    error: pageMocks.settingsError(),
    refresh: vi.fn(),
  }),
  getTorrentSettings: vi.fn(),
  setTorrentSettings: vi.fn(),
  retryTorrentIncentivePayment: pageMocks.retryPayment,
}))

vi.mock('../hooks/useWallet', () => ({
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

function ChatLocationProbe() {
  const location = useLocation()
  return <pre data-testid="chat-location-state">{JSON.stringify(location.state)}</pre>
}

function renderPage() {
  return render(
    <MemoryRouter initialEntries={['/torrents']}>
      <Routes>
        <Route path="/torrents" element={<TorrentPage />} />
        <Route path="/chat" element={<ChatLocationProbe />} />
      </Routes>
    </MemoryRouter>,
  )
}

function readChatState(): Record<string, unknown> {
  return JSON.parse(screen.getByTestId('chat-location-state').textContent ?? 'null') as Record<
    string,
    unknown
  >
}

describe('torrent controls', () => {
  afterEach(() => {
    cleanup()
    sessionRequest.loading = false
    sessionRequest.error = null
    torrent.uploadedBytes = 0
    torrent.vtrPendingEarnedSatoshis = 0
  })

  it('pauses a running torrent', async () => {
    renderPage()
    const pause = screen.getByRole('button', { name: /Pause/ })
    expect(pause).not.toBeDisabled()
    fireEvent.click(pause)
    await waitFor(() => expect(pauseTorrent).toHaveBeenCalledWith('torrent-1'))
  })

  it('rechecks a paused torrent', async () => {
    torrent.state = 'Paused'
    renderPage()
    fireEvent.click(screen.getByRole('button', { name: /Recheck/ }))
    await waitFor(() => expect(recheckTorrent).toHaveBeenCalledWith('torrent-1'))
    torrent.state = 'Downloading'
  })

  it('shows file priorities for a paused torrent', () => {
    torrent.state = 'Paused'
    renderPage()
    fireEvent.click(screen.getByRole('button', { name: /Choose files/ }))
    expect(screen.getByTestId('torrent-files-panel')).toBeInTheDocument()
    torrent.state = 'Downloading'
  })

  it('shows the VTR holding requirement in the add form', () => {
    renderPage()
    fireEvent.click(screen.getByRole('button', { name: /Add Torrent/ }))
    expect(screen.getByRole('textbox', { name: 'Magnet Link' })).toBeVisible()
    expect(screen.getByText(/Downloads require holding 100 VTR\./)).toBeInTheDocument()
  })

  it('explains how to enable inbound seeding on the daemon separately from settlement', () => {
    renderPage()
    expect(screen.queryByTestId('torrent-seeding-toggle')).not.toBeInTheDocument()
    expect(screen.getByText(/Inbound seeding is off/)).toHaveTextContent('--torrent-listen')
    expect(screen.getByText(/0\.5 VTR per GiB/)).toBeInTheDocument()
    expect(screen.queryByText(/automatic settlement require the daemon/)).not.toBeInTheDocument()
  })

  it('brackets IPv6 peer addresses in the diagnostics', () => {
    renderPage()
    expect(screen.getByText(/\[2001:db8::1\]:51413/)).toBeInTheDocument()
  })

  it('shows the listed-session earnings summary and export control', () => {
    renderPage()
    expect(screen.getByText('Listed sessions earned')).toBeInTheDocument()
    expect(screen.getByText('No uploads yet')).toBeInTheDocument()
    expect(screen.getByTestId('torrent-export-earnings')).toBeEnabled()
  })

  it('uses the RPC percentage units directly at 0, 25, and 100 percent', () => {
    for (const value of [0, 25, 100]) {
      torrent.progress = value
      const view = renderPage()
      expect(screen.getByText(new RegExp(`^${value}%`))).toBeInTheDocument()
      view.unmount()
    }
    torrent.progress = 25
  })

  it('distinguishes pending uploads from a session with no uploads', () => {
    torrent.uploadedBytes = 16 * 1024 * 1024
    torrent.vtrPendingEarnedSatoshis = 781_250
    renderPage()
    expect(screen.queryByText(/No uploads yet/)).not.toBeInTheDocument()
    expect(screen.getByText('16.0 MB uploaded · pending +0.0078125 VTR')).toBeInTheDocument()
  })

  it('prevents exporting an empty CSV while the first session request is pending', () => {
    sessionRequest.loading = true
    renderPage()
    expect(screen.getByTestId('torrent-export-earnings')).toBeDisabled()
  })

  it('prevents exporting stale earnings if the session request failed', () => {
    sessionRequest.error = 'Node unavailable'
    renderPage()
    expect(screen.getByTestId('torrent-export-earnings')).toBeDisabled()
  })

  it('shows the ETA and opens per-torrent limits', () => {
    renderPage()
    expect(screen.getByText(/ETA 1m 30s/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /Limits for/ }))
    expect(screen.getByTestId('torrent-limits-panel')).toBeInTheDocument()
  })

  it('shows why a torrent stopped', () => {
    torrent.state = 'Error'
    torrent.error = 'torrent stopped at 512 of 4096 bytes after 10 retries; re-add it when a peer is available'
    renderPage()
    expect(screen.getByText(/stopped at 512 of 4096 bytes/)).toBeInTheDocument()
    torrent.state = 'Downloading'
    torrent.error = null
  })

  it('offers force removal when normal removal fails', async () => {
    vi.mocked(removeTorrent).mockRejectedValueOnce(new Error('outstanding debt'))
    renderPage()
    fireEvent.click(screen.getByRole('button', { name: /Remove Test torrent/ }))
    expect(await screen.findByText(/Force-remove/)).toBeInTheDocument()
    expect(screen.getByLabelText(/2FA code/)).toBeVisible()
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), {
      target: { value: 'journey-webdriver-pass' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Force remove' }))
    await waitFor(() =>
      expect(forceRemoveTorrent).toHaveBeenCalledWith(
        'torrent-1',
        'journey-webdriver-pass',
        undefined,
      ),
    )
  })

  it('offers Discuss and Share navigation from a torrent row', () => {
    vi.mocked(addTorrent).mockClear()
    renderPage()
    fireEvent.click(screen.getByTestId('torrent-discuss-torrent-1'))
    const discuss = readChatState()
    expect(discuss.thread).toEqual({
      kind: 'torrent',
      infoHash: 'ab'.repeat(20),
      name: 'Test torrent',
    })
    expect(discuss).not.toHaveProperty('magnetDraft')
    expect(addTorrent).not.toHaveBeenCalled()
    cleanup()

    renderPage()
    fireEvent.click(screen.getByTestId('torrent-share-torrent-1'))
    const share = readChatState()
    expect(share.thread).toEqual({
      kind: 'torrent',
      infoHash: 'ab'.repeat(20),
      name: 'Test torrent',
    })
    expect(share.magnetDraft).toEqual({
      infoHash: 'ab'.repeat(20),
      name: 'Test torrent',
      totalSize: 1024,
      magnet: `magnet:?xt=urn:btih:${'ab'.repeat(20)}&dn=Test%20torrent&tr=${encodeURIComponent('http://tracker.example/announce')}`,
    })
    expect(addTorrent).not.toHaveBeenCalled()
  })

  it('disables Discuss and Share for an invalid info hash with a reason', () => {
    torrent.infoHash = 'abc123'
    try {
      renderPage()
      const discuss = screen.getByTestId('torrent-discuss-torrent-1')
      const share = screen.getByTestId('torrent-share-torrent-1')
      expect(discuss).toBeDisabled()
      expect(share).toBeDisabled()
      expect(discuss.getAttribute('title')).toMatch(/info hash/i)
      expect(share.getAttribute('title')).toMatch(/info hash/i)
      expect(screen.getByTestId('torrent-chat-unavailable-torrent-1')).toHaveTextContent(/info hash/i)
    } finally {
      torrent.infoHash = 'ab'.repeat(20)
    }
  })

  it.each([
    { enabled: false, error: null },
    { enabled: undefined, error: null },
    { enabled: true, error: 'Daemon offline' },
  ])('keeps failures without promising retries with daemon payments=$enabled and error=$error', ({ enabled, error }) => {
    pageMocks.paymentsEnabled.mockReturnValue(enabled)
    pageMocks.settingsError.mockReturnValue(error)
    torrent.vtrFailedPaymentPeers = 1
    torrent.vtrNextPaymentRetryAt = 1_700_000_000
    try {
      renderPage()
      expect(screen.getByTestId('torrent-payment-failure-torrent-1')).toBeInTheDocument()
      expect(screen.getByText(/0\.5 VTR per GiB/)).toHaveTextContent(
        enabled === false ? /payments turned off/ : /check the daemon startup options/i,
      )
      expect(screen.queryByTestId('torrent-retry-payment-torrent-1')).toBeNull()
      expect(screen.queryByText(/Next retry:/)).toBeNull()
    } finally {
      pageMocks.paymentsEnabled.mockReset()
      pageMocks.settingsError.mockReset()
      torrent.vtrFailedPaymentPeers = 0
      torrent.vtrNextPaymentRetryAt = 0
    }
  })

  it('renders a payment failure notice and retries payment for a torrent row', async () => {
    pageMocks.refresh.mockClear()
    pageMocks.retryPayment.mockReset()
    pageMocks.retryPayment.mockResolvedValueOnce({
      success: true,
      message: 'payment retry requested',
    })
    torrent.vtrFailedPaymentPeers = 2
    torrent.vtrLastPaymentError = 'insufficient funds'
    torrent.vtrNextPaymentRetryAt = 1_700_000_000
    try {
      renderPage()
      const notice = screen.getByTestId('torrent-payment-failure-torrent-1')
      expect(notice).toHaveTextContent(/2 peers failed/)
      expect(notice).toHaveTextContent('insufficient funds')
      fireEvent.click(screen.getByTestId('torrent-retry-payment-torrent-1'))
      await waitFor(() =>
        expect(pageMocks.retryPayment).toHaveBeenCalledWith('torrent-1'),
      )
      await waitFor(() => expect(pageMocks.refresh).toHaveBeenCalled())
    } finally {
      torrent.vtrFailedPaymentPeers = 0
      torrent.vtrLastPaymentError = null
      torrent.vtrNextPaymentRetryAt = 0
    }
  })

  it('accepts a .torrent file and sends it as base64', async () => {
    renderPage()
    fireEvent.click(screen.getByRole('button', { name: /Add Torrent/ }))
    const bytes = new Uint8Array([0x64, 0x65])
    const file = new File([bytes], 'sample.torrent', {
      type: 'application/x-bittorrent',
    })
    // jsdom's File does not implement Blob.arrayBuffer in this environment.
    Object.defineProperty(file, 'arrayBuffer', {
      value: async () => bytes.buffer,
    })
    fireEvent.change(screen.getByLabelText('Torrent file'), {
      target: { files: [file] },
    })
    fireEvent.click(screen.getByRole('button', { name: /Add & Start/ }))
    await waitFor(() =>
      expect(addTorrent).toHaveBeenCalledWith('ZGU=', 'file', ''),
    )
  })
})
