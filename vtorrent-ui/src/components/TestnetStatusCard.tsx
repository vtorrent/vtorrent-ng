import { useEffect, useState } from 'react'
import { formatInvokeError } from '../api'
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

  if (network !== 'testnet') return null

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
    </div>
  )
}
