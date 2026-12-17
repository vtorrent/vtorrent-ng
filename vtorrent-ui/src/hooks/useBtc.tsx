import { useState, useEffect, useCallback } from 'react'
import { camel, isTauri, rpcGet, rpcPost, tauriInvoke, describeError } from '../api'

// ─── Types ────────────────────────────────────────────────────────────────────

export interface BtcStatus {
  initialized: boolean
  balanceSatoshis: number
  address: string | null
  bestHeight: number
  synced: boolean
  balanceHidden: boolean
}

export interface BtcPendingSend {
  txid: string
  hasRawTx: boolean
  inputs: { txid: string; vout: number; valueSatoshis: number }[]
}

// ─── Fetch functions ──────────────────────────────────────────────────────────

async function fetchBtcStatus(): Promise<BtcStatus> {
  if (isTauri()) {
    return camel(await tauriInvoke<unknown>('get_btc_status')) as BtcStatus
  }
  return camel(await rpcGet<unknown>('/api/v1/btc/status')) as BtcStatus
}

export async function fetchBtcAddress(): Promise<string> {
  if (isTauri()) {
    return tauriInvoke<string>('get_btc_address')
  }
  const data = (await rpcGet<{ address: string }>('/api/v1/btc/address')) as { address: string }
  return data.address
}

async function fetchPendingBtcSends(): Promise<BtcPendingSend[]> {
  if (isTauri()) {
    return camel(await tauriInvoke<unknown>('list_btc_pending_sends')) as BtcPendingSend[]
  }
  return camel(await rpcGet<unknown>('/api/v1/btc/pending-sends')) as BtcPendingSend[]
}

// ─── Hooks ────────────────────────────────────────────────────────────────────

export function useBtcStatus(intervalMs = 10_000) {
  const [status, setStatus] = useState<BtcStatus | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let active = true
    const poll = async () => {
      try {
        const data = await fetchBtcStatus()
        if (active) {
          setStatus(data)
          setError(null)
        }
      } catch (e) {
        if (active) setError(describeError(e, 'Could not reach the node'))
      }
    }
    poll()
    const id = setInterval(poll, intervalMs)
    return () => {
      active = false
      clearInterval(id)
    }
  }, [intervalMs])

  return { status, error }
}

export function useBtcAddress() {
  const [address, setAddress] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const generate = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const addr = await fetchBtcAddress()
      setAddress(addr)
    } catch (e) {
      setError(describeError(e, 'Could not reach the node'))
    } finally {
      setLoading(false)
    }
  }, [])

  return { address, generate, loading, error }
}

export function useSendBtc() {
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const send = useCallback(async (toAddress: string, amountSatoshis: number, passphrase = '', otpCode: string | null = null): Promise<string | null> => {
    setLoading(true)
    setError(null)
    try {
      if (isTauri()) {
        return await tauriInvoke<string>('send_btc', { toAddress, amountSatoshis, passphrase, otpCode })
      }
      const data = (await rpcPost<{ txid: string }>('/api/v1/btc/send', {
        to_address: toAddress,
        amount_satoshis: amountSatoshis,
        passphrase,
        otp_code: otpCode,
      })) as { txid: string }
      return data.txid
    } catch (e) {
      setError(describeError(e, 'Could not reach the node'))
      return null
    } finally {
      setLoading(false)
    }
  }, [])

  const rebroadcast = useCallback(
    async (txid: string, passphrase = '', otpCode: string | null = null): Promise<string | null> => {
      setLoading(true)
      setError(null)
      try {
        if (isTauri()) {
          return await tauriInvoke<string>('rebroadcast_btc', { txid, passphrase, otpCode })
        }
        const data = (await rpcPost<{ txid: string }>('/api/v1/btc/rebroadcast', {
          txid,
          passphrase,
          otp_code: otpCode,
        })) as { txid: string }
        return data.txid
      } catch (e) {
        setError(describeError(e, 'Could not reach the node'))
        return null
      } finally {
        setLoading(false)
      }
    },
    []
  )

  return { send, rebroadcast, loading, error }
}

export function usePendingBtcSends(intervalMs = 15_000) {
  const [pending, setPending] = useState<BtcPendingSend[]>([])

  useEffect(() => {
    let active = true
    const poll = async () => {
      try {
        const data = await fetchPendingBtcSends()
        if (active) setPending(data)
      } catch {
        // A transient read failure must not clear a known pending send.
      }
    }
    poll()
    const id = setInterval(poll, intervalMs)
    return () => {
      active = false
      clearInterval(id)
    }
  }, [intervalMs])

  return pending
}
