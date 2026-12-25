// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest'

const api = vi.hoisted(() => ({
  isTauri: vi.fn(),
  tauriInvoke: vi.fn(),
  rpcPost: vi.fn(),
}))

function camelize(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(camelize)
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value as Record<string, unknown>).map(([key, entry]) => [
        key.replace(/_([a-z])/g, (_, letter: string) => letter.toUpperCase()),
        camelize(entry),
      ]),
    )
  }
  return value
}

vi.mock('../api', () => ({
  camel: camelize,
  fetchWsToken: vi.fn(),
  isTauri: api.isTauri,
  rpcDelete: vi.fn(),
  rpcGet: vi.fn(),
  rpcGetText: vi.fn(),
  rpcPost: api.rpcPost,
  tauriInvoke: api.tauriInvoke,
  RPC_BASE: 'http://127.0.0.1:22525',
  RPC_VERIFY_TIMEOUT_MS: 150_000,
  describeError: vi.fn(),
}))

import { cancelDexOrder, importSwapBtcFunding, placeDexOrder } from './useNode'

it('maps desktop order placement and cancellation to the same order ID', async () => {
  api.isTauri.mockReturnValue(true)
  api.tauriInvoke.mockResolvedValueOnce({ order_id: 'sale' })
  const order = await placeDexOrder({ makerAddress: 'VMe', makerBtcAddress: 'bcrt1qmaker',
    offerAmountSatoshis: 100000000, offerAsset: 'VTR', requestAmountSatoshis: 50000,
    requestAsset: 'BTC', expirySecs: 86400, passphrase: 'test' })
  expect(order.orderId).toBe('sale')
  await cancelDexOrder(order.orderId)
  expect(api.tauriInvoke).toHaveBeenLastCalledWith('cancel_dex_order', { orderId: 'sale' })
})

const request = {
  orderId: 'order-1',
  btcFundingTxid: 'aa'.repeat(32),
  btcRefundAddress: 'bcrt1qrefund',
  btcExpiry: 1_800_151_200,
  passphrase: 'test-pass',
  otpCode: '123456',
}

const response = {
  order_id: 'order-1',
  btc_funding: {
    txid: 'aa'.repeat(32),
    refund_address: 'bcrt1qrefund',
    amount_satoshis: 50_000,
    expiry: 1_800_151_200,
  },
  status: 'BtcFunded',
}

describe('importSwapBtcFunding', () => {
  beforeEach(() => {
    vi.resetAllMocks()
  })

  it('invokes the Tauri command and camel-cases the result', async () => {
    api.isTauri.mockReturnValue(true)
    api.tauriInvoke.mockResolvedValue(response)
    await expect(importSwapBtcFunding(request)).resolves.toEqual({
      orderId: 'order-1',
      btcFunding: {
        txid: 'aa'.repeat(32),
        refundAddress: 'bcrt1qrefund',
        amountSatoshis: 50_000,
        expiry: 1_800_151_200,
      },
      status: 'BtcFunded',
    })
    expect(api.tauriInvoke).toHaveBeenCalledWith('import_swap_btc_funding', { args: request })
    expect(api.rpcPost).not.toHaveBeenCalled()
  })

  it('posts snake_case fields to the protected RPC route and propagates errors', async () => {
    api.isTauri.mockReturnValue(false)
    api.rpcPost.mockResolvedValueOnce(response)
    await expect(importSwapBtcFunding(request)).resolves.toEqual({
      orderId: 'order-1',
      btcFunding: {
        txid: 'aa'.repeat(32),
        refundAddress: 'bcrt1qrefund',
        amountSatoshis: 50_000,
        expiry: 1_800_151_200,
      },
      status: 'BtcFunded',
    })
    expect(api.rpcPost).toHaveBeenCalledWith('/api/v1/swap/import-btc-funding', {
      order_id: 'order-1',
      btc_funding_txid: 'aa'.repeat(32),
      btc_refund_address: 'bcrt1qrefund',
      btc_expiry: 1_800_151_200,
      passphrase: 'test-pass',
      otp_code: '123456',
    }, 150_000)

    api.rpcPost.mockRejectedValueOnce(new Error('BTC funding details conflict'))
    await expect(importSwapBtcFunding(request)).rejects.toThrow('BTC funding details conflict')
  })
})
