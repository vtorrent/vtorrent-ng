import { AlertCircle, CheckCircle, Clock, Coins, Info, RefreshCw } from 'lucide-react'
import { formatVTR } from '../../hooks/useWallet'
import { useStakeHealth, type StakeHealthUtxo } from '../../hooks/useNode'

function formatAge(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds > 100 * 365 * 86400) return 'no limit'
  if (seconds <= 0) return '0m'
  if (seconds < 60) return `${Math.floor(seconds)}s`
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h ${Math.floor((seconds % 3600) / 60)}m`
  return `${Math.floor(seconds / 86400)}d ${Math.floor((seconds % 86400) / 3600)}h`
}

function formatDuration(seconds: number | null | undefined): string {
  if (seconds == null || seconds <= 0) return '—'
  return formatAge(seconds)
}

function shortTxid(txid: string): string {
  return `${txid.slice(0, 10)}…${txid.slice(-6)}`
}

function StatusBadge({ status }: { status: string }) {
  if (status === 'eligible') {
    return (
      <span className="inline-flex items-center gap-1 rounded-full bg-emerald-900/30 px-2 py-0.5 text-[11px] font-medium text-emerald-300">
        <CheckCircle size={10} /> Eligible
      </span>
    )
  }
  if (status === 'immature') {
    return (
      <span className="inline-flex items-center gap-1 rounded-full bg-amber-900/30 px-2 py-0.5 text-[11px] font-medium text-amber-300">
        <Clock size={10} /> Immature
      </span>
    )
  }
  if (status === 'expired') {
    return (
      <span className="inline-flex items-center gap-1 rounded-full bg-red-900/30 px-2 py-0.5 text-[11px] font-medium text-red-300">
        <AlertCircle size={10} /> Expired
      </span>
    )
  }
  return (
    <span className="inline-flex items-center gap-1 rounded-full bg-slate-700/50 px-2 py-0.5 text-[11px] font-medium text-slate-300">
      <AlertCircle size={10} /> Dust
    </span>
  )
}

function UtxoRow({ utxo }: { utxo: StakeHealthUtxo }) {
  return (
    <tr>
      <td className="px-3 py-2 font-mono text-xs text-slate-400" title={`${utxo.txid}:${utxo.vout}`}>
        {shortTxid(utxo.txid)}:{utxo.vout}
      </td>
      <td className="px-3 py-2 whitespace-nowrap text-right font-mono text-xs text-slate-200">
        {formatVTR(utxo.valueSats)}
      </td>
      <td className="px-3 py-2 whitespace-nowrap text-xs text-slate-300">
        {formatAge(utxo.coinAgeSeconds)}
      </td>
      <td className="px-3 py-2 whitespace-nowrap">
        <StatusBadge status={utxo.status} />
      </td>
      <td className="px-3 py-2 whitespace-nowrap text-xs text-slate-400">
        {utxo.secondsUntilEligible != null
          ? `in ${formatDuration(utxo.secondsUntilEligible)}`
          : '—'}
      </td>
    </tr>
  )
}

interface StakeHealthPanelProps {
  address?: string
}

export default function StakeHealthPanel({ address }: StakeHealthPanelProps) {
  const { data: health, loading, error, refresh } = useStakeHealth(address)

  return (
    <section
      className="bg-navy-900/40 border border-vtorrent-900/20 rounded-xl p-5 space-y-4"
      aria-labelledby="stake-health-heading"
    >
      <div className="flex items-start justify-between gap-3">
        <div>
          <h2
            id="stake-health-heading"
            className="text-sm font-medium text-gray-300 flex items-center gap-2"
          >
            <Coins size={15} className="text-vtorrent-400" /> Stake health
          </h2>
          <p className="text-xs text-gray-400 mt-1">
            UTXO maturity, coin age, dust exposure, and consolidation guidance for{' '}
            {health?.address ?? address ?? 'the staking address'}.
          </p>
        </div>
        <button
          type="button"
          onClick={refresh}
          disabled={loading}
          className="p-1.5 rounded-lg text-gray-400 hover:text-gray-200 hover:bg-navy-800/60 transition-all"
          title="Refresh stake health"
          aria-label="Refresh stake health"
        >
          <RefreshCw size={14} className={loading ? 'animate-spin' : ''} />
        </button>
      </div>

      {error && (
        <div className="flex items-center gap-2 rounded-lg border border-red-800/30 bg-red-900/20 px-3 py-2 text-xs text-red-300">
          <AlertCircle size={13} /> Could not load stake health: {error}
        </div>
      )}

      {loading && !health && (
        <div className="flex items-center gap-2 text-xs text-gray-400">
          <RefreshCw size={12} className="animate-spin" /> Loading stake health…
        </div>
      )}

      {health && (
        <>
          <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
            <div className="rounded-lg border border-vtorrent-900/30 bg-navy-900/30 p-3">
              <div className="text-[11px] uppercase tracking-wide text-gray-400">Total staked</div>
              <div className="text-sm font-mono text-gray-100 mt-1">
                {formatVTR(health.totalStakingSats)}
              </div>
              <div className="text-[11px] text-gray-500 mt-0.5">
                {health.utxos.length} UTXO(s)
              </div>
            </div>
            <div className="rounded-lg border border-emerald-900/30 bg-emerald-900/10 p-3">
              <div className="text-[11px] uppercase tracking-wide text-gray-400">
                Effective weight
              </div>
              <div className="text-sm font-mono text-emerald-300 mt-1">
                {formatVTR(health.effectiveStakeWeightSats)}
              </div>
              <div className="text-[11px] text-gray-400 mt-0.5">
                {(health.eligibleFraction * 100).toFixed(1)}% eligible · {health.eligibleUtxos}{' '}
                UTXO(s)
              </div>
            </div>
            <div className="rounded-lg border border-amber-900/30 bg-amber-900/10 p-3">
              <div className="text-[11px] uppercase tracking-wide text-gray-400">
                Immature / expired
              </div>
              <div className="text-sm font-mono text-amber-300 mt-1">
                {formatVTR(health.immatureSats)}
              </div>
              <div className="text-[11px] text-gray-400 mt-0.5">
                {health.immatureUtxos} immature
                {health.nextMaturityInSeconds != null
                  ? ` · next ${formatDuration(health.nextMaturityInSeconds)}`
                  : ''}
                {' · '}
                {health.expiredUtxos} expired
              </div>
            </div>
            <div className="rounded-lg border border-slate-700/60 bg-slate-900/30 p-3">
              <div className="text-[11px] uppercase tracking-wide text-gray-400">Dust UTXOs</div>
              <div className="text-sm font-mono text-slate-200 mt-1">
                {health.dustUtxos} · {formatVTR(health.dustSats)}
              </div>
              <div className="text-[11px] text-gray-500 mt-0.5">
                below {formatVTR(health.minStakeAmountSats)} minimum
              </div>
            </div>
          </div>

          {health.utxos.length === 0 ? (
            <div className="rounded-lg border border-vtorrent-900/20 px-3 py-4 text-xs text-gray-400">
              No staking UTXOs found for this address yet.
            </div>
          ) : (
            <div className="overflow-x-auto rounded-lg border border-vtorrent-900/20">
              <table className="w-full text-left text-xs">
                <thead className="bg-navy-900/60 text-gray-400">
                  <tr>
                    <th className="px-3 py-2 font-medium">Outpoint</th>
                    <th className="px-3 py-2 font-medium text-right">Value</th>
                    <th className="px-3 py-2 font-medium">Coin age</th>
                    <th className="px-3 py-2 font-medium">Status</th>
                    <th className="px-3 py-2 font-medium">Next eligible</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-vtorrent-900/20">
                  {health.utxos.map(utxo => (
                    <UtxoRow key={`${utxo.txid}:${utxo.vout}`} utxo={utxo} />
                  ))}
                </tbody>
              </table>
            </div>
          )}

          <div
            className={`rounded-lg border p-3 space-y-2 ${
              health.consolidation.recommended
                ? 'border-amber-600/40 bg-amber-900/10'
                : 'border-vtorrent-900/20 bg-navy-900/30'
            }`}
            data-testid="consolidation-guidance"
          >
            <div className="flex items-center gap-2 text-xs font-medium text-gray-200">
              <Info size={13} className="text-amber-400" />
              {health.consolidation.recommended
                ? 'Consolidation recommended'
                : 'Consolidation guidance'}
            </div>
            <p className="text-xs text-gray-300">{health.consolidation.reason}</p>
            <div className="space-y-1 text-[11px] text-gray-400">
              <p>{health.consolidation.timingGuidance}</p>
              <p>{health.consolidation.feeGuidance}</p>
              <p>{health.consolidation.privacyGuidance}</p>
              <p className="text-gray-500">
                Minimum useful output: {formatVTR(health.consolidation.minOutputSats)} · stake
                maturity window {formatAge(health.minStakeAgeSeconds)} to{' '}
                {formatAge(health.maxStakeAgeSeconds)}
              </p>
            </div>
          </div>
        </>
      )}
    </section>
  )
}
