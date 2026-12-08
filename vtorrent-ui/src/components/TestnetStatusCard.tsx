import { useEffect, useState } from 'react'
import { formatVTR } from '../hooks/useWallet'
import {
  requestTestnetFaucet,
  testnetFaucetStatus,
  type NodeInfo,
  type TestnetFaucetClaim,
  type TestnetFaucetStatus,
} from '../hooks/useNode'
import type { TestnetConfig } from '../hooks/useTestnetConfig'

interface TestnetStatusCardProps {
  network: string
  config: TestnetConfig
  node: NodeInfo | null
  defaultAddress: string | null
}

export default function TestnetStatusCard({
  network,
  config,
  node,
  defaultAddress,
}: TestnetStatusCardProps) {
  const [status, setStatus] = useState<TestnetFaucetStatus | null>(null)
  const [statusError, setStatusError] = useState<string | null>(null)
  const [claim, setClaim] = useState<TestnetFaucetClaim | null>(null)
  const [claimError, setClaimError] = useState<string | null>(null)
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

  if (network !== 'testnet') return null

  const claimDrip = async () => {
    if (!config.faucetUrl || !defaultAddress) return
    setBusy(true)
    setClaim(null)
    setClaimError(null)
    try {
      const result = await requestTestnetFaucet(config.faucetUrl, defaultAddress)
      setClaim(result)
    } catch (reason: unknown) {
      setClaimError(reason instanceof Error ? reason.message : String(reason))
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
        Faucet: {status ? `${drip} per claim · ${status.global_remaining} claims left today` : statusError ? 'unavailable' : 'checking…'}
      </div>
      <div className="text-xs text-slate-400">Reset: {reset}</div>
      <button
        data-testid="testnet-faucet-claim"
        className="btn-secondary text-xs"
        onClick={claimDrip}
        disabled={busy || !config.faucetUrl || !defaultAddress}
      >
        {busy ? 'Claiming…' : 'Get test VTR'}
      </button>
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
