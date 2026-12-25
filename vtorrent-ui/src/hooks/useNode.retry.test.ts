// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest'

const api = vi.hoisted(() => ({
  isTauri: vi.fn(),
  tauriInvoke: vi.fn(),
  rpcPost: vi.fn(),
}))

vi.mock('../api', () => ({
  camel: (value: unknown) => value,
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

import { retryTorrentIncentivePayment } from './useNode'

describe('retryTorrentIncentivePayment', () => {
  beforeEach(() => {
    vi.resetAllMocks()
  })

  it('invokes the Tauri command with the torrent id', async () => {
    api.isTauri.mockReturnValue(true)
    api.tauriInvoke.mockResolvedValue({
      success: true,
      message: 'payment retry requested',
    })
    await expect(retryTorrentIncentivePayment('session-1')).resolves.toEqual({
      success: true,
      message: 'payment retry requested',
    })
    expect(api.tauriInvoke).toHaveBeenCalledWith(
      'retry_torrent_incentive_payment',
      { torrentId: 'session-1' },
    )
    expect(api.rpcPost).not.toHaveBeenCalled()
  })

  it('posts to the RPC retry route in browser mode and surfaces errors', async () => {
    api.isTauri.mockReturnValue(false)
    api.rpcPost.mockResolvedValueOnce({
      success: true,
      message: 'payment retry requested',
    })
    await expect(retryTorrentIncentivePayment('session 1')).resolves.toEqual({
      success: true,
      message: 'payment retry requested',
    })
    expect(api.rpcPost).toHaveBeenCalledWith(
      '/api/v1/torrent/session%201/retry-payment',
      {},
    )

    api.rpcPost.mockRejectedValueOnce(new Error('retry queue is full'))
    await expect(retryTorrentIncentivePayment('session-1')).rejects.toThrow(
      'retry queue is full',
    )
  })
})
