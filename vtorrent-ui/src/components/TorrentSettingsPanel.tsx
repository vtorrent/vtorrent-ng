import { useState } from 'react'
import { AlertCircle, CheckCircle, Gauge, RefreshCw } from 'lucide-react'
import { formatInvokeError, isTauri } from '../api'
import { setTorrentSeeding, setTorrentSettings, type useTorrentSettings, type TorrentEncryption, type TorrentSettings } from '../hooks/useNode'

const COIN_SATS = 100_000_000

function formatVtrAmount(sats: number): string {
  return String(Number((sats / COIN_SATS).toFixed(8)))
}

function parseVtrAmount(value: string): number | null {
  const trimmed = value.trim()
  if (!trimmed) return null
  const amount = Number(trimmed)
  if (!Number.isFinite(amount) || amount < 0) return null
  return Math.round(amount * COIN_SATS)
}

export function PortMappingNotice({ mapping }: { mapping?: TorrentSettings['portMapping'] }) {
  if (!mapping?.enabled) return null
  const endpoint = mapping.mapped && mapping.externalAddress
    ? `${mapping.externalAddress}:${mapping.externalPort}`
    : null
  return (
    <p
      data-testid="port-mapping"
      className={`text-xs ${mapping.mapped ? 'text-gray-400' : 'text-amber-300'}`}
    >
      {mapping.mapped
        ? `Port mapping active at ${endpoint}.`
        : mapping.error ?? 'Searching for a UPnP/NAT-PMP gateway…'}
    </p>
  )
}

export function SettlementNotice({
  error,
  nextAttemptAt,
  failedDebts,
}: {
  error?: string | null
  nextAttemptAt?: number
  failedDebts?: number
}) {
  if (!error) return null
  const retry = nextAttemptAt ? new Date(nextAttemptAt * 1000).toLocaleString() : null
  return (
    <div
      data-testid="settlement-failure"
      className="rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-200"
    >
      <p className="font-medium">
        {failedDebts && failedDebts > 1
          ? `${failedDebts} incentive payments need attention`
          : 'Incentive settlement failed'}
      </p>
      <p className="mt-0.5 break-words">{error}</p>
      {retry && <p className="mt-0.5">Next retry around {retry}.</p>}
    </div>
  )
}

