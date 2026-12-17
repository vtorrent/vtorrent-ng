import { useEffect, useState } from 'react'
import { formatInvokeError } from '../api'
import { fetchBtcAddress } from '../hooks/useBtc'
import { formatVTR } from '../hooks/useWallet'
import {
  requestTestnetFaucet,
  testnetFaucetStatus,
  testnetResetNotice,
  type NodeInfo,
  type TestnetFaucetClaim,
  type TestnetFaucetStatus,
  type TestnetResetNotice,
} from '../hooks/useNode'
import type { TestnetConfig } from '../hooks/useTestnetConfig'

interface TestnetStatusCardProps {
  network: string
  config: TestnetConfig
  node: NodeInfo | null
  defaultAddress: string | null
  defaultPqAddress?: string | null
}

function formatBtc(satoshis: number): string {
  return (satoshis / 100_000_000).toFixed(8).replace(/\.?0+$/, '') + ' BTC'
}

export default function TestnetStatusCard({
  network,
  config,
  node,
  defaultAddress,
  defaultPqAddress,
}: TestnetStatusCardProps) {
  const [status, setStatus] = useState<TestnetFaucetStatus | null>(null)
  const [statusError, setStatusError] = useState<string | null>(null)
  const [claim, setClaim] = useState<TestnetFaucetClaim | null>(null)
  const [claimError, setClaimError] = useState<string | null>(null)
  const [resetNotice, setResetNotice] = useState<TestnetResetNotice | null>(null)
  const [busy, setBusy] = useState(false)
  const [btcStatusState, setBtcStatusState] = useState<{
    url: string
    status: TestnetFaucetStatus | null
    error: boolean
  } | null>(null)
  const [btcAddressState, setBtcAddressState] = useState<{
    key: string
    address: string | null
    error: boolean
  } | null>(null)
  const [btcClaim, setBtcClaim] = useState<TestnetFaucetClaim | null>(null)
  const [btcClaimError, setBtcClaimError] = useState<string | null>(null)
  const [btcBusy, setBtcBusy] = useState(false)
  const hasNode = node !== null
  const btcStatus =
    btcStatusState?.url === config.btcFaucetUrl ? btcStatusState.status : null
  const btcStatusError =
    btcStatusState?.url === config.btcFaucetUrl ? btcStatusState.error : false
  const btcAddressKey = `${config.btcFaucetUrl}|${hasNode}`
  const btcAddressStateForCurrent =
    btcAddressState?.key === btcAddressKey ? btcAddressState : null
  const btcAddress = btcAddressStateForCurrent?.address ?? null
  const btcAddressError =
    network === 'testnet' &&
    !!config.btcFaucetUrl &&
    (!hasNode || btcAddressStateForCurrent?.error === true)

  useEffect(() => {
    if (network !== 'testnet' || !config.faucetUrl) return
    let cancelled = false
    testnetFaucetStatus(config.faucetUrl)
      .then(value => {
        if (!cancelled) setStatus(value)
      })
      .catch((reason: unknown) => {
        if (!cancelled) {
          setStatus(null)
          setStatusError(reason instanceof Error ? reason.message : String(reason))
        }
      })
    return () => {
      cancelled = true
    }
  }, [network, config.faucetUrl])

  useEffect(() => {
    if (network !== 'testnet') return
    let cancelled = false
    testnetResetNotice()
      .then(notice => {
        if (!cancelled) setResetNotice(notice)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [network])

  useEffect(() => {
    if (network !== 'testnet' || !config.btcFaucetUrl) return
    const url = config.btcFaucetUrl
    let cancelled = false
    testnetFaucetStatus(url)
      .then(value => {
        if (!cancelled) setBtcStatusState({ url, status: value, error: false })
      })
      .catch(() => {
        if (!cancelled) setBtcStatusState({ url, status: null, error: true })
      })
    return () => {
      cancelled = true
    }
  }, [network, config.btcFaucetUrl])

  useEffect(() => {
    if (network !== 'testnet' || !config.btcFaucetUrl || !hasNode) return
    const url = config.btcFaucetUrl
    const key = `${url}|true`
    let cancelled = false
    fetchBtcAddress()
      .then(address => {
        if (!cancelled) {
          setBtcAddressState(
            address
              ? { key, address, error: false }
              : { key, address: null, error: true },
          )
        }
      })
      .catch(() => {
        if (!cancelled) {
          setBtcAddressState({ key, address: null, error: true })
        }
      })
    return () => {
      cancelled = true
    }
  }, [network, config.btcFaucetUrl, hasNode])

  if (network !== 'testnet') return null

  const claimBtc = async () => {
    if (!config.btcFaucetUrl || !btcAddress) return
    setBtcBusy(true)
    setBtcClaim(null)
    setBtcClaimError(null)
    try {
      const result = await requestTestnetFaucet(config.btcFaucetUrl, btcAddress)
      setBtcClaim(result)
    } catch (reason: unknown) {
      setBtcClaimError(formatInvokeError(reason, 'BTC faucet claim failed'))
    } finally {
      setBtcBusy(false)
    }
  }

  const claimDrip = async (address: string | null | undefined) => {
    if (!config.faucetUrl || !address) return
    setBusy(true)
    setClaim(null)
    setClaimError(null)
    try {
      const result = await requestTestnetFaucet(config.faucetUrl, address)
      setClaim(result)
    } catch (reason: unknown) {
      setClaimError(formatInvokeError(reason, 'Faucet claim failed'))
    } finally {
      setBusy(false)
    }
  }

  const reset = config.resetAt ? config.resetAt.slice(0, 10) : 'not scheduled'
  const drip = status ? formatVTR(status.drip_satoshis) : '100 VTR'

  return (
    <div data-testid="testnet-status-card" className="card border-sky-500/30 bg-sky-900/10 space-y-2">
      <div className="flex items-center justify-between gap-2">
        <h2 className="font-semibold text-sky-300 text-sm">Public testnet (VTRP)</h2>
        <span className="text-[10px] uppercase tracking-wide text-sky-400">Worthless coins</span>
      </div>
      <div className="text-xs text-slate-300">
        {node ? `height ${node.blockHeight} · ${node.connections} peers · ${node.syncing ? 'syncing' : 'synced'}` : 'Node not running'}
      </div>
      <div className="text-xs text-slate-400">
        Faucet: {!config.faucetUrl
          ? 'not configured'
          : status
            ? `${drip} per claim · ${status.global_remaining} claims left today`
            : statusError
              ? 'unavailable'
              : 'checking…'}
      </div>
      <div className="text-xs text-slate-400">Reset: {reset}</div>
      {resetNotice && (
        <p data-testid="testnet-reset-notice" className="text-xs text-amber-400 break-all">
          Previous chain archived at {new Date(resetNotice.archived_at * 1000).toISOString().slice(0, 10)}; backup: {resetNotice.backup}
        </p>
      )}
      <button
        data-testid="testnet-faucet-claim"
        className="btn-secondary text-xs"
        onClick={() => claimDrip(defaultAddress)}
        disabled={busy || !config.faucetUrl || !defaultAddress}
      >
        {busy ? 'Claiming…' : 'Get test VTR'}
      </button>
      {defaultPqAddress && (
        <button
          data-testid="testnet-faucet-claim-pq"
          className="btn-secondary text-xs ml-2"
          onClick={() => claimDrip(defaultPqAddress)}
          disabled={busy || !config.faucetUrl}
        >
          {busy ? 'Claiming…' : 'Get test PQ VTR'}
        </button>
      )}
      {claim && (
        <p data-testid="testnet-faucet-result" className="text-xs text-emerald-400 break-all">
          Claimed {formatVTR(claim.amount_satoshis)} · txid {claim.txid} · block {claim.block_height}
        </p>
      )}
      {claimError && (
        <p data-testid="testnet-faucet-error" className="text-xs text-red-400">{claimError}</p>
      )}
      {statusError && (
        <p data-testid="testnet-faucet-status-error" className="text-xs text-amber-400">
          Faucet status: {statusError}
        </p>
      )}
      <div className="border-t border-sky-500/20 pt-2 space-y-2">
        <div className="text-xs text-slate-400">
          BTC faucet:{' '}
          {!config.btcFaucetUrl
            ? 'not configured'
            : btcStatus
              ? `${formatBtc(btcStatus.drip_satoshis)} per claim · ${btcStatus.global_remaining} claims left today`
              : btcStatusError
                ? 'unavailable'
                : 'checking…'}
        </div>
        {btcAddressError && (
          <div data-testid="testnet-btc-address-error" className="text-xs text-amber-400">
            BTC wallet not ready
          </div>
        )}
        <button
          data-testid="testnet-btc-faucet-claim"
          className="btn-secondary text-xs"
          onClick={claimBtc}
          disabled={btcBusy || !config.btcFaucetUrl || !btcAddress}
        >
          {btcBusy ? 'Claiming…' : 'Get test BTC'}
        </button>
        {btcClaim && (
          <p data-testid="testnet-btc-faucet-result" className="text-xs text-emerald-400 break-all">
            Claimed {formatBtc(btcClaim.amount_satoshis)} · txid {btcClaim.txid} · block {btcClaim.block_height}
          </p>
        )}
        {btcClaimError && (
          <p data-testid="testnet-btc-faucet-error" className="text-xs text-red-400">{btcClaimError}</p>
        )}
      </div>
    </div>
  )
}
