import { useState } from 'react'
import { AlertCircle, CheckCircle, Gauge, RefreshCw } from 'lucide-react'
import { formatInvokeError, isTauri } from '../api'
import SelectField from './SelectField'
import TorrentDiscoverySettings from './TorrentDiscoverySettings'
import { setTorrentSeeding, setTorrentSettings, type useTorrentSettings, type TorrentEncryption, type TorrentSettings } from '../hooks/useNode'

const COIN_SATS = 100_000_000

function formatVtrAmount(sats: number): string {
  const digits = String(sats).padStart(9, '0')
  return `${digits.slice(0, -8)}.${digits.slice(-8)}`.replace(/\.?0+$/, '')
}

function parseVtrAmount(value: string): number | null {
  const trimmed = value.trim()
  if (!trimmed) return null
  const amount = Number(trimmed)
  if (!Number.isFinite(amount) || amount < 0) return null
  const sats = Math.round(amount * COIN_SATS)
  return Number.isSafeInteger(sats) ? sats : null
}

function DaemonSettlementSettings({ settings }: { settings: TorrentSettings | null }) {
  const { incentivePaymentsEnabled, incentiveBudgetSats, incentivePaymentCapSats } = settings ?? {}
  return (
    <section aria-label="Daemon settlement settings" className="sm:col-span-2 text-xs text-gray-300 space-y-1">
      {incentivePaymentsEnabled !== undefined && (
        <p className="font-medium">Incentive payments {incentivePaymentsEnabled ? 'enabled' : 'disabled'}.</p>
      )}
      {incentivePaymentsEnabled === undefined || incentiveBudgetSats === undefined || incentivePaymentCapSats === undefined ? (
        <p>Settlement limits unavailable. Check the daemon startup options.</p>
      ) : (
        <>
          <p>Settlement budget: {formatVtrAmount(incentiveBudgetSats)} VTR. Per-payment cap: {formatVtrAmount(incentivePaymentCapSats)} VTR.</p>
          <p>These settings are read-only. To change them, restart the daemon with new limits.</p>
        </>
      )}
    </section>
  )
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
        : mapping.error ?? 'Searching for a UPnP gateway…'}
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
  data, loading, error, refresh,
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

  const desktop = isTauri()
  const settings = error ? null : data
  const reviews = settings?.settlementReviewRequired ?? 0
  const dirValue = dirDraft ?? settings?.downloadDir ?? ''
  const downloadValue = downloadDraft
    ?? String(Math.round((settings?.downloadLimitBytesPerSec ?? 0) / 1024))
  const uploadValue = uploadDraft
    ?? String(Math.round((settings?.uploadLimitBytesPerSec ?? 0) / 1024))
  const ratioValue = ratioDraft ?? String(settings?.seedRatioTarget ?? 0)
  const budgetValue = budgetDraft ?? (settings?.incentiveBudgetSats === undefined ? '' : formatVtrAmount(settings.incentiveBudgetSats))
  const capValue = capDraft ?? (settings?.incentivePaymentCapSats === undefined ? '' : formatVtrAmount(settings.incentivePaymentCapSats))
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
    setMessage('')
    setSaveError('')
    let desktopSettings
    if (desktop) {
      const budgetSats = parseVtrAmount(budgetValue)
      const capSats = parseVtrAmount(capValue)
      if (budgetSats === null || capSats === null) {
        setSaveError('Settlement budget and cap must be positive VTR amounts')
        return
      }
      if (capSats < 10_000) {
        setSaveError('Per-payment cap must be at least 0.0001 VTR')
        return
      }
      if (budgetSats < capSats) {
        setSaveError('Settlement budget must be at least the per-payment cap')
        return
      }
      desktopSettings = {
        incentiveBudgetSats: budgetSats,
        incentivePaymentCapSats: capSats,
        portMappingEnabled: mappingValue,
      }
    }
    setSaving(true)
    try {
      const updated = await setTorrentSettings({
        downloadDir: dirValue.trim(),
        downloadLimitBytesPerSec: Math.max(0, Math.round(Number(downloadValue) * 1024)),
        uploadLimitBytesPerSec: Math.max(0, Math.round(Number(uploadValue) * 1024)),
        seedRatioTarget: Math.max(0, Number(ratioValue) || 0),
        torrentEncryption: encryptionValue,
        ...desktopSettings,
      })
      setMessage(desktop
        ? 'Torrent settings saved. Settlement limits apply on the next node start; encryption applies immediately.'
        : 'Torrent settings saved.')
      setDirDraft(updated.downloadDir)
      setDownloadDraft(String(Math.round(updated.downloadLimitBytesPerSec / 1024)))
      setUploadDraft(String(Math.round(updated.uploadLimitBytesPerSec / 1024)))
      setRatioDraft(String(updated.seedRatioTarget))
      if (desktop && updated.incentiveBudgetSats !== undefined) {
        setBudgetDraft(formatVtrAmount(updated.incentiveBudgetSats))
        setCapDraft(formatVtrAmount(updated.incentivePaymentCapSats))
        setMappingDraft(updated.portMappingEnabled ?? mappingValue)
      }
      setEncryptionDraft(updated.torrentEncryption)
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

      {settings?.settlementLedgerUnavailable && (
        <p role="alert" className="text-xs text-amber-200">Cannot read the settlement ledger for this network. Payment status is unavailable.</p>
      )}
      {reviews > 0 && (
        <p role="alert" className="text-xs text-amber-200">
          {reviews} {reviews === 1 ? 'payment needs' : 'payments need'} review. The charges still count against your budget. These payments will not retry.
        </p>
      )}
      <SettlementNotice
        error={settings?.settlementLastError}
        nextAttemptAt={desktop || settings?.incentivePaymentsEnabled ? settings?.settlementNextAttemptAt : 0}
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
          <SelectField
            id="torrent-encryption"
            data-testid="torrent-encryption"
            aria-label="Peer encryption"
            className="input-field text-xs"
            value={encryptionValue}
            onChange={value => setEncryptionDraft(value as TorrentEncryption)}
            disabled={saving}
            options={[
              { value: 'prefer', label: 'Prefer (try MSE, fall back)' },
              { value: 'require', label: 'Require (refuse plaintext)' },
              { value: 'off', label: 'Off (plaintext only)' },
            ]}
          />
        </div>
        {desktop ? (
          <>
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
          </>
        ) : !loading && <DaemonSettlementSettings settings={settings} />}
        <div className="flex items-end">
          <button
            data-testid="torrent-settings-save"
            onClick={save}
            disabled={saving || !settings || !dirValue.trim()}
            className="btn-secondary text-xs"
          >
            {saving ? 'Saving…' : 'Save torrent settings'}
          </button>
        </div>
      </div>

      <p className="text-xs text-gray-400">
        A rate limit of 0 means unlimited. The global seed ratio target stops uploads once a
        session reaches that upload/download ratio.
      </p>
      <p className="text-xs text-gray-400">
        MSE/PE obfuscates the peer wire against DPI and throttling. It uses RC4
        for client interoperability, so it is not strong confidentiality.
      </p>
      {desktop && (
        <p className="text-xs text-gray-400">
          The settlement budget defaults to 10 VTR and the per-payment cap to 1 VTR.
          Changes take effect the next time the node starts.
        </p>
      )}
      <PortMappingNotice mapping={settings?.portMapping} />
      {desktop && (
        <label className="flex items-center gap-2 text-xs text-gray-300">
          <input
            type="checkbox"
            data-testid="torrent-port-mapping-enabled"
            checked={mappingValue}
            disabled={saving}
            onChange={event => setMappingDraft(event.target.checked)}
          />
          Map my port automatically (UPnP)
        </label>
      )}
      {desktop && (
        <p className="text-xs text-gray-400">
          The mapping preference applies the next time inbound seeding starts.
        </p>
      )}
      <div className="flex items-center justify-between gap-3">
        <p className="text-xs text-gray-400">
          Inbound seeding: {settings ? (settings.seeding ? `on (${settings.seededTorrents} served)` : 'off') : 'unknown'}
        </p>
        {desktop && (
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
      {desktop && <TorrentDiscoverySettings />}

      {error && <p className="text-xs text-red-400">{error}</p>}
      {saveError && (
        <p className="text-xs text-red-400 flex items-center gap-1.5">
          <AlertCircle size={12} /> {saveError}
        </p>
      )}
      {message && !error && (
        <p className="text-xs text-emerald-400 flex items-center gap-1.5">
          <CheckCircle size={12} /> {message}
        </p>
      )}
    </div>
  )
}
