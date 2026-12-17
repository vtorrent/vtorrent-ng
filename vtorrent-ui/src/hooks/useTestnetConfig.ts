import { useEffect, useState } from 'react'

export interface TestnetConfig {
  chainEpoch: string
  resetAt: string
  seeds: string[]
  faucetUrl: string
  btcPeer: string
  btcFaucetUrl: string
}

const EMPTY: TestnetConfig = {
  chainEpoch: '',
  resetAt: '',
  seeds: [],
  faucetUrl: '',
  btcPeer: '',
  btcFaucetUrl: '',
}

/** Load the bundled public-testnet configuration. Empty defaults on failure. */
export async function loadTestnetConfig(): Promise<TestnetConfig> {
  const response = await fetch('/testnet.json')
  if (!response.ok) throw new Error(`testnet.json: ${response.status}`)
  const raw = (await response.json()) as Record<string, unknown>
  return {
    chainEpoch: typeof raw.chain_epoch === 'string' ? raw.chain_epoch : '',
    resetAt: typeof raw.reset_at === 'string' ? raw.reset_at : '',
    seeds: Array.isArray(raw.seeds)
      ? raw.seeds.filter((seed): seed is string => typeof seed === 'string')
      : [],
    faucetUrl: typeof raw.faucet_url === 'string' ? raw.faucet_url : '',
    btcPeer: typeof raw.btc_peer === 'string' ? raw.btc_peer : '',
    btcFaucetUrl: typeof raw.btc_faucet_url === 'string' ? raw.btc_faucet_url : '',
  }
}

export function useTestnetConfig(): TestnetConfig {
  const [config, setConfig] = useState<TestnetConfig>(EMPTY)
  useEffect(() => {
    let cancelled = false
    loadTestnetConfig()
      .then(loaded => {
        if (!cancelled) setConfig(loaded)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [])
  return config
}
