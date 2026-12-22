// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TorrentSettingsPanel, { PortMappingNotice, SettlementNotice } from './TorrentSettingsPanel'

const backend = vi.hoisted(() => ({
  set: vi.fn(),
}))

const settings = {
  data: {
    downloadDir: '/tmp/downloads',
    downloadLimitBytesPerSec: 0,
    uploadLimitBytesPerSec: 0,
    seedRatioTarget: 0,
    incentiveBudgetSats: 1_000_000_000,
    incentivePaymentCapSats: 100_000_000,
    portMappingEnabled: true,
    seeding: false,
    seededTorrents: 0,
    vtrMinHoldingSats: 0,
    vtrMinHoldingAgeSecs: 0,
    torrentEncryption: 'prefer' as const,
  },
  loading: false,
  error: null,
  refresh: vi.fn(),
}

vi.mock('../hooks/useNode', () => ({
  setTorrentSettings: backend.set,
  setTorrentSeeding: vi.fn(),
}))

describe('torrent settings panel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    backend.set.mockImplementation(async settings => settings)
  })
  afterEach(() => {
    cleanup()
    vi.unstubAllGlobals()
  })

  it('saves the directory, limits, and seed ratio', async () => {
    vi.stubGlobal('__TAURI_INTERNALS__', {})
    render(<TorrentSettingsPanel {...settings} />)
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
      portMappingEnabled: true,
    }))
    expect(await screen.findByText(/Settlement limits apply on the next node start/)).toBeInTheDocument()
  })

  it('saves the peer encryption mode', async () => {
    render(<TorrentSettingsPanel {...settings} />)
    fireEvent.click(screen.getByTestId('torrent-encryption'))
    fireEvent.click(screen.getByRole('option', { name: 'Require (refuse plaintext)' }))
    fireEvent.click(screen.getByTestId('torrent-settings-save'))

    await waitFor(() => expect(backend.set).toHaveBeenCalledWith(
      expect.objectContaining({ torrentEncryption: 'require' }),
    ))
  })

  it('withdraws the previous startup limits if the daemon stops answering', () => {
    const data = { ...settings.data, incentivePaymentsEnabled: true }
    const { rerender } = render(<TorrentSettingsPanel {...settings} data={data} />)
    expect(screen.getByText(/Settlement budget: 10 VTR/)).toBeInTheDocument()
    rerender(<TorrentSettingsPanel {...settings} data={data} error="Daemon unavailable" />)
    expect(screen.queryByText(/Settlement budget: 10 VTR/)).toBeNull()
    expect(screen.getByText(/settlement limits unavailable/i)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Save torrent settings' })).toBeDisabled()
  })

  it('saves the automatic port-mapping preference', async () => {
    vi.stubGlobal('__TAURI_INTERNALS__', {})
    render(<TorrentSettingsPanel {...settings} />)
    fireEvent.click(screen.getByRole('checkbox', { name: 'Map my port automatically (UPnP)' }))
    fireEvent.click(screen.getByTestId('torrent-settings-save'))
    await waitFor(() =>
      expect(backend.set).toHaveBeenCalledWith(
        expect.objectContaining({ portMappingEnabled: false }),
      ),
    )
  })

  it('shows the active port mapping endpoint', () => {
    render(
      <PortMappingNotice
        mapping={{
          enabled: true,
          mapped: true,
          internalPort: 22630,
          externalPort: 32022,
          externalAddress: '203.0.113.5',
          error: null,
        }}
      />,
    )
    expect(screen.getByTestId('port-mapping')).toHaveTextContent(
      'Port mapping active at 203.0.113.5:32022.',
    )
  })

  it('shows the port mapping failure when no gateway responds', () => {
    render(
      <PortMappingNotice
        mapping={{
          enabled: true,
          mapped: false,
          internalPort: 22630,
          externalPort: 22630,
          externalAddress: null,
          error: 'no UPnP gateway responded',
        }}
      />,
    )
    expect(screen.getByTestId('port-mapping')).toHaveTextContent(
      'no UPnP gateway responded',
    )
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
    vi.stubGlobal('__TAURI_INTERNALS__', {})
    render(<TorrentSettingsPanel {...settings} />)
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
