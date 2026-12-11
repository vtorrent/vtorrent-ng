import { useState } from 'react'
import { AlertCircle, CheckCircle, RadioTower, RefreshCw } from 'lucide-react'
import { formatInvokeError } from '../api'
import {
  startLocalTracker,
  stopLocalTracker,
  useLocalTracker,
} from '../hooks/useNode'

function joinBindAddress(host: string, port: string): string {
  const address = host.trim() || '127.0.0.1'
  const portValue = port.trim() || '0'
  if (address.includes(':') && !address.startsWith('[')) {
    return `[${address}]:${portValue}`
  }
  return `${address}:${portValue}`
}

function splitBindAddress(bind: string): { host: string; port: string } {
  const index = bind.lastIndexOf(':')
  if (index <= 0) return { host: '127.0.0.1', port: '0' }
  const host = bind.slice(0, index).replace(/^\[|\]$/g, '')
  const port = bind.slice(index + 1)
  return { host: host || '127.0.0.1', port: port || '0' }
}

export default function LocalTrackerPanel() {
  const { data: tracker, loading, error, refresh } = useLocalTracker(5_000)
  const [hostDraft, setHostDraft] = useState<string | null>(null)
  const [portDraft, setPortDraft] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [actionError, setActionError] = useState('')

  const host = hostDraft ?? (tracker ? splitBindAddress(tracker.bindAddress).host : '127.0.0.1')
  const port = portDraft ?? (tracker ? splitBindAddress(tracker.bindAddress).port : '0')

  const start = async () => {
    setBusy(true)
    setActionError('')
    try {
      await startLocalTracker(joinBindAddress(host, port))
      refresh()
    } catch (err) {
      setActionError(formatInvokeError(err, 'Could not start the local tracker'))
    } finally {
      setBusy(false)
    }
  }

  const stop = async () => {
    setBusy(true)
    setActionError('')
    try {
      await stopLocalTracker()
      refresh()
    } catch (err) {
      setActionError(formatInvokeError(err, 'Could not stop the local tracker'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="card space-y-3">
      <h2 className="text-sm font-medium text-gray-300 flex items-center gap-2">
        <RadioTower size={15} className="text-vtorrent-400" /> Local tracker
      </h2>
      <p className="text-xs text-gray-400">
        Run the bundled HTTP tracker for local swarms. It binds loopback only,
        uses no authentication, and keeps all state in memory. Port 0 picks a
        free port.
      </p>

      <div className="grid gap-3 sm:grid-cols-3">
        <div className="sm:col-span-2">
          <label htmlFor="tracker-host" className="label">Bind address</label>
          <input
            id="tracker-host"
            data-testid="tracker-host"
            className="input-field font-mono text-xs"
            value={host}
            onChange={event => setHostDraft(event.target.value)}
            placeholder="127.0.0.1"
            disabled={busy || tracker?.running}
          />
        </div>
        <div>
          <label htmlFor="tracker-port" className="label">Port</label>
          <input
            id="tracker-port"
            data-testid="tracker-port"
            className="input-field font-mono text-xs"
            inputMode="numeric"
            value={port}
            onChange={event => setPortDraft(event.target.value.replace(/[^\d]/g, ''))}
            placeholder="0"
            disabled={busy || tracker?.running}
          />
        </div>
      </div>

      <div className="flex items-center gap-2">
        {tracker?.running ? (
          <button
            type="button"
            data-testid="tracker-stop"
            className="btn-secondary text-xs"
            onClick={stop}
            disabled={busy}
          >
            {busy ? 'Stopping…' : 'Stop tracker'}
          </button>
        ) : (
          <button
            type="button"
            data-testid="tracker-start"
            className="btn-primary text-xs flex items-center gap-2"
            onClick={start}
            disabled={busy}
          >
            {busy && <RefreshCw size={13} className="animate-spin" />}
            {busy ? 'Starting…' : 'Start tracker'}
          </button>
        )}
        <button
          type="button"
          className="p-2 rounded-lg text-gray-400 hover:text-gray-300 hover:bg-navy-800"
          onClick={refresh}
          title="Refresh tracker status"
          aria-label="Refresh tracker status"
        >
          <RefreshCw size={13} className={loading ? 'animate-spin' : ''} />
        </button>
      </div>

      <div className="text-xs" data-testid="tracker-status">
        {tracker?.running ? (
          <div className="space-y-1">
            <p className="text-emerald-400 flex items-center gap-1.5">
              <CheckCircle size={12} /> Running on {tracker.boundAddress}
            </p>
            <p className="font-mono text-gray-300 break-all">
              announce: {tracker.announceUrl}
            </p>
            <p className="font-mono text-gray-300 break-all">
              scrape: {tracker.scrapeUrl}
            </p>
          </div>
        ) : (
          <p className="text-gray-400">Stopped</p>
        )}
      </div>

      {actionError && (
        <p className="text-xs text-red-400 flex items-center gap-1.5" role="alert">
          <AlertCircle size={12} /> {actionError}
        </p>
      )}
      {error && <p className="text-xs text-red-400">{error}</p>}
    </div>
  )
}
