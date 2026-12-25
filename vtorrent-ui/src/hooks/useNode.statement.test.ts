// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest'

const api = vi.hoisted(() => ({
  isTauri: vi.fn(),
  tauriInvoke: vi.fn(),
  rpcGetText: vi.fn(),
}))

vi.mock('../api', () => ({
  camel: (value: unknown) => value,
  fetchWsToken: vi.fn(),
  isTauri: api.isTauri,
  rpcDelete: vi.fn(),
  rpcGet: vi.fn(),
  rpcGetText: api.rpcGetText,
  rpcPost: vi.fn(),
  tauriInvoke: api.tauriInvoke,
  RPC_BASE: 'http://127.0.0.1:22525',
  RPC_VERIFY_TIMEOUT_MS: 150_000,
  describeError: vi.fn(),
}))

import { exportWalletStatement } from './useNode'

describe('exportWalletStatement', () => {
  beforeEach(() => {
    vi.resetAllMocks()
  })

  it('invokes the desktop export command with range, notes, and format', async () => {
    api.isTauri.mockReturnValue(true)
    api.tauriInvoke.mockResolvedValue('date,txid\n')
    await expect(
      exportWalletStatement({ from: 10, to: 20, includeNotes: true, format: 'csv' })
    ).resolves.toBe('date,txid\n')
    expect(api.tauriInvoke).toHaveBeenCalledWith('export_wallet_statement', {
      from: 10,
      to: 20,
      includeNotes: true,
      format: 'csv',
    })
  })

  it('fetches backend-rendered text over RPC in browser mode', async () => {
    api.isTauri.mockReturnValue(false)
    api.rpcGetText.mockResolvedValue('{"transactions":[]}')
    await expect(
      exportWalletStatement({ from: 10, to: 20, includeNotes: true, format: 'json' })
    ).resolves.toBe('{"transactions":[]}')
    expect(api.rpcGetText).toHaveBeenCalledWith(
      '/api/v1/wallet/statement?from=10&to=20&include_notes=1&format=json'
    )
  })
})
