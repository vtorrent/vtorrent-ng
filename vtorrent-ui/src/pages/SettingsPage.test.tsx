// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import SettingsPage from './SettingsPage'
import type { AppInfo, NodeInfo } from '../hooks/useNode'

const backend = vi.hoisted(() => ({
  setPeer: vi.fn(),
  diagnostics: vi.fn(),
  restart: vi.fn(),
  keys: [] as Array<Record<string, unknown>>,
  addWatch: vi.fn(),
  removeWatch: vi.fn(),
  scanHd: vi.fn(),
  getHdStatus: vi.fn(),
  enableHd: vi.fn(),
  restoreHd: vi.fn(),
  generateHd: vi.fn(),
  exportHdXpub: vi.fn(),
  stopNode: vi.fn(),
  startNode: vi.fn(),
  hdStatus: { enabled: false, receiveNext: 0, changeNext: 0 },
  watchXpubs: [] as Array<{
    xpub: string
    label?: string
    receiveNext: number
    changeNext: number
    createdAt: number
  }>,
  getWatchXpubs: vi.fn(),
  addWatchXpub: vi.fn(),
  removeWatchXpub: vi.fn(),
  scanWatchXpub: vi.fn(),
  generateWatchXpub: vi.fn(),
}))

const node: NodeInfo = {
  version: '2.0.0',
  network: 'vtorrent-regtest',
  blockHeight: 42,
  bestBlockHash: '00',
  connections: 2,
  syncing: false,
  syncPercent: 100,
  mempoolSize: 1,
  uptimeSecs: 3600,
}

const appInfo: AppInfo = {
  version: '2.0.0',
  network: 'vtorrent-regtest',
  appDataDir: '/home/user/.local/share/io.vtorrent.client',
  nodeDataDir: '/home/user/.vtorrent/testnet',
  btcNetwork: 'Regtest',
  btcPeer: '127.0.0.1:18448',
  walletAddress: 'VTestWalletAddress',
}

vi.mock('../hooks/useWallet', () => ({
  useWallet: () => ({
    repairBtcState: vi.fn(),
    keys: backend.keys,
    addWatchOnlyAddress: backend.addWatch,
    removeWatchOnlyAddress: backend.removeWatch,
    scanHdWallet: backend.scanHd,
    getHdStatus: backend.getHdStatus,
    enableHdWallet: backend.enableHd,
    restoreHdWallet: backend.restoreHd,
    generateHdAddress: backend.generateHd,
    exportHdXpub: backend.exportHdXpub,
    stopNode: backend.stopNode,
    startNode: backend.startNode,
    getWatchOnlyXpubs: backend.getWatchXpubs,
    addWatchOnlyXpub: backend.addWatchXpub,
    removeWatchOnlyXpub: backend.removeWatchXpub,
    scanWatchOnlyXpub: backend.scanWatchXpub,
    generateWatchOnlyXpubAddress: backend.generateWatchXpub,
  }),
}))

vi.mock('../hooks/useNode', () => ({
  useNodeInfo: () => ({ data: node, loading: false, error: null }),
  useAppInfo: () => ({
    data: appInfo,
    loading: false,
    error: null,
    refresh: vi.fn(),
  }),
  getDiagnostics: backend.diagnostics,
  setBtcPeer: backend.setPeer,
  restartApp: backend.restart,
  listNames: vi.fn().mockResolvedValue([]),
  resolveName: vi.fn(),
  registerName: vi.fn(),
  updateName: vi.fn(),
}))

vi.mock('../api', async importOriginal => ({
  ...await importOriginal<typeof import('../api')>(),
  isTauri: () => true,
}))

