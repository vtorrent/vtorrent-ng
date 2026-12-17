import { afterEach, describe, expect, it, vi } from 'vitest'
import { loadTestnetConfig } from './useTestnetConfig'

function mockFetchJson(body: unknown, ok = true) {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
    ok,
    status: ok ? 200 : 500,
    json: async () => body,
  }))
}

describe('loadTestnetConfig', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('parses the bundled BTC peer and faucet URL with the existing fields', async () => {
    mockFetchJson({
      chain_epoch: '2026-12-09T00:00:00Z',
      reset_at: '2027-01-08T00:00:00Z',
      seeds: ['seed3.vtorrent.org:23526', 'seed3.vtorrent.org:23527'],
      faucet_url: 'https://seed3.vtorrent.org/api/v1/testnet/faucet',
      btc_peer: 'seed3.vtorrent.org:18448',
      btc_faucet_url: 'https://seed3.vtorrent.org/api/v1/testnet/btc-faucet',
    })

    await expect(loadTestnetConfig()).resolves.toEqual({
      chainEpoch: '2026-12-09T00:00:00Z',
      resetAt: '2027-01-08T00:00:00Z',
      seeds: ['seed3.vtorrent.org:23526', 'seed3.vtorrent.org:23527'],
      faucetUrl: 'https://seed3.vtorrent.org/api/v1/testnet/faucet',
      btcPeer: 'seed3.vtorrent.org:18448',
      btcFaucetUrl: 'https://seed3.vtorrent.org/api/v1/testnet/btc-faucet',
    })
    expect(fetch).toHaveBeenCalledWith('/testnet.json')
  })

  it('defaults missing optional BTC fields to empty strings', async () => {
    mockFetchJson({
      chain_epoch: 'epoch-1',
      reset_at: '',
      seeds: ['seed1.example:22526'],
      faucet_url: '',
    })

    await expect(loadTestnetConfig()).resolves.toEqual({
      chainEpoch: 'epoch-1',
      resetAt: '',
      seeds: ['seed1.example:22526'],
      faucetUrl: '',
      btcPeer: '',
      btcFaucetUrl: '',
    })
  })

  it('treats empty or non-string optional BTC fields as empty strings', async () => {
    mockFetchJson({
      chain_epoch: 'epoch-1',
      reset_at: '',
      seeds: [],
      faucet_url: '',
      btc_peer: '',
      btc_faucet_url: 42,
    })

    const config = await loadTestnetConfig()
    expect(config.btcPeer).toBe('')
    expect(config.btcFaucetUrl).toBe('')
  })

  it('rejects when the bundled config request fails', async () => {
    mockFetchJson({}, false)

    await expect(loadTestnetConfig()).rejects.toThrow('testnet.json: 500')
  })
})
