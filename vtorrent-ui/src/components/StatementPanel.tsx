import { useEffect, useState } from 'react'
import { CalendarDays, Download, FileText, RefreshCw } from 'lucide-react'
import { describeError } from '../api'
import { formatVTR } from '../hooks/useWallet'
import { exportWalletStatement, getWalletStatement, type WalletStatement } from '../hooks/useNode'
import { saveWalletStatementFile, type WalletStatementFormat } from '../utils/walletStatement'

type PeriodPreset = 'month' | 'quarter' | 'year' | 'all'

function isoDateUtc(date: Date): string {
  return date.toISOString().slice(0, 10)
}

function presetRange(preset: PeriodPreset): { from: string; to: string } {
  if (preset === 'all') return { from: '', to: '' }
  const now = new Date()
  const to = isoDateUtc(now)
  const start = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), 1))
  if (preset === 'quarter') {
    start.setUTCMonth(Math.floor(now.getUTCMonth() / 3) * 3)
  } else if (preset === 'year') {
    start.setUTCMonth(0)
  }
  return { from: isoDateUtc(start), to }
}

function utcDayStart(value: string): number | undefined {
  if (!value) return undefined
  const ms = Date.parse(`${value}T00:00:00Z`)
  return Number.isFinite(ms) ? Math.floor(ms / 1000) : undefined
}

function utcDayEnd(value: string): number | undefined {
  if (!value) return undefined
  const ms = Date.parse(`${value}T23:59:59Z`)
  return Number.isFinite(ms) ? Math.floor(ms / 1000) : undefined
}