describe('settings page', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    backend.keys = []
    backend.hdStatus = { enabled: false, receiveNext: 0, changeNext: 0 }
    backend.watchXpubs = []
    backend.setPeer.mockResolvedValue(undefined)
    backend.diagnostics.mockResolvedValue('{"network":"vtorrent-regtest"}')
    backend.restart.mockResolvedValue(undefined)
    backend.addWatch.mockResolvedValue(undefined)
    backend.removeWatch.mockResolvedValue(undefined)
    backend.scanHd.mockResolvedValue({
      receiveUsed: [0, 4],
      changeUsed: [1],
      receiveNext: 5,
      changeNext: 2,
    })
    backend.getHdStatus.mockImplementation(async () => backend.hdStatus)
    backend.enableHd.mockResolvedValue({
      mnemonic: 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about',
      address: 'VHdReceive0',
    })
    backend.restoreHd.mockImplementation(async () => {
      backend.hdStatus = { enabled: true, receiveNext: 0, changeNext: 0 }
      return backend.hdStatus
    })
    backend.generateHd.mockResolvedValue('VHdNext')
    backend.exportHdXpub.mockResolvedValue(
      'xpub6CtjAbob73tijYg9GjXukXKoUeF4ciuS1Adr7YucbJGKJUrGr3EjaZTrMfnRRBjGQ2DzaLpURxWuSf3YWhNoWPEHvwtewFfDdYDvazkSBpf'
    )
    backend.stopNode.mockResolvedValue(undefined)
    backend.startNode.mockResolvedValue(undefined)
    backend.getWatchXpubs.mockImplementation(async () => backend.watchXpubs)
    backend.addWatchXpub.mockImplementation(
      async (xpub: string, label?: string) => {
        const account = {
          xpub,
          label,
          receiveNext: 0,
          changeNext: 0,
          createdAt: 1,
        }
        backend.watchXpubs = [
          ...backend.watchXpubs.filter(entry => entry.xpub !== xpub),
          account,
        ]
        return account
      }
    )
    backend.removeWatchXpub.mockImplementation(async (xpub: string) => {
      const before = backend.watchXpubs.length
      backend.watchXpubs = backend.watchXpubs.filter(entry => entry.xpub !== xpub)
      return backend.watchXpubs.length !== before
    })
    backend.scanWatchXpub.mockImplementation(async (xpub: string) => {
      backend.watchXpubs = backend.watchXpubs.map(entry =>
        entry.xpub === xpub
          ? { ...entry, receiveNext: 6, changeNext: 2 }
          : entry
      )
      return {
        receiveUsed: [0, 5],
        changeUsed: [1],
        receiveNext: 6,
        changeNext: 2,
      }
    })
    backend.generateWatchXpub.mockResolvedValue('VWatchedNext')
  })
  afterEach(cleanup)

  it('shows node paths and saves the BTC peer', async () => {
    render(<SettingsPage />)
    expect(screen.getByText('/home/user/.local/share/io.vtorrent.client')).toBeInTheDocument()
    expect(screen.getByText('/home/user/.vtorrent/testnet')).toBeInTheDocument()
    expect(screen.getByDisplayValue('127.0.0.1:18448')).toBeInTheDocument()

    fireEvent.change(screen.getByPlaceholderText('127.0.0.1:18448'), {
      target: { value: '127.0.0.1:18449' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(backend.setPeer).toHaveBeenCalledWith('127.0.0.1:18449'))
  })

  it('previews redacted diagnostics', async () => {
    render(<SettingsPage />)
    fireEvent.click(screen.getByRole('button', { name: 'Preview diagnostics' }))
    expect(await screen.findByText('{"network":"vtorrent-regtest"}')).toBeInTheDocument()
    expect(backend.diagnostics).toHaveBeenCalled()
  })

  it('adds and removes watch-only addresses', async () => {
    backend.keys = [
      {
        address: 'VWatchAddress',
        label: 'Treasury',
        balance: 100_000_000,
        isLegacyImport: false,
        isPq: false,
        watchOnly: true,
      },
    ]
    render(<SettingsPage />)
    expect(screen.getByText('VWatchAddress')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Remove' }))
    await waitFor(() => expect(backend.removeWatch).toHaveBeenCalledWith('VWatchAddress'))

    fireEvent.change(screen.getByLabelText('Watch-only address'), {
      target: { value: 'VNewWatch' },
    })
    fireEvent.change(screen.getByLabelText('Watch-only label'), {
      target: { value: 'Cold storage' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Add watch-only' }))
    await waitFor(() =>
      expect(backend.addWatch).toHaveBeenCalledWith('VNewWatch', 'Cold storage')
    )
  })

  it('reports HD scan results', async () => {
    backend.hdStatus = { enabled: true, receiveNext: 5, changeNext: 2 }
    render(<SettingsPage />)
    expect(await screen.findByText(/Next receive index 5/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Scan HD addresses' }))
    expect(
      await screen.findByText(/found 2 receive and 1 change address/)
    ).toBeInTheDocument()
    expect(backend.scanHd).toHaveBeenCalled()
  })

  it('enables HD after stopping the node and displays the backup phrase', async () => {
    backend.enableHd.mockImplementation(async () => {
      backend.hdStatus = { enabled: true, receiveNext: 1, changeNext: 0 }
      return {
        mnemonic: 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about',
        address: 'VHdReceive0',
      }
    })
    render(<SettingsPage />)
    fireEvent.click(screen.getByRole('button', { name: 'Enable HD wallet' }))
    expect(
      await screen.findByDisplayValue(
        'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about'
      )
    ).toBeInTheDocument()
    expect(backend.stopNode).toHaveBeenCalled()
    expect(backend.enableHd).toHaveBeenCalled()
    expect(backend.startNode).toHaveBeenCalledWith({
      network: 'mainnet',
      seeds: [],
      btcPeer: '127.0.0.1:18448',
    })
    expect(await screen.findByText(/HD account enabled/)).toBeInTheDocument()
  })

  it('restores an HD phrase, restarts the node, and scans', async () => {
    render(<SettingsPage />)
    const phrase =
      'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about'
    fireEvent.change(screen.getByLabelText('HD recovery phrase'), {
      target: { value: phrase },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Restore HD wallet' }))
    await waitFor(() => expect(backend.restoreHd).toHaveBeenCalledWith(phrase))
    expect(backend.stopNode).toHaveBeenCalled()
    expect(backend.startNode).toHaveBeenCalled()
    await waitFor(() => expect(backend.scanHd).toHaveBeenCalled())
    expect(
      await screen.findByText(/restored.*found 2 receive and 1 change/i)
    ).toBeInTheDocument()
  })

  it('generates next HD receive and change addresses', async () => {
    backend.hdStatus = { enabled: true, receiveNext: 1, changeNext: 0 }
    render(<SettingsPage />)
    expect(await screen.findByText(/Next receive index 1/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'New receive address' }))
    await waitFor(() => expect(backend.generateHd).toHaveBeenCalledWith(false))
    fireEvent.click(screen.getByRole('button', { name: 'New change address' }))
    await waitFor(() => expect(backend.generateHd).toHaveBeenCalledWith(true))
  })

  it('exports the HD account xpub', async () => {
    backend.hdStatus = { enabled: true, receiveNext: 1, changeNext: 0 }
    render(<SettingsPage />)
    expect(await screen.findByText(/HD account enabled/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Export account xpub' }))
    expect(
      await screen.findByDisplayValue(
        'xpub6CtjAbob73tijYg9GjXukXKoUeF4ciuS1Adr7YucbJGKJUrGr3EjaZTrMfnRRBjGQ2DzaLpURxWuSf3YWhNoWPEHvwtewFfDdYDvazkSBpf'
      )
    ).toBeInTheDocument()
    expect(backend.exportHdXpub).toHaveBeenCalled()
  })

  it('imports, scans, generates, and removes a watch-only xpub', async () => {
    const xpub =
      'xpub6CtjAbob73tijYg9GjXukXKoUeF4ciuS1Adr7YucbJGKJUrGr3EjaZTrMfnRRBjGQ2DzaLpURxWuSf3YWhNoWPEHvwtewFfDdYDvazkSBpf'
    render(<SettingsPage />)
    fireEvent.change(screen.getByLabelText('Watch-only xpub'), {
      target: { value: xpub },
    })
    fireEvent.change(screen.getByLabelText('Watch-only xpub label'), {
      target: { value: 'Treasury' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Add xpub' }))
    await waitFor(() => expect(backend.addWatchXpub).toHaveBeenCalledWith(xpub, 'Treasury'))
    await waitFor(() => expect(backend.scanWatchXpub).toHaveBeenCalledWith(xpub))
    expect(
      await screen.findByText(/found 2 receive and 1 change address/)
    ).toBeInTheDocument()
    expect(await screen.findByText(/Next receive index 6/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'New watched receive' }))
    await waitFor(() => expect(backend.generateWatchXpub).toHaveBeenCalledWith(xpub, false))
    fireEvent.click(screen.getByRole('button', { name: 'New watched change' }))
    await waitFor(() => expect(backend.generateWatchXpub).toHaveBeenCalledWith(xpub, true))
    fireEvent.click(screen.getByRole('button', { name: 'Scan xpub' }))
    await waitFor(() => expect(backend.scanWatchXpub).toHaveBeenCalledTimes(2))
    fireEvent.click(screen.getByRole('button', { name: 'Remove xpub' }))
    await waitFor(() => expect(backend.removeWatchXpub).toHaveBeenCalledWith(xpub))
  })
})
