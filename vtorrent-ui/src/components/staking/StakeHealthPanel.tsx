import { useEffect, useState } from 'react'
import { AlertCircle, CheckCircle, Clock, Coins, Info, RefreshCw } from 'lucide-react'
import { describeError, isTauri } from '../../api'
import { formatVTR } from '../../hooks/useWallet'
import {
  consolidateDust,
  getConsolidationPolicy,
  quoteConsolidation,
  setConsolidationPolicy,
  useStakeHealth,
  type ConsolidationPolicy,
  type ConsolidationQuote,
  type StakeHealthUtxo,
} from '../../hooks/useNode'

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

function clampInteger(value: string, min: number, max: number): number {
  const parsed = Number(value)
  if (!Number.isFinite(parsed)) return min
  return Math.min(max, Math.max(min, Math.trunc(parsed)))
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
  onConsolidated?: () => void
}

export default function StakeHealthPanel({ address, onConsolidated }: StakeHealthPanelProps) {
  const { data: health, loading, error, refresh } = useStakeHealth(address)
  const [quote, setQuote] = useState<ConsolidationQuote | null>(null)
  const [quoteLoading, setQuoteLoading] = useState(false)
  const [consolidating, setConsolidating] = useState(false)
  const [consolidationError, setConsolidationError] = useState<string | null>(null)
  const [consolidationTxid, setConsolidationTxid] = useState<string | null>(null)
  const [consented, setConsented] = useState(false)
  const [passphrase, setPassphrase] = useState('')
  const [otpCode, setOtpCode] = useState('')
  const [policy, setPolicy] = useState<ConsolidationPolicy | null>(null)
  const [policyDraft, setPolicyDraft] = useState<ConsolidationPolicy | null>(null)
  const [policyBusy, setPolicyBusy] = useState(false)
  const [policyError, setPolicyError] = useState<string | null>(null)
  const [policyMessage, setPolicyMessage] = useState<string | null>(null)
  const [freshAddress, setFreshAddress] = useState(false)

  useEffect(() => {
    let cancelled = false
    getConsolidationPolicy()
      .then(loaded => {
        if (cancelled) return
        setPolicy(loaded)
        setPolicyDraft(loaded)
        setFreshAddress(loaded.freshAddress && isTauri())
      })
      .catch(() => {
        /* Policy is optional; consolidate still works without it. */
      })
    return () => {
      cancelled = true
    }
  }, [])

  const savePolicy = async () => {
    if (!policyDraft) return
    setPolicyBusy(true)
    setPolicyError(null)
    setPolicyMessage(null)
    try {
      const saved = await setConsolidationPolicy(policyDraft)
      setPolicy(saved)
      setPolicyDraft(saved)
      setFreshAddress(saved.freshAddress && isTauri())
      setPolicyMessage('Consolidation proposal policy saved. Nothing is sent automatically.')
    } catch (reason: unknown) {
      setPolicyError(describeError(reason, 'Could not save consolidation policy'))
    } finally {
      setPolicyBusy(false)
    }
  }

  const loadQuote = async () => {
    setQuoteLoading(true)
    setConsolidationError(null)
    setConsolidationTxid(null)
    setConsented(false)
    setPassphrase('')
    setOtpCode('')
    try {
      setQuote(
        await quoteConsolidation({
          freshAddress: isTauri() ? freshAddress : false,
        })
      )
    } catch (reason: unknown) {
      setQuote(null)
      setConsolidationError(describeError(reason, 'Could not prepare consolidation'))
    } finally {
      setQuoteLoading(false)
    }
  }

  const confirmConsolidation = async () => {
    if (!quote || !quote.meetsMinimum || !consented || !passphrase.trim()) return
    setConsolidating(true)
    setConsolidationError(null)
    try {
      const result = await consolidateDust({
        quoteId: quote.quoteId,
        passphrase,
        otpCode: otpCode.trim() || undefined,
        confirm: true,
      })
      setConsolidationTxid(result.txid)
      setQuote(null)
      setPassphrase('')
      setOtpCode('')
      setConsented(false)
      refresh()
      onConsolidated?.()
    } catch (reason: unknown) {
      setConsolidationError(describeError(reason, 'Could not consolidate dust UTXOs'))
    } finally {
      setConsolidating(false)
    }
  }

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

            {policy?.enabled && health.dustUtxos >= policy.minDustUtxos && (
              <div
                data-testid="consolidation-policy-proposal"
                className="rounded-lg border border-amber-700/40 bg-amber-900/10 px-3 py-2 text-xs text-amber-200"
              >
                Consolidation policy threshold met: {health.dustUtxos} dust UTXO(s) at or above
                the {policy.minDustUtxos}-UTXO threshold. Preview consolidation below; nothing
                is sent automatically.
              </div>
            )}

            {policyDraft && (
              <div className="border-t border-vtorrent-900/20 pt-3 space-y-2">
                <div className="text-xs font-medium text-gray-300">
                  Consolidation proposal policy
                </div>
                <p className="text-[11px] text-gray-400">
                  Local preference only. Enabled policies propose a preview when the threshold
                  is met and never sign or broadcast automatically.
                </p>
                <div className="flex flex-wrap items-center gap-3 text-[11px] text-gray-300">
                  <label className="flex items-center gap-1.5">
                    <input
                      type="checkbox"
                      checked={policyDraft.enabled}
                      onChange={event =>
                        setPolicyDraft({ ...policyDraft, enabled: event.target.checked })
                      }
                      disabled={policyBusy}
                    />
                    Suggest consolidation when dust threshold is met
                  </label>
                  <label className="flex items-center gap-1.5">
                    Minimum dust UTXOs
                    <input
                      type="number"
                      min={1}
                      max={256}
                      className="input-field w-20 text-xs"
                      value={policyDraft.minDustUtxos}
                      onChange={event =>
                        setPolicyDraft({
                          ...policyDraft,
                          minDustUtxos: clampInteger(event.target.value, 1, 256),
                        })
                      }
                      disabled={policyBusy}
                    />
                  </label>
                  <label className="flex items-center gap-1.5">
                    Max fee rate (sat/vbyte)
                    <input
                      type="number"
                      min={1}
                      className="input-field w-20 text-xs"
                      value={policyDraft.maxFeeRate}
                      onChange={event =>
                        setPolicyDraft({
                          ...policyDraft,
                          maxFeeRate: clampInteger(event.target.value, 1, 10000),
                        })
                      }
                      disabled={policyBusy}
                    />
                  </label>
                  {isTauri() && (
                    <label className="flex items-center gap-1.5">
                      <input
                        type="checkbox"
                        checked={policyDraft.freshAddress}
                        onChange={event =>
                          setPolicyDraft({
                            ...policyDraft,
                            freshAddress: event.target.checked,
                          })
                        }
                        disabled={policyBusy}
                      />
                      Use a fresh receive address by default
                    </label>
                  )}
                  <button
                    type="button"
                    className="btn-secondary text-xs"
                    onClick={() => void savePolicy()}
                    disabled={policyBusy}
                  >
                    {policyBusy ? 'Saving…' : 'Save policy'}
                  </button>
                </div>
                {policyError && <p className="text-xs text-red-400">{policyError}</p>}
                {policyMessage && <p className="text-xs text-emerald-400">{policyMessage}</p>}
              </div>
            )}

            {health.dustUtxos > 0 && (
              <div className="border-t border-vtorrent-900/20 pt-3 space-y-3">
                <div className="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    className="btn-secondary text-xs"
                    onClick={() => void loadQuote()}
                    disabled={quoteLoading || consolidating}
                  >
                    {quoteLoading ? 'Preparing quote…' : 'Preview dust consolidation'}
                  </button>
                  {isTauri() && (
                    <label className="flex items-center gap-1.5 text-[11px] text-gray-300">
                      <input
                        type="checkbox"
                        checked={freshAddress}
                        onChange={event => setFreshAddress(event.target.checked)}
                        disabled={quoteLoading || consolidating}
                      />
                      Send consolidated output to a fresh address
                    </label>
                  )}
                  <span className="text-[11px] text-gray-500">
                    Nothing is signed or sent until you confirm below.
                  </span>
                </div>

                {consolidationError && (
                  <div className="rounded-lg border border-red-800/30 bg-red-900/20 px-3 py-2 text-xs text-red-300">
                    {consolidationError}
                  </div>
                )}
                {consolidationTxid && (
                  <div
                    className="rounded-lg border border-emerald-800/30 bg-emerald-900/20 px-3 py-2 text-xs text-emerald-300"
                    data-testid="consolidation-success"
                  >
                    Dust consolidated in transaction{' '}
                    <span className="font-mono break-all">{consolidationTxid}</span>
                  </div>
                )}

                {quote && (
                  <div className="rounded-lg border border-vtorrent-900/30 bg-navy-900/40 p-3 space-y-3">
                    <div className="text-xs text-gray-300 space-y-1">
                      <p>
                        {quote.inputCount} dust input(s) · {formatVTR(quote.inputSats)} →{' '}
                        {formatVTR(quote.outputSats)} output
                      </p>
                      <p className="text-gray-400">
                        Fee {formatVTR(quote.feeSats)} ({quote.feeRate} sat/byte) · destination{' '}
                        <span className="font-mono break-all">{quote.destination}</span>
                      </p>
                    </div>
                    {policy?.enabled && quote.feeRate > policy.maxFeeRate && (
                      <div
                        data-testid="consolidation-policy-fee-warning"
                        className="rounded border border-amber-800/30 bg-amber-900/20 px-2 py-1.5 text-[11px] text-amber-300"
                      >
                        Fee rate {quote.feeRate} sat/vbyte exceeds the policy maximum of{' '}
                        {policy.maxFeeRate} sat/vbyte.
                      </div>
                    )}
                    {!quote.meetsMinimum && (
                      <div className="rounded border border-red-800/30 bg-red-900/20 px-2 py-1.5 text-[11px] text-red-300">
                        {quote.warning ??
                          `Output is below the ${formatVTR(quote.minStakeAmountSats)} minimum stake amount.`}
                      </div>
                    )}
                    <label className="flex items-start gap-2 text-[11px] text-gray-400">
                      <input
                        type="checkbox"
                        checked={consented}
                        onChange={event => setConsented(event.target.checked)}
                        disabled={!quote.meetsMinimum || consolidating}
                      />
                      I understand consolidation resets coin age for the merged coins, costs a fee,
                      and links these UTXOs on-chain.
                    </label>
                    <div className="flex flex-wrap gap-2">
                      <input
                        type="password"
                        aria-label="Consolidation wallet passphrase"
                        placeholder="Wallet passphrase"
                        className="input-field text-xs"
                        value={passphrase}
                        onChange={event => setPassphrase(event.target.value)}
                        disabled={consolidating}
                      />
                      <input
                        type="text"
                        inputMode="numeric"
                        aria-label="Consolidation 2FA code"
                        placeholder="2FA code (if enabled)"
                        className="input-field text-xs"
                        value={otpCode}
                        onChange={event => setOtpCode(event.target.value)}
                        disabled={consolidating}
                      />
                      <button
                        type="button"
                        className="btn-primary text-xs"
                        onClick={() => void confirmConsolidation()}
                        disabled={
                          !quote.meetsMinimum ||
                          !consented ||
                          !passphrase.trim() ||
                          consolidating
                        }
                      >
                        {consolidating ? 'Consolidating…' : 'Consolidate dust'}
                      </button>
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        </>
      )}
    </section>
  )
}