export default function StatementPanel() {
  const [from, setFrom] = useState(() => presetRange('month').from)
  const [to, setTo] = useState(() => presetRange('month').to)
  const [includeNotes, setIncludeNotes] = useState(false)
  const [statement, setStatement] = useState<WalletStatement | null>(null)
  const [loading, setLoading] = useState(false)
  const [exporting, setExporting] = useState<WalletStatementFormat | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [reloadTick, setReloadTick] = useState(0)

  const fromTs = utcDayStart(from)
  const toTs = utcDayEnd(to)
  const invalidRange = fromTs != null && toTs != null && fromTs > toTs

  useEffect(() => {
    let cancelled = false
    if (invalidRange) {
      return () => {
        cancelled = true
      }
    }
    const load = async () => {
      setLoading(true)
      setError(null)
      try {
        const result = await getWalletStatement({ from: fromTs, to: toTs, includeNotes })
        if (!cancelled) setStatement(result)
      } catch (reason: unknown) {
        if (!cancelled) setError(describeError(reason, 'Could not load statement'))
      } finally {
        if (!cancelled) setLoading(false)
      }
    }
    void load()
    return () => {
      cancelled = true
    }
  }, [fromTs, toTs, includeNotes, reloadTick, invalidRange])

  const displayError = invalidRange
    ? 'Start date must be on or before end date.'
    : error

  const applyPreset = (preset: PeriodPreset) => {
    const range = presetRange(preset)
    setFrom(range.from)
    setTo(range.to)
  }

  const exportStatement = async (format: WalletStatementFormat) => {
    if (!statement) return
    setExporting(format)
    setError(null)
    try {
      await saveWalletStatementFile(
        { from: fromTs, to: toTs, includeNotes, format },
        () => exportWalletStatement({ from: fromTs, to: toTs, includeNotes, format })
      )
    } catch (reason: unknown) {
      setError(describeError(reason, `Could not export statement as ${format.toUpperCase()}`))
    } finally {
      setExporting(null)
    }
  }

  return (
    <section className="card space-y-4" aria-labelledby="statement-heading">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2
            id="statement-heading"
            className="text-sm font-semibold text-slate-200 flex items-center gap-2"
          >
            <FileText size={16} className="text-sky-400" /> Period statement
          </h2>
          <p className="text-xs text-slate-400 mt-1">
            Opening and closing balances, flows, fees, and earnings by category for a date range
            (UTC days, inclusive).
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            className="btn-secondary text-xs"
            onClick={() => void exportStatement('csv')}
            disabled={!statement || exporting !== null}
          >
            <Download size={13} /> {exporting === 'csv' ? 'Exporting…' : 'Export CSV'}
          </button>
          <button
            type="button"
            className="btn-secondary text-xs"
            onClick={() => void exportStatement('json')}
            disabled={!statement || exporting !== null}
          >
            <Download size={13} /> {exporting === 'json' ? 'Exporting…' : 'Export JSON'}
          </button>
          <button
            type="button"
            className="btn-secondary text-xs"
            onClick={() => setReloadTick(tick => tick + 1)}
            disabled={loading}
            aria-label="Refresh statement"
          >
            <RefreshCw size={13} className={loading ? 'animate-spin' : ''} />
          </button>
        </div>
      </div>

      <div className="flex flex-wrap items-end gap-3">
        <div>
          <span className="block text-xs text-slate-400 mb-1.5">Preset</span>
          <div className="flex rounded-lg overflow-hidden border border-slate-700">
            {(['month', 'quarter', 'year', 'all'] as const).map(preset => (
              <button
                key={preset}
                type="button"
                onClick={() => applyPreset(preset)}
                className="px-3 py-1.5 text-xs text-slate-300 hover:text-slate-100 hover:bg-slate-700/40 capitalize"
              >
                {preset}
              </button>
            ))}
          </div>
        </div>
        <div>
          <label htmlFor="statement-from" className="block text-xs text-slate-400 mb-1.5">
            From (UTC)
          </label>
          <input
            id="statement-from"
            type="date"
            className="input-field text-xs"
            value={from}
            onChange={event => setFrom(event.target.value)}
          />
        </div>
        <div>
          <label htmlFor="statement-to" className="block text-xs text-slate-400 mb-1.5">
            To (UTC)
          </label>
          <input
            id="statement-to"
            type="date"
            className="input-field text-xs"
            value={to}
            onChange={event => setTo(event.target.value)}
          />
        </div>
        <label className="flex items-center gap-2 text-xs text-slate-400 pb-2">
          <input
            type="checkbox"
            checked={includeNotes}
            onChange={event => setIncludeNotes(event.target.checked)}
          />
          Include local transaction notes
        </label>
      </div>

      <p className="text-xs text-slate-400 flex items-start gap-1.5">
        <CalendarDays size={13} className="mt-0.5 flex-shrink-0" />
        Statement exports include full financial history. Treat files as sensitive; local notes are
        omitted unless you opt in.
      </p>

      {displayError && (
        <div className="rounded-lg border border-red-500/40 bg-red-900/20 px-3 py-2 text-xs text-red-300">
          {displayError}
        </div>
      )}

      {loading && !statement && !invalidRange && (
        <div className="text-xs text-slate-400 flex items-center gap-2">
          <RefreshCw size={12} className="animate-spin" /> Loading statement…
        </div>
      )}

      {statement && !invalidRange && (
        <>
          <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-400">
            <span>
              {statement.from == null && statement.to == null
                ? 'All available history'
                : `${statement.from == null ? 'Beginning' : new Date(statement.from * 1000).toISOString().slice(0, 10)} to ${statement.to == null ? 'now' : new Date(statement.to * 1000).toISOString().slice(0, 10)}`}
              {' · '}as of block {statement.asOfHeight}
            </span>
            <span>{statement.transactions.length} transaction(s)</span>
          </div>

          {statement.historyTruncated && (
            <div className="rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-200">
              History is incomplete: this statement covers the available block bodies from height{' '}
              {statement.scanFromHeight}; older or unavailable blocks are not included.
            </div>
          )}

          <div className="grid grid-cols-2 md:grid-cols-5 gap-3">
            <div className="rounded-lg border border-slate-700/70 bg-slate-900/30 p-3">
              <div className="text-[11px] uppercase tracking-wide text-slate-400">Opening</div>
              <div className="text-sm font-mono text-slate-200 mt-1">
                {formatVTR(statement.openingBalanceSats)}
              </div>
            </div>
            <div className="rounded-lg border border-slate-700/70 bg-slate-900/30 p-3">
              <div className="text-[11px] uppercase tracking-wide text-slate-400">Closing</div>
              <div className="text-sm font-mono text-slate-200 mt-1">
                {formatVTR(statement.closingBalanceSats)}
              </div>
            </div>
            <div className="rounded-lg border border-slate-700/70 bg-slate-900/30 p-3">
              <div className="text-[11px] uppercase tracking-wide text-slate-400">Total in</div>
              <div className="text-sm font-mono text-emerald-300 mt-1">
                {formatVTR(statement.totalInSats)}
              </div>
            </div>
            <div className="rounded-lg border border-slate-700/70 bg-slate-900/30 p-3">
              <div className="text-[11px] uppercase tracking-wide text-slate-400">Total out</div>
              <div className="text-sm font-mono text-red-300 mt-1">
                {formatVTR(statement.totalOutSats)}
              </div>
            </div>
            <div className="rounded-lg border border-slate-700/70 bg-slate-900/30 p-3">
              <div className="text-[11px] uppercase tracking-wide text-slate-400">Fees</div>
              <div className="text-sm font-mono text-slate-200 mt-1">
                {formatVTR(statement.totalFeesSats)}
              </div>
            </div>
          </div>

          <div className="grid grid-cols-1 md:grid-cols-3 gap-3 text-xs">
            <div className="rounded-lg border border-slate-700/70 p-3">
              <div className="text-slate-400 uppercase tracking-wide text-[11px]">Staking</div>
              <div className="text-slate-200 font-mono mt-1">
                {formatVTR(statement.earnings.staking.rewardsSats)}
              </div>
              <div className="text-slate-400 mt-0.5">
                {statement.earnings.staking.blocks} reward block(s)
              </div>
            </div>
            <div className="rounded-lg border border-slate-700/70 p-3">
              <div className="text-slate-400 uppercase tracking-wide text-[11px]">Torrents</div>
              <div className="text-slate-200 font-mono mt-1">
                {formatVTR(statement.earnings.torrents.earnedSats)}
              </div>
              <div className="text-slate-400 mt-0.5">
                earned · paid {formatVTR(statement.earnings.torrents.paidSats)}
              </div>
            </div>
            <div className="rounded-lg border border-slate-700/70 p-3">
              <div className="text-slate-400 uppercase tracking-wide text-[11px]">Swaps</div>
              <div className="text-slate-200 font-mono mt-1">
                {statement.earnings.swaps.completed} completed
              </div>
              <div className="text-slate-400 mt-0.5">
                {statement.earnings.swaps.open} open
              </div>
            </div>
          </div>

          {statement.transactions.length > 0 && (
            <div className="overflow-x-auto rounded-lg border border-slate-700/70">
              <table className="w-full text-left text-xs">
                <thead className="bg-slate-900/50 text-slate-400">
                  <tr>
                    <th className="px-3 py-2 font-medium">Date (UTC)</th>
                    <th className="px-3 py-2 font-medium">Transaction</th>
                    <th className="px-3 py-2 font-medium">Category</th>
                    <th className="px-3 py-2 font-medium text-right">Amount</th>
                    <th className="px-3 py-2 font-medium text-right">Fee</th>
                    <th className="px-3 py-2 font-medium">Counterparty / note</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-800">
                  {statement.transactions.slice(0, 100).map(tx => (
                    <tr key={tx.txid}>
                      <td className="px-3 py-2 whitespace-nowrap font-mono text-slate-300">
                        {tx.date}
                      </td>
                      <td className="px-3 py-2 max-w-[12rem] truncate font-mono text-slate-400" title={tx.txid}>
                        {tx.txid}
                      </td>
                      <td className="px-3 py-2 whitespace-nowrap text-slate-300">{tx.category}</td>
                      <td
                        className={`px-3 py-2 whitespace-nowrap text-right font-mono ${
                          tx.direction === 'out' ? 'text-red-300' : 'text-emerald-300'
                        }`}
                      >
                        {tx.direction === 'out' ? '-' : '+'}
                        {formatVTR(tx.amountSats)}
                      </td>
                      <td className="px-3 py-2 whitespace-nowrap text-right font-mono text-slate-400">
                        {formatVTR(tx.feeSats)}
                      </td>
                      <td className="px-3 py-2 text-slate-400">
                        {[tx.counterparty, tx.note].filter(Boolean).join(' · ') || '—'}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
              {statement.transactions.length > 100 && (
                <div className="px-3 py-2 text-[11px] text-slate-400 border-t border-slate-800">
                  Showing the first 100 rows; exports contain all {statement.transactions.length}{' '}
                  rows.
                </div>
              )}
            </div>
          )}
        </>
      )}
    </section>
  )
}
