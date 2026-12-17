// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { act, renderHook } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { btcRecoveryKind, formatInvokeError } from '../api'
import { WalletProvider, useWallet } from './useWallet'

const backend = vi.hoisted(() => ({ invoke: vi.fn() }))

vi.mock('../api', async importOriginal => ({
  ...await importOriginal<typeof import('../api')>(),
  isTauri: () => true,
  tauriInvoke: backend.invoke,
}))

vi.mock('@tauri-apps/api/path', () => ({
  appDataDir: async () => '/tmp/vtr-wallet-test',
  join: async (...parts: string[]) => parts.join('/'),
}))

describe('useWallet node-start error handoff', () => {
  beforeEach(() => {
    backend.invoke.mockReset()
    backend.invoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'open_wallet':
          return {
            is_unlocked: true,
            has_2fa: false,
            address_count: 1,
            default_address: 'VTestAddress',
            wallet_version: 3,
          }
        case 'get_addresses':
          return []
        case 'start_node':
          throw { type: 'BtcRepairPending', message: 'pending detail' }
        default:
          throw new Error(`unexpected command ${cmd}`)
      }
    })
  })

  it('preserves the typed cause through the real unlock wrapper', async () => {
    const { result } = renderHook(() => useWallet(), { wrapper: WalletProvider })
    let caught: unknown
    await act(async () => {
      try {
        await result.current.unlock('test-pass')
      } catch (error) {
        caught = error
      }
    })

    expect(caught).toBeInstanceOf(Error)
    expect(btcRecoveryKind(caught)).toBe('pending_repair')
    expect(formatInvokeError(caught, 'fallback')).toContain('pending detail')
    expect((caught as Error & { cause?: unknown }).cause).toEqual({
      type: 'BtcRepairPending',
      message: 'pending detail',
    })
  })
  it('starts a created testnet wallet with the configured seeds and epoch', async () => {
    backend.invoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'create_wallet':
          return {
            is_unlocked: true,
            has_2fa: false,
            default_address: 'VTestAddress',
            default_pq_address: null,
            wallet_version: 4,
          }
        case 'get_addresses':
          return []
        case 'start_node':
          return { running: true }
        default:
          throw new Error(`unexpected command ${cmd}`)
      }
    })
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        chain_epoch: 'epoch-1',
        seeds: ['seed1.example:22526'],
        faucet_url: '',
        reset_at: '',
        btc_peer: 'seed3.vtorrent.org:18448',
        btc_faucet_url: 'https://seed3.vtorrent.org/api/v1/testnet/btc-faucet',
      }),
    }))
    try {
      const { result } = renderHook(() => useWallet(), { wrapper: WalletProvider })
      await act(async () => {
        await result.current.createWallet('test-pass', { network: 'testnet' })
      })
      expect(backend.invoke).toHaveBeenCalledWith('start_node', {
        network: 'testnet',
        seeds: ['seed1.example:22526'],
        chainEpoch: 'epoch-1',
        btcPeer: 'seed3.vtorrent.org:18448',
      })
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('starts a mainnet node without a BTC peer and without loading testnet config', async () => {
    backend.invoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'open_wallet':
          return {
            is_unlocked: true,
            has_2fa: false,
            default_address: 'VTestAddress',
            wallet_version: 4,
          }
        case 'get_addresses':
          return []
        case 'start_node':
          return { running: true }
        default:
          throw new Error(`unexpected command ${cmd}`)
      }
    })
    const fetchMock = vi.fn()
    vi.stubGlobal('fetch', fetchMock)
    try {
      const { result } = renderHook(() => useWallet(), { wrapper: WalletProvider })
      await act(async () => {
        await result.current.unlock('test-pass')
      })
      expect(fetchMock).not.toHaveBeenCalled()
      expect(backend.invoke).toHaveBeenCalledWith('start_node', {
        network: 'mainnet',
        seeds: [],
        chainEpoch: null,
        btcPeer: null,
      })
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('preserves an explicit testnet btcPeer over the bundled config', async () => {
    backend.invoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'open_wallet':
          return {
            is_unlocked: true,
            has_2fa: false,
            default_address: 'VTestAddress',
            wallet_version: 4,
          }
        case 'get_addresses':
          return []
        case 'start_node':
          return { running: true }
        default:
          throw new Error(`unexpected command ${cmd}`)
      }
    })
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        chain_epoch: 'epoch-1',
        seeds: ['seed1.example:22526'],
        faucet_url: '',
        reset_at: '',
        btc_peer: 'seed3.vtorrent.org:18448',
        btc_faucet_url: '',
      }),
    }))
    try {
      const { result } = renderHook(() => useWallet(), { wrapper: WalletProvider })
      await act(async () => {
        await result.current.unlock('test-pass', undefined, {
          network: 'testnet',
          seeds: ['explicit-seed.example:22526'],
          btcPeer: '127.0.0.1:18448',
        })
      })
      expect(backend.invoke).toHaveBeenCalledWith('start_node', {
        network: 'testnet',
        seeds: ['explicit-seed.example:22526'],
        chainEpoch: 'epoch-1',
        btcPeer: '127.0.0.1:18448',
      })
    } finally {
      vi.unstubAllGlobals()
    }
  })

})
