// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TestnetStatusCard from './TestnetStatusCard'
import type { NodeInfo } from '../hooks/useNode'

const backend = vi.hoisted(() => ({
  status: vi.fn(),
  claim: vi.fn(),
  resetNotice: vi.fn(),
  btcAddress: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  testnetFaucetStatus: backend.status,
  requestTestnetFaucet: backend.claim,
  testnetResetNotice: backend.resetNotice,
}))

vi.mock('../hooks/useBtc', () => ({
  fetchBtcAddress: backend.btcAddress,
}))

vi.mock('../hooks/useWallet', () => ({
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

const config = {
  chainEpoch: 'epoch-1',
  resetAt: '2026-12-15T00:00:00Z',
  seeds: [],
  faucetUrl: 'https://faucet.example/api/v1/testnet/faucet',
  btcPeer: '',
  btcFaucetUrl: '',
}

const btcFaucetUrl = 'https://faucet.example/api/v1/testnet/btc-faucet'
const vtrStatus = {
  enabled: true,
  drip_satoshis: 10_000_000_000,
  address_cooldown_secs: 21_600,
  ip_cooldown_secs: 86_400,
  global_limit: 200,
  global_remaining: 199,
}
const btcStatus = {
  enabled: true,
  drip_satoshis: 10_000_000,
  address_cooldown_secs: 21_600,
  ip_cooldown_secs: 86_400,
  global_limit: 200,
  global_remaining: 42,
}

const node: NodeInfo = {
  version: '2.0.0',
  network: 'vtorrent-regtest',
  blockHeight: 5,
  bestBlockHash: '',
  connections: 2,
  syncing: false,
  syncPercent: 100,
  mempoolSize: 0,
  uptimeSecs: 10,
}

describe('TestnetStatusCard', () => {
  const setupMocks = () => {
    vi.resetAllMocks()
    backend.resetNotice.mockResolvedValue(null)
    backend.btcAddress.mockResolvedValue('bcrt1qtestaddress')
    backend.status.mockImplementation(async (url: string) => {
      if (url.includes('btc-faucet')) return { ...btcStatus }
      return { ...vtrStatus }
    })
  }

  beforeEach(() => {
    setupMocks()
  })
  afterEach(cleanup)

  it('shows the public testnet, faucet drip, and reset date', async () => {
    render(
      <TestnetStatusCard
        network="testnet"
        config={config}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    expect(await screen.findByTestId('testnet-status-card')).toBeInTheDocument()
    expect(screen.getByText(/Public testnet/i)).toBeInTheDocument()
    expect(screen.getByText(/100 VTR/)).toBeInTheDocument()
    expect(screen.getByText(/2026-12-15/)).toBeInTheDocument()
    expect(screen.getByText(/height 5/i)).toBeInTheDocument()
    expect(backend.status).toHaveBeenCalledWith(config.faucetUrl)
  })

  it('claims the drip and surfaces a cooldown error', async () => {
    backend.claim.mockResolvedValue({
      address: 'VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k',
      amount_satoshis: 10_000_000_000,
      txid: 'abc123',
      block_height: 1,
      cooldown_secs: 21_600,
    })
    render(
      <TestnetStatusCard
        network="testnet"
        config={config}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    fireEvent.click(await screen.findByTestId('testnet-faucet-claim'))
    expect(backend.claim).toHaveBeenCalledWith(
      config.faucetUrl,
      'VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k',
    )
    expect(await screen.findByTestId('testnet-faucet-result')).toHaveTextContent('abc123')

    cleanup()
    backend.claim.mockRejectedValue(new Error('Faucet cooldown: wait 3600 more seconds'))
    render(
      <TestnetStatusCard
        network="testnet"
        config={config}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    fireEvent.click(await screen.findByTestId('testnet-faucet-claim'))
    expect(await screen.findByTestId('testnet-faucet-error')).toHaveTextContent('cooldown')
  })

  it('renders a structured faucet rejection instead of [object Object]', async () => {
    backend.claim.mockRejectedValue({
      message:
        'Testnet faucet rejected the request (429 Too Many Requests): IP cooldown',
    })
    render(
      <TestnetStatusCard
        network="testnet"
        config={config}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    fireEvent.click(await screen.findByTestId('testnet-faucet-claim'))
    const error = await screen.findByTestId('testnet-faucet-error')
    expect(error).toHaveTextContent('IP cooldown')
    expect(error).not.toHaveTextContent('[object Object]')
  })

  it('claims the drip to the PQ address when requested', async () => {
    backend.claim.mockResolvedValue({
      address: 'Qpq',
      amount_satoshis: 10_000_000_000,
      txid: 'def456',
      block_height: 1,
      cooldown_secs: 21_600,
    })
    render(
      <TestnetStatusCard
        network="testnet"
        config={config}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
        defaultPqAddress="QpqAddressForTest"
      />,
    )
    fireEvent.click(await screen.findByTestId('testnet-faucet-claim-pq'))
    expect(backend.claim).toHaveBeenCalledWith(config.faucetUrl, 'QpqAddressForTest')
    expect(await screen.findByTestId('testnet-faucet-result')).toHaveTextContent('def456')
  })

  it('hides the PQ claim when the wallet has no PQ address', async () => {
    render(
      <TestnetStatusCard
        network="testnet"
        config={config}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    expect(screen.getByTestId('testnet-faucet-claim')).toBeInTheDocument()
    expect(screen.queryByTestId('testnet-faucet-claim-pq')).not.toBeInTheDocument()
  })

  it('is hidden on mainnet', () => {
    render(
      <TestnetStatusCard network="mainnet" config={config} node={node} defaultAddress="V1" />,
    )
    expect(screen.queryByTestId('testnet-status-card')).not.toBeInTheDocument()
    expect(screen.queryByTestId('testnet-faucet-claim')).not.toBeInTheDocument()
    expect(screen.queryByTestId('testnet-faucet-claim-pq')).not.toBeInTheDocument()
  })
  it('reports an unconfigured faucet instead of checking forever', () => {
    render(
      <TestnetStatusCard
        network="testnet"
        config={{ ...config, faucetUrl: '' }}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    expect(screen.getByText('Faucet: not configured')).toBeInTheDocument()
    expect(screen.queryByText(/checking/i)).not.toBeInTheDocument()
    expect(screen.getByTestId('testnet-faucet-claim')).toBeDisabled()
  })

  it('shows the last chain reset notice', async () => {
    backend.resetNotice.mockResolvedValue({
      archived_at: 1_796_000_000,
      backup: '/data/testnet-backup-1796000000',
      epoch: '2026-12-08',
    })
    render(
      <TestnetStatusCard
        network="testnet"
        config={config}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    expect(await screen.findByTestId('testnet-reset-notice')).toHaveTextContent(
      'testnet-backup-1796000000',
    )
  })

  it('shows BTC faucet status and claims to the BTC address', async () => {
    const btcConfig = { ...config, btcFaucetUrl }
    backend.claim.mockResolvedValue({
      address: 'bcrt1qtestaddress',
      amount_satoshis: 10_000_000,
      txid: 'btctxid123',
      block_height: 7,
      cooldown_secs: 21_600,
    })
    render(
      <TestnetStatusCard
        network="testnet"
        config={btcConfig}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    expect(
      await screen.findByText(/BTC faucet: 0\.1 BTC per claim · 42 claims left today/),
    ).toBeInTheDocument()
    expect(backend.status).toHaveBeenCalledWith(btcFaucetUrl)
    expect(backend.btcAddress).toHaveBeenCalledTimes(1)
    const claimButton = screen.getByTestId('testnet-btc-faucet-claim')
    await vi.waitFor(() => expect(claimButton).toBeEnabled())
    fireEvent.click(claimButton)
    expect(backend.claim).toHaveBeenCalledTimes(1)
    expect(backend.claim).toHaveBeenCalledWith(btcFaucetUrl, 'bcrt1qtestaddress')
    const result = await screen.findByTestId('testnet-btc-faucet-result')
    expect(result).toHaveTextContent('Claimed 0.1 BTC · txid btctxid123 · block 7')
  })

  it('shows BTC faucet disabled and unavailable states', async () => {
    backend.btcAddress.mockRejectedValue(new Error('BTC wallet locked'))
    render(
      <TestnetStatusCard
        network="testnet"
        config={{ ...config, btcFaucetUrl }}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    expect(await screen.findByText(/BTC wallet not ready/)).toBeInTheDocument()
    expect(screen.getByTestId('testnet-btc-faucet-claim')).toBeDisabled()

    cleanup()
    setupMocks()
    render(
      <TestnetStatusCard
        network="testnet"
        config={config}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    expect(screen.getByText(/BTC faucet: not configured/)).toBeInTheDocument()
    expect(screen.getByTestId('testnet-btc-faucet-claim')).toBeDisabled()
    expect(backend.btcAddress).not.toHaveBeenCalled()
    expect(backend.status).not.toHaveBeenCalledWith(btcFaucetUrl)
    expect(backend.claim).not.toHaveBeenCalled()
  })

  it('renders BTC faucet claim errors inline and hides BTC controls on mainnet', async () => {
    backend.claim.mockRejectedValue({
      message: 'BTC faucet cooldown: wait 3600 more seconds',
    })
    render(
      <TestnetStatusCard
        network="testnet"
        config={{ ...config, btcFaucetUrl }}
        node={node}
        defaultAddress="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
      />,
    )
    const claimButton = await screen.findByTestId('testnet-btc-faucet-claim')
    await vi.waitFor(() => expect(claimButton).toBeEnabled())
    fireEvent.click(claimButton)
    const error = await screen.findByTestId('testnet-btc-faucet-error')
    expect(error).toHaveTextContent('BTC faucet cooldown: wait 3600 more seconds')
    expect(error).not.toHaveTextContent('[object Object]')

    cleanup()
    setupMocks()
    render(
      <TestnetStatusCard
        network="mainnet"
        config={{ ...config, btcFaucetUrl }}
        node={node}
        defaultAddress="V1"
      />,
    )
    expect(screen.queryByTestId('testnet-status-card')).not.toBeInTheDocument()
    expect(screen.queryByTestId('testnet-faucet-claim')).not.toBeInTheDocument()
    expect(screen.queryByTestId('testnet-btc-faucet-claim')).not.toBeInTheDocument()
    expect(backend.btcAddress).not.toHaveBeenCalled()
    expect(backend.status).not.toHaveBeenCalled()
  })

})
