// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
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
    funding: { txid: 'vtr-fund', blockHash: '', height: 1, confirmations: 6 },
    spend: null,
    pendingSpendTxid: null,
    reorgCount: 0,
  },
}

const fundedBoth = {
  ...fundedVtr,
  btc: {
    network: 'regtest',
    observedAt: 1,
    tipHash: '',
    tipHeight: 1,
    scanStart: 0,
    state: 'funded',
    funding: { txid: 'btc-fund', blockHash: '', height: 1, confirmations: 6 },
    spend: null,
    reorgCount: 0,
  },
} satisfies SwapChainStatus

const savedFunding = {
  txid: fundedBoth.btc.funding.txid,
  refundAddress: 'bcrt1qtest',
  amountSatoshis: order.requestAmountSatoshis,
  expiry: 1_800_151_200,
}

function fundedAtDepth(confirmations: number): SwapChainStatus {
  return {
    ...fundedBoth,
    btc: {
      ...fundedBoth.btc,
      scanStart: 1,
      tipHeight: 1_310 + confirmations - 1,
      funding: { ...fundedBoth.btc.funding, height: 1_310, confirmations },
    },
  }
}

describe('swap workspace', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    backend.status.mockResolvedValue(fundedVtr)
    backend.deadlines.mockResolvedValue([{
      orderId: 'order-1',
      status: 'BtcFunding',
      btcExpiry: 9_999_999_999,
      secondsRemaining: 7_200,
      atRisk: true,
    }])
    backend.match.mockResolvedValue({})
    backend.fundBtc.mockResolvedValue({})
    backend.claimVtr.mockResolvedValue({})
    backend.importBtcFunding.mockResolvedValue({})
  })
  afterEach(cleanup)

  it('shows the taker both addresses without maker controls', () => {
    render(<SwapWorkspace orders={[{ ...order, status: 'open' }]} onRefresh={vi.fn()} />)
    expect(screen.queryByText('Match order')).toBeNull()
    expect(screen.getByDisplayValue('QMe')).toBeInTheDocument()
    expect(screen.getByDisplayValue('VMe')).toBeInTheDocument()
  })

  it('matches from the maker wallet with the taker keys', async () => {
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe', status: 'open' }]} onRefresh={vi.fn()} />)
    expect(await screen.findByText('Match this order')).toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Taker VTR address'), { target: { value: 'VTaker' } })
    fireEvent.change(screen.getByLabelText('Taker PQ address'), { target: { value: 'QTaker' } })
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), {
      target: { value: 'password' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Match order' }))
    await waitFor(() => expect(backend.match).toHaveBeenCalledWith({
      orderId: 'order-1',
      takerAddress: 'VTaker',
      takerPqAddress: 'QTaker',
      passphrase: 'password',
    }))
  })

  it('guides the taker to fund BTC with their refund address', async () => {
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    expect(await screen.findByText('Fund the BTC side')).toBeInTheDocument()
    expect(screen.getByLabelText('BTC refund address')).toHaveValue('bcrt1qtest')
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'test-pass' } })
    fireEvent.click(screen.getByRole('button', { name: 'Fund BTC' }))
    await waitFor(() => expect(backend.fundBtc).toHaveBeenCalledWith({
      orderId: 'order-1',
      btcRefundAddress: 'bcrt1qtest',
      passphrase: 'test-pass',
    }))
  })

  it('exports only the public match fields from the restored order', async () => {
    const terms = { orderId: order.id, makerAddress: 'VMe', makerPqAddress: 'QMe',
      takerAddress: 'VTaker', takerPqAddress: 'QTaker', makerBtcAddress: 'bcrt1qmaker',
      vtrAmount: order.offerAmountSatoshis, targetAmount: order.requestAmountSatoshis,
      targetAsset: 'BTC', hashLock: 'ab'.repeat(32), fundingTxid: 'cd'.repeat(32), expiry: order.expiresAt }
    const restored = { ...order, makerAddress: 'VMe', matchDetails: { ...terms, preimage: 'secret', passphrase: 'pw' } }
    render(<SwapWorkspace orders={[restored]} onRefresh={vi.fn()} />)
    const field = await screen.findByLabelText('Match JSON')
    expect(JSON.parse(field.textContent ?? '')).toEqual(terms)
  })

  it('withholds BTC funding before six confirmations', async () => {
    backend.status.mockResolvedValue({ ...fundedVtr, vtr: { ...fundedVtr.vtr, state: 'funding_confirming', funding: { ...fundedVtr.vtr.funding, confirmations: 5 } } })
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    await screen.findByText('Funding confirming')
    expect(screen.queryByText('Fund BTC')).toBeNull()
  })

  it('keeps the maker import available before BTC has a deadline', async () => {
    backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry: 0, secondsRemaining: -100, atRisk: true }])
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
    await screen.findByText('Funded')
    expect(screen.queryByText('Swap expired')).toBeNull()
    expect(screen.getByTestId('import-btc-funding')).toBeInTheDocument()
  })

  it.each([6, 1_108])('offers only BTC refund to a taker after BTC expiry at depth %i', async depth => {
    backend.status.mockResolvedValue(fundedAtDepth(depth))
    backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry: 100, secondsRemaining: -1, atRisk: true }])
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    await screen.findByText('Refund BTC')
    expect(screen.getByLabelText('Wallet passphrase')).toBeVisible()
    expect(screen.getByLabelText('2FA code (if enabled)')).toBeVisible()
    expect(screen.queryByText('Refund VTR')).toBeNull()
  })

  it('keeps the last eligible funding block available for a maker claim', async () => {
    backend.status.mockResolvedValue(fundedAtDepth(1_008))
    const btcExpiry = Math.floor(Date.now() / 1000) + 7_200
    backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry, secondsRemaining: 7_200 }])
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe', expiresAt: btcExpiry + 21_600 }]} onRefresh={vi.fn()} />)
    expect(await screen.findByRole('button', { name: 'Claim BTC' })).toBeVisible()
    expect(screen.getByRole('img', { name: 'BTC locked: complete' })).toBeVisible()
  })

  it.each([3_600, 3_599, 0, -1])('withholds the maker claim with %i seconds until BTC expiry while VTR is still locked', async secondsRemaining => {
    const btcExpiry = Math.floor(Date.now() / 1000) + secondsRemaining
    backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry, secondsRemaining }])
    backend.status.mockResolvedValue(fundedAtDepth(6))
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe', expiresAt: btcExpiry + 21_600 }]} onRefresh={vi.fn()} />)
    await screen.findByText(/VTR refund deadline:/)
    expect(screen.queryByRole('button', { name: /^(Claim|Refund) (BTC|VTR)$/ })).toBeNull()
    expect(screen.getByText(/more than one hour/)).toBeVisible()
    expect(screen.getByRole('img', { name: 'BTC locked: complete' })).toBeVisible()
  })

  it('waits for the BTC deadline before offering a maker claim', async () => {
    const btcExpiry = Math.floor(Date.now() / 1000) + 7_200
    backend.status.mockResolvedValue(fundedAtDepth(6))
    backend.deadlines.mockResolvedValueOnce([]).mockResolvedValue([{ orderId: order.id, btcExpiry, secondsRemaining: 7_200 }])
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe', expiresAt: btcExpiry + 21_600 }]} onRefresh={vi.fn()} />)
    await screen.findByText(/VTR refund deadline:/)
    expect(screen.queryByRole('button', { name: 'Claim BTC' })).toBeNull()
    expect(screen.getByText(/BTC refund deadline is unavailable/)).toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: 'Refresh chain state' }))
    expect(await screen.findByRole('button', { name: 'Claim BTC' })).toBeVisible()
  })

  it.each([
    { local: 3_601, node: 3_601, delay: 1 },
    { local: 3_611, node: 3_611, delay: 11 },
    { local: 3_661, node: 3_601, delay: 1 },
    { local: 3_601, node: 3_661, delay: 1 },
  ])('closes the maker claim window during a stalled poll with $local local and $node node seconds left', async ({ local, node, delay }) => {
    vi.useFakeTimers({ now: 1_800_000_000_000 })
    try {
      const btcExpiry = 1_800_000_000 + local
      backend.status.mockResolvedValueOnce(fundedAtDepth(6)).mockReturnValue(new Promise(() => {}))
      backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry, secondsRemaining: node }])
      render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe', expiresAt: btcExpiry + 21_600 }]} onRefresh={vi.fn()} />)
      await act(() => vi.advanceTimersByTimeAsync(0))
      await act(() => vi.advanceTimersByTimeAsync(delay * 1_000 - 1))
      expect(screen.getByRole('button', { name: 'Claim BTC' })).toBeVisible()
      await act(() => vi.advanceTimersByTimeAsync(1))
      expect(screen.queryByRole('button', { name: 'Claim BTC' })).toBeNull()
      expect(screen.getByText('BTC claim window closed')).toBeVisible()
      expect(screen.queryByRole('button', { name: 'Refund VTR' })).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  it.each([
    { role: 'maker', depth: 1_009, secondsRemaining: 7_200 },
    { role: 'maker', depth: 1_108, secondsRemaining: -1 },
    { role: 'taker', depth: 1_108, secondsRemaining: 60 },
  ])('withholds claims and early refunds for the $role at depth $depth', async ({ role, depth, secondsRemaining }) => {
    backend.status.mockResolvedValue(fundedAtDepth(depth))
    const btcExpiry = Math.floor(Date.now() / 1000) + secondsRemaining
    backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry, secondsRemaining }])
    const makerAddress = role === 'maker' ? 'VMe' : order.makerAddress
    render(<SwapWorkspace orders={[{ ...order, makerAddress, expiresAt: btcExpiry + 21_600 }]} onRefresh={vi.fn()} />)
    await screen.findByText(/refund deadline:/)
    expect(screen.queryByRole('button', { name: /^(Claim|Refund) (BTC|VTR)$/ })).toBeNull()
    expect(screen.queryByLabelText('Wallet passphrase')).toBeNull()
    expect(screen.getByText('BTC funding is outside the claim window')).toBeVisible()
    expect(screen.getByText(role === 'maker' ? /After your VTR deadline/ : /After your BTC deadline/)).toBeVisible()
  })

  it('offers the maker only the VTR refund after its own deadline with older BTC funding', async () => {
    backend.status.mockResolvedValue(fundedAtDepth(1_108))
    const expiresAt = Math.floor(Date.now() / 1000) - 1
    backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry: expiresAt - 21_600, secondsRemaining: -21_601 }])
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe', expiresAt }]} onRefresh={vi.fn()} />)
    expect(await screen.findByRole('button', { name: 'Refund VTR' })).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Claim BTC' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Refund BTC' })).toBeNull()
  })

  it('removes the completed lock when a refresh finds only the later spend', async () => {
    backend.status.mockResolvedValueOnce({ ...fundedAtDepth(4_032), btcFunding: savedFunding })
    backend.status.mockResolvedValue({ ...fundedBoth, btcFunding: savedFunding, btc: {
      ...fundedBoth.btc, state: 'funding_not_observed', scanStart: 1_311, tipHeight: 5_342, funding: null,
      spend: { txid: 'later-spend', blockHash: 'block', height: 5_337, confirmations: 6 },
    } })
    backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry: 100, secondsRemaining: -1 }])
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    await screen.findByRole('img', { name: 'BTC locked: complete' })
    fireEvent.click(screen.getByRole('button', { name: 'Refresh chain state' }))
    await screen.findByText(/BTC scan started at block 1311/)
    expect(screen.getByRole('img', { name: 'BTC locked: in progress' })).toBeVisible()
    expect(screen.getByRole('img', { name: 'BTC claimed: pending' })).toBeVisible()
    expect(screen.getByRole('button', { name: 'Copy BTC funding details' })).toBeVisible()
    expect(screen.queryByRole('button', { name: /^(Fund|Refund|Claim) BTC$/ })).toBeNull()
  })

  it.each(['maker', 'taker'])('keeps saved funding pending before a scan without asking the %s to fund or import again', async role => {
    backend.status.mockResolvedValue({ ...fundedVtr, btcFunding: savedFunding })
    const makerAddress = role === 'maker' ? 'VMe' : order.makerAddress
    render(<SwapWorkspace orders={[{ ...order, makerAddress }]} onRefresh={vi.fn()} />)
    await screen.findByText('Funded')
    expect(screen.getByRole('img', { name: 'BTC locked: pending' })).toBeVisible()
    expect(screen.queryByRole('button', { name: /^(Fund BTC|Import BTC funding|Claim BTC)$/ })).toBeNull()
  })

  it.each([
    ['funding_confirming', 5, 'in progress'],
    ['funding_immature', 99, 'in progress'],
    ['invalid_funding', 6, 'error'],
    ['spent_elsewhere', 6, 'error'],
    ['funded', 6, 'complete'],
    ['claim_confirming', 5, 'in progress'],
    ['claim_confirming', 7, 'complete'],
    ['refunded', 12, 'complete'],
  ] as const)('shows the BTC lock for %s at depth %i as %s', async (state, confirmations, expected) => {
    const funding = { ...fundedBoth.btc.funding, confirmations }
    const spend = ['claim_confirming', 'refunded', 'spent_elsewhere'].includes(state)
      ? { txid: 'btc-spend', blockHash: 'block', height: 5, confirmations: confirmations - 4 }
      : null
    backend.status.mockResolvedValue({ ...fundedBoth, btc: { ...fundedBoth.btc, state, funding, spend, tipHeight: confirmations } })
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    await screen.findByText(/BTC refund deadline:/)
    expect(screen.getByRole('img', { name: `BTC locked: ${expected}` })).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Fund BTC' })).toBeNull()
  })

  it('does not add status request latency to the remaining claim window', async () => {
    vi.useFakeTimers({ now: 1_800_000_000_000 })
    try {
      backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry: 1_800_003_661, secondsRemaining: 3_601 }])
      backend.status.mockImplementationOnce(() => new Promise(resolve => setTimeout(() => resolve(fundedAtDepth(6)), 1_000)))
      render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
      await act(() => vi.advanceTimersByTimeAsync(1_000))
      expect(screen.getByRole('img', { name: 'BTC locked: complete' })).toBeVisible()
      expect(screen.queryByRole('button', { name: 'Claim BTC' })).toBeNull()
      expect(screen.getByText('BTC claim window closed')).toBeVisible()
    } finally {
      vi.useRealTimers()
    }
  })

  it('shows the first successful read even when the next poll has already started', async () => {
    vi.useFakeTimers({ now: 1_800_000_000_000 })
    try {
      backend.status.mockImplementationOnce(() => new Promise(resolve => setTimeout(() => resolve(fundedAtDepth(6)), 11_000)))
        .mockReturnValue(new Promise(() => {}))
      render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
      await act(() => vi.advanceTimersByTimeAsync(11_000))
      expect(screen.getByRole('img', { name: 'BTC locked: complete' })).toBeVisible()
      expect(screen.getByRole('button', { name: 'Refresh' })).toBeDisabled()
    } finally {
      vi.useRealTimers()
    }
  })

  it.each(['funded', 'empty', 'error'])('keeps the newer scan when an older poll returns %s', async result => {
    let finishPoll!: () => void
    const poll = new Promise<SwapChainStatus>((resolve, reject) => {
      finishPoll = () => {
        if (result === 'error') reject(new Error('Old poll failed'))
        else resolve(result === 'empty' ? fundedVtr : fundedAtDepth(6))
      }
    })
    backend.status.mockReturnValueOnce(poll).mockResolvedValue({
      ...fundedBoth, btcFunding: savedFunding,
      btc: { ...fundedBoth.btc, state: 'funding_not_observed', scanStart: 1_311, funding: null },
    })
    const selected = result === 'empty' ? order : { ...order, makerAddress: 'VMe' }
    render(<SwapWorkspace orders={[selected]} onRefresh={vi.fn()} />)
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeDisabled())
    fireEvent.click(screen.getByRole('button', { name: 'Refresh chain state' }))
    await screen.findByText('BTC funding not observed')
    await act(async () => finishPoll())
    expect(screen.queryByRole('button', { name: /^(Claim|Fund) BTC$/ })).toBeNull()
    if (result === 'empty') expect(screen.getByRole('button', { name: 'Copy BTC funding details' })).toBeVisible()
    expect(screen.queryByText('Old poll failed')).toBeNull()
    expect(screen.getByRole('img', { name: 'BTC locked: in progress' })).toBeVisible()
  })

  it('rejects a stale observation from a different order', async () => {
    backend.status.mockResolvedValue({ ...fundedVtr, orderId: 'other' })
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    await waitFor(() => expect(backend.status).toHaveBeenCalled())
    expect(screen.queryByText('Fund BTC')).toBeNull()
  })

  it('waits for BTC claim confirmation', async () => {
    backend.status.mockResolvedValue({ ...fundedBoth, btc: { ...fundedBoth.btc, state: 'claim_confirming' } })
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    await screen.findByText('Claim confirming')
    expect(screen.queryByText('Claim VTR')).toBeNull()
    expect(screen.queryByText('Swap complete')).toBeNull()
  })

  it('does not offer a second BTC claim while the scan still reports funded', async () => {
    backend.status.mockResolvedValue(fundedBoth)
    backend.claimBtc.mockResolvedValue({ txid: 'btc-spend' })
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
    const claim = await screen.findByRole('button', { name: 'Claim BTC' })
    expect(screen.getByLabelText('Action 2FA code (if enabled)')).toBeVisible()
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'pw' } })
    fireEvent.click(claim)
    await screen.findByText('BTC claim submitted.')
    expect(screen.queryByRole('button', { name: 'Claim BTC' })).toBeNull()
    expect(screen.getByRole('button', { name: 'Refresh chain state' })).toBeEnabled()
  })

  it('lets the taker authorize a VTR claim after the BTC deadline', async () => {
    backend.deadlines.mockResolvedValue([{ orderId: order.id, btcExpiry: 100, secondsRemaining: -1 }])
    backend.status.mockResolvedValue({ ...fundedBoth, btc: { ...fundedBoth.btc, state: 'claimed' } })
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    const claim = await screen.findByRole('button', { name: 'Claim VTR' })
    expect(screen.queryByRole('button', { name: 'Refund BTC' })).toBeNull()
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'pw' } })
    fireEvent.change(screen.getByLabelText('Action 2FA code (if enabled)'), { target: { value: '123456' } })
    fireEvent.click(claim)
    await waitFor(() => expect(backend.claimVtr).toHaveBeenCalledWith(expect.objectContaining({ orderId: order.id, otpCode: '123456' })))
  })

  it('uses the observed BTC secret to claim VTR', async () => {
    backend.status.mockResolvedValue({ ...fundedBoth, btc: { ...fundedBoth.btc, state: 'claimed' } })
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    expect(await screen.findByRole('button', { name: 'Claim VTR' })).toBeInTheDocument()
    fireEvent.change(screen.getByPlaceholderText('Wallet passphrase'), {
      target: { value: 'password' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Claim VTR' }))
    await waitFor(() => expect(backend.claimVtr).toHaveBeenCalledWith({
      orderId: 'order-1',
      preimage: '',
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
      .mockResolvedValue({ ...fundedBoth, btcFunding })
    const onRefresh = vi.fn()
    render(<SwapWorkspace orders={[makerOrder]} onRefresh={onRefresh} />)
    expect(await screen.findByText('Waiting for BTC funding')).toBeInTheDocument()
    fireEvent.change(screen.getByLabelText("Taker's BTC funding JSON"), {
      target: {
        value: JSON.stringify({
          order_id: 'order-1',
          btc_funding_txid: btcFunding.txid,
          btc_refund_address: btcFunding.refundAddress,
          btc_expiry: btcFunding.expiry,
        }),
      },
    })
    fireEvent.change(screen.getByLabelText('Maker wallet passphrase'), {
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
    expect(await screen.findByRole('button', { name: 'Claim BTC' })).toBeDisabled()
    expect(screen.getByPlaceholderText('Wallet passphrase')).toHaveValue('')
    expect(onRefresh).toHaveBeenCalled()
  })

  it('keeps a manual refresh failure after an older status read succeeds', async () => {
    let finishRead!: () => void
    backend.status.mockReturnValueOnce(new Promise<SwapChainStatus>(resolve => {
      finishRead = () => resolve(fundedBoth)
    }))
    backend.reconcile.mockRejectedValueOnce(new Error('Synthetic refresh failed'))
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
    await waitFor(() => expect(backend.status).toHaveBeenCalledTimes(1))
    fireEvent.click(screen.getByRole('button', { name: 'Refresh chain state' }))
    expect(await screen.findByText('Synthetic refresh failed')).toBeVisible()
    await act(async () => finishRead())
    await waitFor(() => expect(screen.getByRole('img', { name: 'BTC locked: complete' })).toBeVisible())
    expect(screen.getByText('Synthetic refresh failed')).toBeInTheDocument()
    expect(backend.reconcile).toHaveBeenCalledTimes(1)
  })

  it('withholds the maker refund and explains a recorded BTC claim after restart', async () => {
    backend.status.mockResolvedValue(fundedBoth)
    backend.deadlines.mockResolvedValue([{
      orderId: order.id,
      btcExpiry: 1_600_000_000,
      secondsRemaining: -100_000,
    }])
    render(
      <SwapWorkspace
        orders={[{ ...order, makerAddress: 'VMe', expiresAt: 1_600_021_600, btcClaimRecorded: true }]}
        onRefresh={vi.fn()}
      />,
    )
    expect(await screen.findByText('BTC claim recorded')).toBeVisible()
    expect(screen.getByText(/secret may be public/)).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Refund VTR' })).toBeNull()
  })

  it.each([
    ['invalid_funding', 'BTC funding is invalid'],
    ['spent_elsewhere', 'BTC funding was spent elsewhere'],
  ] as const)('explains exceptional BTC state %s without waiting or funding again', async (state, title) => {
    backend.status.mockResolvedValue({
      ...fundedBoth,
      btc: { ...fundedBoth.btc, state },
    })
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
    expect(await screen.findByText(title)).toBeVisible()
    expect(screen.queryByText('Waiting for chain confirmation')).toBeNull()
    expect(screen.queryByRole('button', { name: /^(Fund BTC|Import BTC funding|Claim BTC)$/ })).toBeNull()
  })

  it('marks a timed-out BTC claim uncertain and does not present it as recorded', async () => {
    const timeout = new Error('The node did not answer within 150s.')
    timeout.name = 'RpcTimeoutError'
    backend.status.mockResolvedValue(fundedBoth)
    backend.claimBtc.mockRejectedValueOnce(timeout)
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
    const claim = await screen.findByRole('button', { name: 'Claim BTC' })
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'pw' } })
    fireEvent.click(claim)
    expect(await screen.findByText(/BTC claim outcome is uncertain/)).toBeVisible()
    expect(screen.getByText('BTC claim outcome uncertain')).toBeVisible()
    expect(screen.queryByText('BTC claim recorded')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Claim BTC' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Refund VTR' })).toBeNull()
    expect(backend.claimBtc).toHaveBeenCalledTimes(1)
    expect(backend.status).toHaveBeenCalledTimes(1)
  })

  it('moves to recorded guidance immediately after a non-timeout claim broadcast error', async () => {
    backend.status.mockResolvedValue(fundedBoth)
    backend.claimBtc.mockRejectedValueOnce(new Error('BTC broadcast failed'))
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
    const claim = await screen.findByRole('button', { name: 'Claim BTC' })
    backend.status.mockResolvedValue({ ...fundedBoth, btcClaimRecorded: true })
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'pw' } })
    fireEvent.click(claim)
    expect(await screen.findByText('BTC broadcast failed')).toBeVisible()
    expect(await screen.findByText('BTC claim recorded')).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Claim BTC' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Refund VTR' })).toBeNull()
  })

  it('reconciles a timed-out BTC claim back to not recorded and restores valid actions', async () => {
    const timeout = new Error('The node did not answer within 150s.')
    timeout.name = 'RpcTimeoutError'
    backend.status.mockResolvedValue(fundedBoth)
    backend.reconcile.mockResolvedValue(fundedBoth.btc)
    backend.claimBtc.mockRejectedValueOnce(timeout)
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
    const claim = await screen.findByRole('button', { name: 'Claim BTC' })
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'pw' } })
    fireEvent.click(claim)
    expect(await screen.findByText(/BTC claim outcome is uncertain/)).toBeVisible()
    backend.status.mockResolvedValue({ ...fundedBoth, btcClaimRecorded: false })
    fireEvent.click(screen.getByRole('button', { name: 'Refresh chain state' }))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Claim BTC' })).toBeVisible())
    expect(screen.queryByText(/BTC claim outcome is uncertain/)).toBeNull()
    expect(screen.queryByText('BTC claim outcome uncertain')).toBeNull()
    expect(screen.queryByText('BTC claim recorded')).toBeNull()
    expect(backend.claimBtc).toHaveBeenCalledTimes(1)
  })

  it('keeps a timed-out BTC claim suppressed when reconciliation reports it recorded', async () => {
    const timeout = new Error('The node did not answer within 150s.')
    timeout.name = 'RpcTimeoutError'
    backend.status.mockResolvedValue(fundedBoth)
    backend.reconcile.mockResolvedValue(fundedBoth.btc)
    backend.claimBtc.mockRejectedValueOnce(timeout)
    render(<SwapWorkspace orders={[{ ...order, makerAddress: 'VMe' }]} onRefresh={vi.fn()} />)
    const claim = await screen.findByRole('button', { name: 'Claim BTC' })
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'pw' } })
    fireEvent.click(claim)
    expect(await screen.findByText(/BTC claim outcome is uncertain/)).toBeVisible()
    backend.status.mockResolvedValue({ ...fundedBoth, btcClaimRecorded: true })
    fireEvent.click(screen.getByRole('button', { name: 'Refresh chain state' }))
    expect(await screen.findByText('BTC claim recorded')).toBeVisible()
    expect(screen.queryByText('BTC claim outcome uncertain')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Claim BTC' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Refund VTR' })).toBeNull()
  })

  it('reports an uncertain BTC scan after timeout without retrying it', async () => {
    const timeout = new Error('The node did not answer within 150s.')
    timeout.name = 'RpcTimeoutError'
    backend.status.mockResolvedValue(fundedBoth)
    backend.reconcile.mockRejectedValueOnce(timeout)
    render(<SwapWorkspace orders={[order]} onRefresh={vi.fn()} />)
    await screen.findByRole('img', { name: 'BTC locked: complete' })
    fireEvent.click(screen.getByRole('button', { name: 'Refresh chain state' }))
    expect(await screen.findByText(/BTC chain state is uncertain/)).toBeVisible()
    expect(backend.reconcile).toHaveBeenCalledTimes(1)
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
