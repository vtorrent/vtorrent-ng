// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TradePage from './TradePage'

type TestOrder = {
  id: string
  makerAddress: string
  offerAmountSatoshis: number
  offerAsset: string
  requestAmountSatoshis: number
  requestAsset: string
  rate: number
  status: string
  createdAt: number
  expiresAt: number
}

const dex = vi.hoisted(() => ({
  orders: [] as TestOrder[],
  place: vi.fn(),
}))

vi.mock('../hooks/useWallet', () => ({
  useWallet: () => ({ defaultAddress: 'VMe', defaultPqAddress: 'QMe' }),
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

vi.mock('../hooks/useBtc', () => ({
  fetchBtcAddress: async () => 'bcrt1qmaker',
  useBtcAddress: () => ({
    address: null,
    generate: vi.fn(),
    loading: false,
    error: null,
  }),
}))

vi.mock('../hooks/useNode', () => ({
  useDexOrders: () => ({
    data: dex.orders,
    loading: false,
    error: null,
    refresh: vi.fn(),
  }),
  cancelDexOrder: vi.fn(),
  placeDexOrder: dex.place,
  matchDexOrder: vi.fn(),
  btcFund: vi.fn(),
  vtrClaim: vi.fn(),
  btcClaim: vi.fn(),
  swapRefund: vi.fn(),
  getSwapStatus: vi.fn(),
  reconcileBtcSwap: vi.fn(),
  getVtrRefundHistory: vi.fn(),
  bumpVtrRefund: vi.fn(),
  getSwapDeadlines: vi.fn(),
  importSwapMatch: vi.fn(),
}))

const sellOrder: TestOrder = {
  id: 'sell-1',
  makerAddress: 'VMaker1',
  offerAmountSatoshis: 100_000_000,
  offerAsset: 'VTR',
  requestAmountSatoshis: 1_000_000,
  requestAsset: 'BTC',
  rate: 0.01,
  status: 'open',
  createdAt: 1_700_000_000,
  expiresAt: 9_999_999_999,
}

const buyOrder: TestOrder = {
  ...sellOrder,
  id: 'buy-1',
  makerAddress: 'VMaker2',
  offerAsset: 'BTC',
  requestAsset: 'VTR',
}

function ChatLocationProbe() {
  const location = useLocation()
  return <pre data-testid="chat-location-state">{JSON.stringify(location.state)}</pre>
}

function renderPage() {
  return render(
    <MemoryRouter initialEntries={['/trade']}>
      <Routes>
        <Route path="/trade" element={<TradePage />} />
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

beforeEach(() => {
  dex.orders = [sellOrder, buyOrder]
})

describe('trade page chat entry points', () => {
  afterEach(cleanup)

  it('places an exact sale and refuses fractional satoshis', async () => {
    dex.place.mockResolvedValue({ orderId: 'sale' })
    renderPage()
    fireEvent.click(screen.getByText('Create Order'))
    const [amount, price] = screen.getAllByPlaceholderText('0.00000000')
    fireEvent.change(amount, { target: { value: '1.00000001' } })
    fireEvent.change(price, { target: { value: '0.0005' } })
    fireEvent.change(screen.getByPlaceholderText('Maker wallet passphrase'), { target: { value: 'pw' } })
    expect(screen.getByText('Place Sell Order')).toBeDisabled()
    fireEvent.change(amount, { target: { value: '1' } })
    fireEvent.click(screen.getByText('Place Sell Order'))
    await screen.findByText('Swap workspace')
    expect(dex.place).toHaveBeenCalledWith(expect.objectContaining({ makerAddress: 'VMe', makerBtcAddress: 'bcrt1qmaker', offerAmountSatoshis: 100_000_000, requestAmountSatoshis: 50_000, passphrase: 'pw' }))
  })

  it('offers Discuss on order rows with public trade thread state', () => {
    renderPage()
    fireEvent.click(screen.getByRole('button', { name: 'Swap' }))
    fireEvent.change(screen.getAllByPlaceholderText('Wallet passphrase').slice(-1)[0], {
      target: { value: 'super-secret-passphrase' },
    })
    fireEvent.change(screen.getByPlaceholderText('64 hex chars'), {
      target: { value: 'deadbeef'.repeat(8) },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Order Book' }))
    fireEvent.click(screen.getByTestId('trade-discuss-sell-1'))
    const sellState = readChatState()
    expect(sellState).toEqual({
      thread: { kind: 'trade', reference: 'sell-1', label: 'VTR/BTC' },
    })
    const serializedSell = JSON.stringify(sellState)
    expect(serializedSell).not.toContain('super-secret-passphrase')
    expect(serializedSell).not.toContain('deadbeef')
    expect(serializedSell).not.toContain('passphrase')
    expect(serializedSell).not.toContain('preimage')
    expect(serializedSell).not.toContain('privateKey')
    cleanup()

    renderPage()
    fireEvent.click(screen.getByTestId('trade-discuss-buy-1'))
    expect(readChatState()).toEqual({
      thread: { kind: 'trade', reference: 'buy-1', label: 'BTC/VTR' },
    })
    cleanup()

    renderPage()
    fireEvent.click(screen.getByRole('button', { name: 'My Orders' }))
    fireEvent.click(screen.getByTestId('trade-discuss-sell-1'))
    expect(readChatState()).toEqual({
      thread: { kind: 'trade', reference: 'sell-1', label: 'VTR/BTC' },
    })
    cleanup()

    renderPage()
    fireEvent.click(screen.getByRole('button', { name: 'My Orders' }))
    fireEvent.click(screen.getByTestId('trade-discuss-buy-1'))
    expect(readChatState()).toEqual({
      thread: { kind: 'trade', reference: 'buy-1', label: 'BTC/VTR' },
    })
  })

  it('disables Discuss with a reason for an invalid order id', () => {
    dex.orders = [{ ...sellOrder, id: 'bad/id' }]
    renderPage()
    const orderbookButton = screen.getByTestId('trade-discuss-bad/id')
    expect(orderbookButton).toBeDisabled()
    expect(orderbookButton.getAttribute('title')).toMatch(/order reference/i)
    fireEvent.click(screen.getByRole('button', { name: 'My Orders' }))
    const myOrdersButton = screen.getByTestId('trade-discuss-bad/id')
    expect(myOrdersButton).toBeDisabled()
    expect(myOrdersButton.getAttribute('title')).toMatch(/order reference/i)
  })
})
