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
}))

vi.mock('../hooks/useNode', () => ({
  testnetFaucetStatus: backend.status,
  requestTestnetFaucet: backend.claim,
  testnetResetNotice: backend.resetNotice,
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
  beforeEach(() => {
    vi.resetAllMocks()
    backend.resetNotice.mockResolvedValue(null)
    backend.status.mockResolvedValue({
      enabled: true,
      drip_satoshis: 10_000_000_000,
      address_cooldown_secs: 21_600,
      ip_cooldown_secs: 86_400,
      global_limit: 200,
      global_remaining: 199,
    })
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
    expect(screen.getByText(/not configured/i)).toBeInTheDocument()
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

})
