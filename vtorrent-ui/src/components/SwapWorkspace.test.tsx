// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import SwapWorkspace from './SwapWorkspace'
import type { DexOrder, SwapChainStatus } from '../hooks/useNode'

const backend = vi.hoisted(() => ({
  match: vi.fn(),
  importMatch: vi.fn(),
  importBtcFunding: vi.fn(),
  fundBtc: vi.fn(),
  claimVtr: vi.fn(),
  claimBtc: vi.fn(),
  refund: vi.fn(),
  reconcile: vi.fn(),
  status: vi.fn(),
  deadlines: vi.fn(),
}))

vi.mock('../hooks/useWallet', () => ({
  useWallet: () => ({ defaultAddress: 'VMe', defaultPqAddress: 'QMe' }),
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

vi.mock('../hooks/useBtc', () => ({
  useBtcAddress: () => ({
    address: 'bcrt1qtest',
    generate: vi.fn(),
    loading: false,
    error: null,
  }),
}))

vi.mock('../hooks/useNode', () => ({
  matchDexOrder: backend.match,
  importSwapMatch: backend.importMatch,
  importSwapBtcFunding: backend.importBtcFunding,
  btcFund: backend.fundBtc,
  vtrClaim: backend.claimVtr,
  btcClaim: backend.claimBtc,
  swapRefund: backend.refund,
  reconcileBtcSwap: backend.reconcile,
  getSwapStatus: backend.status,
  getSwapDeadlines: backend.deadlines,
}))

const order: DexOrder = {
  id: 'order-1',
  makerAddress: 'VOther',
  offerAmountSatoshis: 100_000_000,
  offerAsset: 'VTR',
  requestAmountSatoshis: 1_000_000,
  requestAsset: 'BTC',
  rate: 0.01,
  status: 'matched',
  createdAt: 1,
  expiresAt: 9_999_999_999,
}

const fundedVtr: SwapChainStatus = {
  orderId: 'order-1',
  btcReconciled: false,
  btc: null,
  vtr: {
    tipHash: '',
    tipHeight: 1,
    state: 'funded',
    funding: { txid: 'vtr-fund', blockHash: '', height: 1, confirmations: 1 },
    spend: null,
    pendingSpendTxid: null,
    reorgCount: 0,
  },
}

const fundedBoth: SwapChainStatus = {
  ...fundedVtr,
  btc: {
    network: 'regtest',
    observedAt: 1,
    tipHash: '',
    tipHeight: 1,
    scanStart: 0,
    state: 'funded',
    funding: { txid: 'btc-fund', blockHash: '', height: 1, confirmations: 1 },
    spend: null,
    reorgCount: 0,
  },
}

describe('swap workspace', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    backend.status.mockResolvedValue(fundedVtr)
    backend.deadlines.mockResolvedValue([{
      orderId: 'order-1',
      status: 'BtcFunding',
      btcExpiry: 9_999_999_999,
      secondsRemaining: 3600,
      atRisk: true,
    }])
    backend.match.mockResolvedValue({})
    backend.fundBtc.mockResolvedValue({})
    backend.claimVtr.mockResolvedValue({})
    backend.importBtcFunding.mockResolvedValue({})
  })
  afterEach(cleanup)

  it('matches an open order from the guided workspace', async () => {
    render(<SwapWorkspace orders={[{ ...order, status: 'open' }]} onRefresh={vi.fn()} />)
    expect(await screen.findByText('Match this order')).toBeInTheDocument()
    fireEvent.change(screen.getByPlaceholderText('Wallet passphrase'), {
      target: { value: 'password' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Match order' }))
    await waitFor(() => expect(backend.match).toHaveBeenCalledWith({
      orderId: 'order-1',
      takerAddress: 'VMe',
      takerPqAddress: 'QMe',
      passphrase: 'password',
    }))
  })

  it('guides the taker to fund BTC with their refund address', async () => {
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    expect(await screen.findByText('Fund the BTC side')).toBeInTheDocument()
    expect(screen.getByDisplayValue('bcrt1qtest')).toBeInTheDocument()
    fireEvent.change(screen.getByPlaceholderText('Wallet passphrase'), { target: { value: 'test-pass' } })
    fireEvent.click(screen.getByRole('button', { name: 'Fund BTC' }))
    await waitFor(() => expect(backend.fundBtc).toHaveBeenCalledWith({
      orderId: 'order-1',
      btcRefundAddress: 'bcrt1qtest',
      passphrase: 'test-pass',
    }))
  })

  it('guides the taker to claim VTR after both sides are funded', async () => {
    backend.status.mockResolvedValue(fundedBoth)
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    expect(await screen.findByRole('button', { name: 'Claim VTR' })).toBeInTheDocument()
    fireEvent.change(screen.getByPlaceholderText('Swap secret (preimage, 64 hex chars)'), {
      target: { value: 'ab'.repeat(32) },
    })
    fireEvent.change(screen.getByPlaceholderText('Wallet passphrase'), {
      target: { value: 'password' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Claim VTR' }))
    await waitFor(() => expect(backend.claimVtr).toHaveBeenCalledWith({
      orderId: 'order-1',
      preimage: 'ab'.repeat(32),
      passphrase: 'password',
    }))
  })
  it('imports a maker match response for a separate taker', async () => {
    backend.importMatch.mockResolvedValue({
      orderId: 'order-9',
      makerAddress: 'VOther',
      vtrAmount: 100_000_000,
      targetAsset: 'BTC',
      targetAmount: 1_000_000,
      hashLock: 'ab'.repeat(32),
      expiry: 9_999_999_999,
      fundingTxid: 'cd'.repeat(32),
      makerBtcAddress: 'bcrt1qmaker',
    })
    render(<SwapWorkspace orders={[]} onRefresh={vi.fn()} />)
    fireEvent.click(screen.getByText('Import a match from another node'))
    fireEvent.change(screen.getByPlaceholderText(/Paste the maker/), {
      target: {
        value: JSON.stringify({
          orderId: 'order-9',
          makerAddress: 'VOther',
          makerPqAddress: 'QOther',
          vtrAmount: 100_000_000,
          targetAsset: 'BTC',
          targetAmount: 1_000_000,
          hashLock: 'ab'.repeat(32),
          expiry: 9_999_999_999,
          fundingTxid: 'cd'.repeat(32),
          makerBtcAddress: 'bcrt1qmaker',
        }),
      },
    })
    fireEvent.change(screen.getByPlaceholderText('Import wallet passphrase'), {
      target: { value: 'secret-pass' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Import match' }))
    await waitFor(() => expect(backend.importMatch).toHaveBeenCalledTimes(1))
    expect(backend.importMatch.mock.calls[0][0]).toMatchObject({
      orderId: 'order-9',
      takerAddress: 'VMe',
      makerPqAddress: 'QOther',
      takerPqAddress: 'QMe',
      makerBtcAddress: 'bcrt1qmaker',
    })
  })

  it('shows copyable BTC funding details for a separate maker', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText },
      configurable: true,
    })
    const btcFunding = {
      txid: 'bt'.repeat(32),
      refundAddress: 'bcrt1qtest',
      amountSatoshis: 50_000,
      expiry: 1_800_151_200,
    }
    backend.status.mockResolvedValue({ ...fundedVtr, btcFunding })
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    const details = await screen.findByTestId('btc-funding-details')
    expect(details).toHaveTextContent('"btc_funding_txid": "btbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbtbt"')
    expect(details).toHaveTextContent('"btc_refund_address": "bcrt1qtest"')
    expect(details).toHaveTextContent('"btc_expiry": 1800151200')
    fireEvent.click(screen.getByRole('button', { name: 'Copy BTC funding details' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(expect.stringContaining('"order_id": "order-1"')))
    expect(await screen.findByRole('button', { name: 'Copied' })).toBeInTheDocument()
  })

  it('imports taker BTC funding details on the maker and transitions to Claim BTC', async () => {
    const makerOrder = { ...order, makerAddress: 'VMe' }
    const btcFunding = {
      txid: 'bb'.repeat(32),
      refundAddress: 'bcrt1qrefund',
      amountSatoshis: 50_000,
      expiry: 1_800_151_200,
    }
    backend.status
      .mockResolvedValueOnce(fundedVtr)
      .mockResolvedValue({ ...fundedVtr, btcFunding })
    const onRefresh = vi.fn()
    render(<SwapWorkspace orders={[makerOrder]} onRefresh={onRefresh} />)
    expect(await screen.findByText('Waiting for BTC funding')).toBeInTheDocument()
    fireEvent.change(screen.getByPlaceholderText("Paste the taker's BTC funding JSON"), {
      target: {
        value: JSON.stringify({
          order_id: 'order-1',
          btc_funding_txid: btcFunding.txid,
          btc_refund_address: btcFunding.refundAddress,
          btc_expiry: btcFunding.expiry,
        }),
      },
    })
    fireEvent.change(screen.getByPlaceholderText('Maker wallet passphrase'), {
      target: { value: 'maker-pass' },
    })
    fireEvent.click(screen.getByTestId('import-btc-funding'))
    await waitFor(() => expect(backend.importBtcFunding).toHaveBeenCalledWith({
      orderId: 'order-1',
      btcFundingTxid: btcFunding.txid,
      btcRefundAddress: btcFunding.refundAddress,
      btcExpiry: btcFunding.expiry,
      passphrase: 'maker-pass',
      otpCode: undefined,
    }))
    expect(await screen.findByRole('button', { name: 'Claim BTC' })).toBeInTheDocument()
    expect(onRefresh).toHaveBeenCalled()
  })

  it('shows inline validation and backend errors for BTC funding import', async () => {
    const makerOrder = { ...order, makerAddress: 'VMe' }
    render(<SwapWorkspace orders={[makerOrder]} onRefresh={vi.fn()} />)
    expect(await screen.findByText('Waiting for BTC funding')).toBeInTheDocument()
    fireEvent.change(screen.getByPlaceholderText("Paste the taker's BTC funding JSON"), {
      target: { value: '{"order_id":"wrong-order","btc_funding_txid":"aa","btc_refund_address":"bcrt1qrefund","btc_expiry":1800151200}' },
    })
    fireEvent.change(screen.getByPlaceholderText('Maker wallet passphrase'), {
      target: { value: 'maker-pass' },
    })
    fireEvent.click(screen.getByTestId('import-btc-funding'))
    expect(await screen.findByText('BTC funding order id does not match the selected order')).toBeInTheDocument()
    expect(backend.importBtcFunding).not.toHaveBeenCalled()

    backend.importBtcFunding.mockRejectedValueOnce(new Error('BTC funding details conflict with recorded swap terms'))
    fireEvent.change(screen.getByPlaceholderText("Paste the taker's BTC funding JSON"), {
      target: {
        value: JSON.stringify({
          order_id: 'order-1',
          btc_funding_txid: 'cc'.repeat(32),
          btc_refund_address: 'bcrt1qrefund',
          btc_expiry: 1_800_151_200,
        }),
      },
    })
    fireEvent.click(screen.getByTestId('import-btc-funding'))
    expect(await screen.findByText('BTC funding details conflict with recorded swap terms')).toBeInTheDocument()
  })

})