export default function TorrentSettingsPanel({
  data: settings, loading, error, refresh,
}: ReturnType<typeof useTorrentSettings>) {
  const [dirDraft, setDirDraft] = useState<string | null>(null)
  const [downloadDraft, setDownloadDraft] = useState<string | null>(null)
  const [uploadDraft, setUploadDraft] = useState<string | null>(null)
  const [ratioDraft, setRatioDraft] = useState<string | null>(null)
  const [budgetDraft, setBudgetDraft] = useState<string | null>(null)
  const [capDraft, setCapDraft] = useState<string | null>(null)
  const [encryptionDraft, setEncryptionDraft] = useState<TorrentEncryption | null>(null)
  const [mappingDraft, setMappingDraft] = useState<boolean | null>(null)
  const [saving, setSaving] = useState(false)
  const [message, setMessage] = useState('')
  const [saveError, setSaveError] = useState('')
  const [seedingBusy, setSeedingBusy] = useState(false)
  const [seedingError, setSeedingError] = useState('')

  const dirValue = dirDraft ?? settings?.downloadDir ?? ''
  const downloadValue = downloadDraft
    ?? String(Math.round((settings?.downloadLimitBytesPerSec ?? 0) / 1024))
  const uploadValue = uploadDraft
    ?? String(Math.round((settings?.uploadLimitBytesPerSec ?? 0) / 1024))
  const ratioValue = ratioDraft ?? String(settings?.seedRatioTarget ?? 0)
  const budgetValue = budgetDraft ?? formatVtrAmount(settings?.incentiveBudgetSats ?? 10 * COIN_SATS)
  const capValue = capDraft ?? formatVtrAmount(settings?.incentivePaymentCapSats ?? COIN_SATS)
  const encryptionValue = encryptionDraft ?? settings?.torrentEncryption ?? 'prefer'
  const mappingValue = mappingDraft ?? settings?.portMappingEnabled ?? true

  const toggleSeeding = async () => {
    setSeedingBusy(true)
    setSeedingError('')
    try {
      await setTorrentSeeding(!(settings?.seeding ?? false))
      refresh()
    } catch (err) {
      setSeedingError(formatInvokeError(err, 'Could not change inbound seeding'))
    } finally {
      setSeedingBusy(false)
    }
  }

  const save = async () => {
    setSaving(true)
    setMessage('')
    setSaveError('')
    const budgetSats = parseVtrAmount(budgetValue)
    const capSats = parseVtrAmount(capValue)
    if (budgetSats === null || capSats === null) {
      setSaveError('Settlement budget and cap must be positive VTR amounts')
      setSaving(false)
      return
    }
    if (capSats < 10_000) {
      setSaveError('Per-payment cap must be at least 0.0001 VTR')
      setSaving(false)
      return
    }
    if (budgetSats < capSats) {
      setSaveError('Settlement budget must be at least the per-payment cap')
      setSaving(false)
      return
    }
    try {
      const updated = await setTorrentSettings({
        downloadDir: dirValue.trim(),
        downloadLimitBytesPerSec: Math.max(0, Math.round(Number(downloadValue) * 1024)),
        uploadLimitBytesPerSec: Math.max(0, Math.round(Number(uploadValue) * 1024)),
        seedRatioTarget: Math.max(0, Number(ratioValue) || 0),
        incentiveBudgetSats: budgetSats,
        incentivePaymentCapSats: capSats,
        torrentEncryption: encryptionValue,
        portMappingEnabled: mappingValue,
      })
      setMessage('Torrent settings saved. Settlement limits apply on the next node start; encryption applies immediately.')
      setDirDraft(updated.downloadDir)
      setDownloadDraft(String(Math.round(updated.downloadLimitBytesPerSec / 1024)))
      setUploadDraft(String(Math.round(updated.uploadLimitBytesPerSec / 1024)))
      setRatioDraft(String(updated.seedRatioTarget))
      setBudgetDraft(formatVtrAmount(updated.incentiveBudgetSats))
      setCapDraft(formatVtrAmount(updated.incentivePaymentCapSats))
      setEncryptionDraft(updated.torrentEncryption)
      setMappingDraft(updated.portMappingEnabled ?? mappingValue)
      refresh()
    } catch (err) {
      setSaveError(formatInvokeError(err, 'Could not save torrent settings'))
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="card space-y-3">
      <div className="flex items-center justify-between gap-3">
        <h2 className="text-sm font-medium text-gray-300 flex items-center gap-2">
          <Gauge size={15} className="text-vtorrent-400" /> Torrent settings
        </h2>
        <button
          onClick={refresh}
          disabled={loading}
          className="p-1.5 rounded-lg text-gray-400 hover:text-gray-300 hover:bg-navy-800"
          title="Refresh torrent settings"
          aria-label="Refresh torrent settings"
        >
          <RefreshCw size={13} className={loading ? 'animate-spin' : ''} />
        </button>
      </div>

      <SettlementNotice
        error={settings?.settlementLastError}
        nextAttemptAt={settings?.settlementNextAttemptAt}
        failedDebts={settings?.settlementFailedDebts}
      />

      <div className="grid gap-3 sm:grid-cols-2">
        <div className="sm:col-span-2">
          <label htmlFor="torrent-download-dir" className="label">Download directory</label>
          <input
            id="torrent-download-dir"
            data-testid="torrent-download-dir"
            className="input-field font-mono text-xs"
            value={dirValue}
            onChange={event => setDirDraft(event.target.value)}
            placeholder="/path/to/downloads"
            disabled={saving}
          />
        </div>
        <div>
          <label htmlFor="torrent-download-limit" className="label">Download limit (KB/s)</label>
          <input
            id="torrent-download-limit"
            data-testid="torrent-download-limit"
            className="input-field font-mono text-xs"
            inputMode="numeric"
            value={downloadValue}
            onChange={event => setDownloadDraft(event.target.value.replace(/[^\d]/g, ''))}
            disabled={saving}
          />
        </div>
        <div>
          <label htmlFor="torrent-upload-limit" className="label">Upload limit (KB/s)</label>
          <input
            id="torrent-upload-limit"
            data-testid="torrent-upload-limit"
            className="input-field font-mono text-xs"
            inputMode="numeric"
            value={uploadValue}
            onChange={event => setUploadDraft(event.target.value.replace(/[^\d]/g, ''))}
            disabled={saving}
          />
        </div>
        <div>
          <label htmlFor="torrent-seed-ratio" className="label">Seed ratio target (global)</label>
          <input
            id="torrent-seed-ratio"
            data-testid="torrent-seed-ratio"
            className="input-field font-mono text-xs"
            inputMode="decimal"
            value={ratioValue}
            onChange={event => setRatioDraft(event.target.value)}
            placeholder="0 = disabled"
            disabled={saving}
          />
        </div>
        <div>
          <label htmlFor="torrent-encryption" className="label">Peer encryption</label>
          <select
            id="torrent-encryption"
            data-testid="torrent-encryption"
            className="input-field text-xs"
            value={encryptionValue}
            onChange={event => setEncryptionDraft(event.target.value as TorrentEncryption)}
            disabled={saving}
          >
            <option value="prefer">Prefer (try MSE, fall back)</option>
            <option value="require">Require (refuse plaintext)</option>
            <option value="off">Off (plaintext only)</option>
          </select>
        </div>
        <div>
          <label htmlFor="torrent-incentive-budget" className="label">Settlement budget (VTR)</label>
          <input
            id="torrent-incentive-budget"
            data-testid="torrent-incentive-budget"
            className="input-field font-mono text-xs"
            inputMode="decimal"
            value={budgetValue}
            onChange={event => setBudgetDraft(event.target.value)}
            placeholder="10"
            disabled={saving}
          />
        </div>
        <div>
          <label htmlFor="torrent-incentive-cap" className="label">Per-payment cap (VTR)</label>
          <input
            id="torrent-incentive-cap"
            data-testid="torrent-incentive-cap"
            className="input-field font-mono text-xs"
            inputMode="decimal"
            value={capValue}
            onChange={event => setCapDraft(event.target.value)}
            placeholder="1"
            disabled={saving}
          />
        </div>
        <div className="flex items-end">
          <button
            data-testid="torrent-settings-save"
            onClick={save}
            disabled={saving || !dirValue.trim()}
            className="btn-secondary text-xs"
          >
            {saving ? 'Saving…' : 'Save torrent settings'}
          </button>
        </div>
      </div>

      <p className="text-xs text-gray-400">
        0 means unlimited. The global seed ratio target stops uploads once a
        session reaches that upload/download ratio.
      </p>
      <p className="text-xs text-gray-400">
        MSE/PE obfuscates the peer wire against DPI and throttling. It uses RC4
        for client interoperability, so it is not strong confidentiality.
      </p>
      <p className="text-xs text-gray-400">
        Settlement budget and per-payment cap default to the daemon values
        (10 VTR / 1 VTR). Changes take effect the next time the node starts.
      </p>
      <PortMappingNotice mapping={settings?.portMapping} />
      {isTauri() && (
        <label className="flex items-center gap-2 text-xs text-gray-300">
          <input
            type="checkbox"
            data-testid="torrent-port-mapping-enabled"
            checked={mappingValue}
            disabled={saving}
            onChange={event => setMappingDraft(event.target.checked)}
          />
          Map my port automatically (UPnP/NAT-PMP)
        </label>
      )}
      {isTauri() && (
        <p className="text-xs text-gray-500">
          The mapping preference applies the next time inbound seeding starts.
        </p>
      )}
      <div className="flex items-center justify-between gap-3">
        <p className="text-xs text-gray-400">
          Inbound seeding: {settings ? (settings.seeding ? `on (${settings.seededTorrents} served)` : 'off') : 'unknown'}
        </p>
        {isTauri() && (
          <button
            type="button"
            data-testid="torrent-seeding-toggle"
            className="btn-secondary text-xs"
            onClick={toggleSeeding}
            disabled={seedingBusy || !settings}
          >
            {seedingBusy
              ? 'Saving…'
              : settings?.seeding
                ? 'Disable inbound seeding'
                : 'Enable inbound seeding'}
          </button>
        )}
      </div>
      {seedingError && <p className="text-xs text-red-400">{seedingError}</p>}

      {error && <p className="text-xs text-red-400">{error}</p>}
      {saveError && (
        <p className="text-xs text-red-400 flex items-center gap-1.5">
          <AlertCircle size={12} /> {saveError}
        </p>
      )}
      {message && (
        <p className="text-xs text-emerald-400 flex items-center gap-1.5">
          <CheckCircle size={12} /> {message}
        </p>
      )}
    </div>
  )
}
