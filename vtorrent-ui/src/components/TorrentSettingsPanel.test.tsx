// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TorrentSettingsPanel, { SettlementNotice } from './TorrentSettingsPanel'

const backend = vi.hoisted(() => ({
  set: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  useTorrentSettings: () => ({
    data: {
      downloadDir: '/tmp/downloads',
      downloadLimitBytesPerSec: 0,
      uploadLimitBytesPerSec: 0,
      seedRatioTarget: 0,
      incentiveBudgetSats: 1_000_000_000,
      incentivePaymentCapSats: 100_000_000,
      seeding: false,
      seededTorrents: 0,
      vtrMinHoldingSats: 0,
      vtrMinHoldingAgeSecs: 0,
      torrentEncryption: 'prefer',
    },
    loading: false,
    error: null,
    refresh: vi.fn(),
  }),
  setTorrentSettings: backend.set,
  setTorrentSeeding: vi.fn(),
}))

describe('torrent settings panel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    backend.set.mockImplementation(async settings => settings)
  })
  afterEach(cleanup)

  it('saves the directory, limits, and seed ratio', async () => {
    render(<TorrentSettingsPanel />)
    fireEvent.change(screen.getByTestId('torrent-download-dir'), {
      target: { value: '/tmp/torrents' },
    })
    fireEvent.change(screen.getByTestId('torrent-download-limit'), {
      target: { value: '100' },
    })
    fireEvent.change(screen.getByTestId('torrent-upload-limit'), {
      target: { value: '50' },
    })
    fireEvent.change(screen.getByTestId('torrent-seed-ratio'), {
      target: { value: '1.5' },
    })
    fireEvent.change(screen.getByTestId('torrent-incentive-budget'), {
      target: { value: '25' },
    })
    fireEvent.change(screen.getByTestId('torrent-incentive-cap'), {
      target: { value: '2' },
    })
    fireEvent.click(screen.getByTestId('torrent-settings-save'))

    await waitFor(() => expect(backend.set).toHaveBeenCalledWith({
      downloadDir: '/tmp/torrents',
      downloadLimitBytesPerSec: 102400,
      uploadLimitBytesPerSec: 51200,
      seedRatioTarget: 1.5,
      incentiveBudgetSats: 2_500_000_000,
      incentivePaymentCapSats: 200_000_000,
      torrentEncryption: 'prefer',
    }))
    expect(await screen.findByText(/Settlement limits apply on the next node start/)).toBeInTheDocument()
  })

  it('saves the peer encryption mode', async () => {
    render(<TorrentSettingsPanel />)
    fireEvent.change(screen.getByTestId('torrent-encryption'), {
      target: { value: 'require' },
    })
    fireEvent.click(screen.getByTestId('torrent-settings-save'))

    await waitFor(() => expect(backend.set).toHaveBeenCalledWith(
      expect.objectContaining({ torrentEncryption: 'require' }),
    ))
  })

  it('shows a settlement failure with the failed count and retry time', () => {
    render(
      <SettlementNotice
        error="insufficient funds"
        failedDebts={2}
        nextAttemptAt={1_700_000_000}
      />,
    )
    expect(screen.getByTestId('settlement-failure')).toHaveTextContent(
      '2 incentive payments need attention',
    )
    expect(screen.getByText('insufficient funds')).toBeInTheDocument()
    expect(screen.getByText(/Next retry around/)).toBeInTheDocument()
  })

  it('rejects a settlement cap above the budget without invoking the backend', async () => {
    render(<TorrentSettingsPanel />)
    fireEvent.change(screen.getByTestId('torrent-incentive-budget'), {
      target: { value: '1' },
    })
    fireEvent.change(screen.getByTestId('torrent-incentive-cap'), {
      target: { value: '2' },
    })
    fireEvent.click(screen.getByTestId('torrent-settings-save'))

    expect(await screen.findByText(/must be at least the per-payment cap/)).toBeInTheDocument()
    expect(backend.set).not.toHaveBeenCalled()
  })
})
