import { useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { describeError, isTauri } from '../api'
import {
  Upload, Download, Play, Pause, Trash2, Plus,
  Coins, TrendingUp, HardDrive, Users, RefreshCw, AlertCircle, Wrench, ListChecks, Gauge, Timer,
  MessageCircle, Share2
} from 'lucide-react'
import { formatVTR } from '../hooks/useWallet'
import TorrentSettingsPanel from '../components/TorrentSettingsPanel'
import TorrentFilesPanel from '../components/TorrentFilesPanel'
import TorrentLimitsPanel from '../components/TorrentLimitsPanel'
import TorrentPaymentFailureNotice from '../components/TorrentPaymentFailureNotice'
import { useTorrentSessions, useTorrentSettings, addTorrent, pauseTorrent, resumeTorrent, recheckTorrent, removeTorrent, forceRemoveTorrent, type TorrentSession } from '../hooks/useNode'
import { downloadTorrentEarningsCsv, summarizeTorrentEarnings } from '../utils/torrentEarnings'
import { buildTorrentShare } from '../utils/chatThreads'

// ─── Helpers ──────────────────────────────────────────────────────────────────

function formatSize(bytes: number): string {
  if (bytes >= 1_073_741_824) return (bytes / 1_073_741_824).toFixed(2) + ' GB'
  if (bytes >= 1_048_576)     return (bytes / 1_048_576).toFixed(1) + ' MB'
  return (bytes / 1024).toFixed(0) + ' KB'
}

function formatSpeed(bps: number): string {
  if (bps >= 1_048_576) return (bps / 1_048_576).toFixed(1) + ' MB/s'
  if (bps >= 1024)      return (bps / 1024).toFixed(0) + ' KB/s'
  return bps + ' B/s'
}

function formatHoldingAge(seconds: number): string {
  if (seconds >= 86_400) {
    const days = seconds / 86_400
    return `${days % 1 === 0 ? days : days.toFixed(1)} ${days === 1 ? 'day' : 'days'}`
  }
  if (seconds >= 3_600) {
    const hours = seconds / 3_600
    return `${hours % 1 === 0 ? hours : hours.toFixed(1)} ${hours === 1 ? 'hour' : 'hours'}`
  }
  if (seconds >= 60) {
    const minutes = Math.round(seconds / 60)
    return `${minutes} ${minutes === 1 ? 'minute' : 'minutes'}`
  }
  return `${seconds} ${seconds === 1 ? 'second' : 'seconds'}`
}

function formatEta(seconds: number): string {
  const total = Math.max(0, Math.round(seconds))
  const hours = Math.floor(total / 3_600)
  const minutes = Math.floor((total % 3_600) / 60)
  const secs = total % 60
  if (hours > 0) return `${hours}h ${minutes}m`
  if (minutes > 0) return `${minutes}m ${secs}s`
  return `${secs}s`
}

function formatPeerAddress(peer: { ip: string; port: number }): string {
  const host = peer.ip.includes(':') ? `[${peer.ip}]` : peer.ip
  return `${host}:${peer.port}`
}

// ─── Component ────────────────────────────────────────────────────────────────

function EmptyState({ title, action }: { title: string; action: string }) {
  return (
    <div className="flex flex-col items-center justify-center py-16 text-center border border-dashed border-navy-700/60 rounded-xl bg-navy-800/20">
      <HardDrive size={32} className="text-gray-400 mb-3" />
      <p className="text-sm font-medium text-gray-300">{title}</p>
      <p className="text-xs text-gray-400 mt-1">{action}</p>
    </div>
  )
}

export default function TorrentPage() {
  const navigate = useNavigate()
  const { data: sessions, loading, error, refresh } = useTorrentSessions(5_000)
  const settings = useTorrentSettings(30_000)
  const torrentSettings = settings.error ? null : settings.data
  const paymentsEnabled = isTauri() || torrentSettings?.incentivePaymentsEnabled === true
  const inboundSeeding = torrentSettings?.seeding ?? false
  const showSeedingNote = torrentSettings !== null && !inboundSeeding
  const [showAdd, setShowAdd] = useState(false)
  const [magnetLink, setMagnetLink] = useState('')
  const [torrentFile, setTorrentFile] = useState<File | null>(null)
  const [adding, setAdding] = useState(false)
  const [addError, setAddError] = useState<string | null>(null)
  const [removeError, setRemoveError] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [filesFor, setFilesFor] = useState<string | null>(null)
  const [limitsFor, setLimitsFor] = useState<string | null>(null)
  const [forceTarget, setForceTarget] = useState<TorrentSession | null>(null)
  const [forcePassphrase, setForcePassphrase] = useState('')
  const [forceOtp, setForceOtp] = useState('')
  const [forcing, setForcing] = useState(false)
  const [forceError, setForceError] = useState<string | null>(null)

  const earnings = summarizeTorrentEarnings(sessions)
  const totalUpload   = sessions.reduce((s, t) => s + t.uploadSpeed, 0)
  const activeSeeders = sessions.filter(t => t.state === 'Seeding').length
  const totalPeers    = sessions.reduce((s, t) => s + t.peerCount, 0)
  const torrents = sessions

  const handleAdd = async () => {
    if (!torrentFile && !magnetLink.trim()) return
    setAdding(true)
    setAddError(null)
    try {
      if (torrentFile) {
        if (torrentFile.size > 4 * 1024 * 1024) {
          setAddError('Torrent files larger than 4 MiB are not accepted')
          return
        }
        const bytes = new Uint8Array(await torrentFile.arrayBuffer())
        let binary = ''
        const chunk = 0x8000
        for (let offset = 0; offset < bytes.length; offset += chunk) {
          binary += String.fromCharCode(...bytes.subarray(offset, offset + chunk))
        }
        await addTorrent(btoa(binary), 'file', '')
      } else {
        await addTorrent(magnetLink.trim(), 'magnet', '')
      }
      setMagnetLink('')
      setTorrentFile(null)
      setShowAdd(false)
      refresh()
    } catch (e) {
      setAddError(describeError(e, 'Request failed'))
    } finally {
      setAdding(false)
    }
  }

  const handlePause = async (torrent: TorrentSession) => {
    setActionError(null)
    try {
      if (torrent.state === 'Paused') {
        await resumeTorrent(torrent.id)
      } else {
        await pauseTorrent(torrent.id)
      }
      refresh()
    } catch (e) {
      setActionError(describeError(e, 'Could not change torrent state'))
    }
  }

  const handleRecheck = async (torrent: TorrentSession) => {
    try {
      await recheckTorrent(torrent.id)
      setActionError(null)
      refresh()
    } catch (e) {
      setActionError(describeError(e, 'Could not recheck torrent'))
    }
  }

  const handleRemove = async (id: string) => {
    try {
      await removeTorrent(id)
      setRemoveError(null)
      setForceTarget(null)
      refresh()
    } catch (e) {
      setRemoveError(describeError(e, 'Could not remove torrent'))
      const target = sessions.find(session => session.id === id) ?? null
      setForceTarget(target)
      setForcePassphrase('')
      setForceOtp('')
      setForceError(null)
    }
  }

  const handleForceRemove = async () => {
    if (!forceTarget) return
    setForcing(true)
    setForceError(null)
    try {
      await forceRemoveTorrent(forceTarget.id, forcePassphrase, forceOtp || undefined)
      setForceTarget(null)
      setForcePassphrase('')
      setForceOtp('')
      setRemoveError(null)
      refresh()
    } catch (e) {
      setForceError(describeError(e, 'Could not force remove torrent'))
    } finally {
      setForcing(false)
    }
  }

  return (
    <div className="p-6 space-y-6">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-xl font-bold text-white">Torrents</h1>
          <p className="text-gray-400 text-sm mt-0.5">Manage torrent downloads and VTR incentive accounting.</p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <button
            onClick={refresh}
            className="p-2 rounded-lg hover:bg-navy-800 text-gray-400 hover:text-gray-300 transition-colors"
            title="Refresh"
            aria-label="Refresh torrents"
          >
            <RefreshCw size={14} className={loading ? 'animate-spin' : ''} />
          </button>
          <button
            onClick={() => downloadTorrentEarningsCsv(sessions)}
            disabled={loading || error !== null}
            className="btn-secondary flex items-center gap-2 text-xs disabled:opacity-50"
            data-testid="torrent-export-earnings"
            title="Download a CSV of torrent earnings and failures"
          >
            <Download size={14} />
            Export CSV
          </button>
          <Link
            to="/torrents/tools"
            className="btn-secondary flex items-center gap-2 text-xs"
          >
            <Wrench size={14} />
            Create &amp; Track
          </Link>
          <button
            onClick={() => setShowAdd(!showAdd)}
            className="btn-primary flex items-center gap-2"
          >
            <Plus size={16} />
            Add Torrent
          </button>
        </div>
      </div>

      {/* Stats */}
      <div className="grid grid-cols-2 md:grid-cols-4 gap-4">
        <div className="card">
          <div className="flex items-center gap-2 mb-1">
            <Coins size={14} className="text-vtorrent-400" />
            <p className="text-xs text-gray-400">Listed sessions earned</p>
          </div>
          <p className="font-mono font-bold text-vtorrent-300">{formatVTR(earnings.lifetimeEarnedSats)}</p>
          <p className="text-[11px] text-gray-400 mt-1">
            {earnings.yieldSatsPerGiB > 0
              ? `≈ ${formatVTR(earnings.yieldSatsPerGiB)}/GiB`
              : earnings.uploadedBytes > 0 ? `${formatSize(earnings.uploadedBytes)} uploaded` : 'No uploads yet'}
            {earnings.pendingEarnedSats > 0 && ` · pending +${formatVTR(earnings.pendingEarnedSats)}`}
          </p>
        </div>
        <div className="card">
          <div className="flex items-center gap-2 mb-1">
            <TrendingUp size={14} className="text-emerald-400" />
            <p className="text-xs text-gray-400">Upload Speed</p>
          </div>
          <p className="font-mono font-bold text-emerald-300">{formatSpeed(totalUpload)}</p>
        </div>
        <div className="card">
          <div className="flex items-center gap-2 mb-1">
            <HardDrive size={14} className="text-blue-400" />
            <p className="text-xs text-gray-400">{inboundSeeding ? 'Active Seeds' : 'Completed'}</p>
          </div>
          <p className="font-bold text-blue-300">{activeSeeders}</p>
        </div>
        <div className="card">
          <div className="flex items-center gap-2 mb-1">
            <Users size={14} className="text-purple-400" />
            <p className="text-xs text-gray-400">Connected Peers</p>
          </div>
          <p className="font-bold text-purple-300">{totalPeers}</p>
        </div>
      </div>

      {earnings.errored > 0 && (
        <p className="text-xs text-amber-300">
          {earnings.errored} torrent{earnings.errored === 1 ? '' : 's'} need attention; open the
          session for the failure reason.
        </p>
      )}

      <TorrentSettingsPanel {...settings} />

      {showSeedingNote && (
        <p className="text-xs text-amber-300">
          Inbound seeding is off. {isTauri()
            ? 'Enable it in Torrent settings to share completed downloads.'
            : <>Start the daemon with <code>--torrent-listen</code> to share completed downloads.</>}
        </p>
      )}

      {forceTarget && (
        <div className="card border-red-700/40 space-y-3">
          <p className="text-sm font-medium text-red-300">
            Force-remove “{forceTarget.name}”?
          </p>
          <p className="text-xs text-gray-400">
            This writes off any unsettled incentive debt and removes the session
            immediately. The recorded debt is not paid.
          </p>
          <input
            type="password"
            className="input-field text-sm"
            placeholder="Wallet passphrase"
            aria-label="Wallet passphrase"
            value={forcePassphrase}
            onChange={event => setForcePassphrase(event.target.value)}
            autoFocus
          />
          <input
            type="text"
            className="input-field text-sm"
            placeholder="2FA code (if enabled)"
            aria-label="2FA code (if enabled)"
            value={forceOtp}
            onChange={event => setForceOtp(event.target.value)}
          />
          <div className="flex gap-2">
            <button
              type="button"
              className="btn-secondary text-xs"
              onClick={() => {
                setForceTarget(null)
                setForceError(null)
              }}
              disabled={forcing}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn-primary text-xs"
              onClick={handleForceRemove}
              disabled={forcing || !forcePassphrase}
            >
              {forcing ? 'Removing…' : 'Force remove'}
            </button>
          </div>
          {forceError && <p className="text-xs text-red-400">{forceError}</p>}
        </div>
      )}

      {/* Add torrent form */}
      {showAdd && (
        <div className="card border-vtorrent-700/40">
          <h3 className="font-semibold text-white text-sm mb-3">Add Torrent</h3>
          <div className="space-y-3">
            <div>
              <label className="label" htmlFor="torrent-file">Torrent file</label>
              <input
                id="torrent-file"
                type="file"
                accept=".torrent,application/x-bittorrent"
                className="text-xs text-gray-400"
                onChange={e => {
                  setTorrentFile(e.target.files?.[0] ?? null)
                  setAddError(null)
                }}
              />
            </div>
            <div>
              <label className="label" htmlFor="torrent-magnet">Magnet Link</label>
              <input
                id="torrent-magnet"
                type="text"
                className="input-field font-mono text-sm"
                placeholder="magnet:?xt=urn:btih:..."
                value={magnetLink}
                onChange={e => setMagnetLink(e.target.value)}
                autoFocus
              />
            </div>
            {addError && (
              <div className="flex items-center gap-2 text-xs text-red-400">
                <AlertCircle size={12} />
                {addError}
              </div>
            )}
            {torrentSettings && torrentSettings.vtrMinHoldingSats > 0 && (
              <p className="text-xs text-gray-400">
                Downloads require holding {formatVTR(torrentSettings.vtrMinHoldingSats)}
                {torrentSettings.vtrMinHoldingAgeSecs > 0
                  ? ` for at least ${formatHoldingAge(torrentSettings.vtrMinHoldingAgeSecs)}`
                  : ''}
                . Staked and delegated VTR count.
              </p>
            )}
            <div className="flex gap-3">
              <button onClick={() => { setShowAdd(false); setAddError(null) }} className="btn-secondary">
                Cancel
              </button>
              <button
                disabled={(!magnetLink && !torrentFile) || adding}
                className="btn-primary flex items-center gap-2"
                onClick={handleAdd}
              >
                {adding && <RefreshCw size={13} className="animate-spin" />}
                Add & Start
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Incentive explanation */}
      <div className="bg-vtorrent-900/20 border border-vtorrent-800/30 rounded-xl p-4">
        <div className="flex items-start gap-3">
          <Coins size={18} className="text-vtorrent-400 flex-shrink-0 mt-0.5" />
          <div>
            <p className="text-vtorrent-300 font-medium text-sm mb-1">How VTR Incentives Work</p>
            <p className="text-gray-400 text-xs leading-relaxed">
              Signed bandwidth receipts record downloads at 0.5 VTR per GiB.{' '}
              {paymentsEnabled
                ? 'Automatic payments to seeders use your settlement budget and per-payment cap. Inbound seeding can stay off.'
                : torrentSettings?.incentivePaymentsEnabled === false
                  ? 'The daemon has automatic payments turned off.'
                  : 'Check the daemon startup options to confirm whether automatic payments are enabled.'}
            </p>
          </div>
        </div>
      </div>

      <div className="grid grid-cols-2 sm:grid-cols-4 gap-3">
        <RewardStat label="Pending earned" value={formatVTR(earnings.pendingEarnedSats)} tone="amber" />
        <RewardStat label="Pending owed" value={formatVTR(earnings.pendingOwedSats)} tone="red" />
        <RewardStat label="Settled earned" value={formatVTR(earnings.settledEarnedSats)} tone="emerald" />
        <RewardStat label="Settled paid" value={formatVTR(earnings.settledPaidSats)} tone="gray" />
      </div>

      {/* Torrent list */}
      <div className="card">
        <h2 className="font-semibold text-white text-sm mb-4">Active Torrents</h2>
        {removeError && <p className="text-xs text-red-400 mb-3">{removeError}</p>}
        {actionError && <p className="text-xs text-red-400 mb-3">{actionError}</p>}

        {error ? (
          <div className="flex items-center gap-2 text-xs text-red-400 py-4">
            <AlertCircle size={13} />
            Could not load torrent sessions — node may be offline.
          </div>
        ) : loading && sessions.length === 0 ? (
          <div className="flex items-center gap-2 text-xs text-gray-400 py-4">
            <RefreshCw size={12} className="animate-spin" />
            Loading sessions…
          </div>
        ) : (
          <>
            {torrents.length === 0 && <EmptyState title="No torrents yet" action="Add .torrent or magnet" />}
            {torrents.length > 0 && (
              <div className="space-y-4">
                {torrents.map((torrent: TorrentSession) => {
              const progressPct = Math.min(100, Math.max(0, Math.round(torrent.progress)))
              const share = buildTorrentShare({
                infoHash: torrent.infoHash,
                name: torrent.name,
                sizeBytes: torrent.sizeBytes,
                trackers: torrent.trackers,
              })
              const chatUnavailableReason = 'Cannot open chat: invalid info hash'
              return (
                <div key={torrent.id} className="border border-navy-700/60 rounded-xl p-4">
                  {/* Name and status */}
                  <div className="flex items-start justify-between gap-3 mb-3">
                    <div className="flex-1 min-w-0">
                      <p className="font-medium text-gray-200 text-sm truncate">{torrent.name}</p>
                      <p className="text-xs text-gray-400 font-mono mt-0.5 truncate">{torrent.infoHash}</p>
                    </div>
                    <div className="flex items-center gap-2 flex-shrink-0">
                      <span className={`text-xs px-2 py-0.5 rounded-full font-medium ${
                        torrent.state === 'Seeding'     ? 'bg-emerald-900/40 text-emerald-400' :
                        torrent.state === 'Downloading' ? 'bg-blue-900/40 text-blue-400' :
                        torrent.state === 'Paused'      ? 'bg-yellow-900/40 text-yellow-400' :
                        'bg-gray-800 text-gray-400'
                      }`}>
                        {torrent.state}
                      </span>
                    </div>
                  </div>

                  {torrent.state === 'Error' && torrent.error && (
                    <p className="text-xs text-red-400 mb-3">{torrent.error}</p>
                  )}

                  {/* Progress bar */}
                  <div className="mb-3">
                    <div className="flex justify-between text-xs text-gray-400 mb-1">
                      <span>
                        {progressPct}% — {formatSize(torrent.downloadedBytes)} / {formatSize(torrent.sizeBytes)}
                      </span>
                      <span>{torrent.peerCount} peers</span>
                    </div>
                    <div className="h-1.5 bg-navy-800 rounded-full overflow-hidden">
                      <div
                        className={`h-full rounded-full transition-all ${
                          torrent.state === 'Seeding' ? 'bg-emerald-500' : 'bg-vtorrent-500'
                        }`}
                        style={{ width: `${progressPct}%` }}
                      />
                    </div>
                  </div>

                  <details className="text-[11px] text-gray-400 mb-3">
                    <summary className="cursor-pointer select-none">Peers and trackers</summary>
                    <div className="mt-1 space-y-1">
                      {torrent.peers.length > 0 ? (
                        <p className="font-mono break-all">
                          {torrent.peers.map(formatPeerAddress).join(', ')}
                        </p>
                      ) : (
                        <p>No peer details yet.</p>
                      )}
                      {torrent.trackers.length > 0 && (
                        <p className="font-mono break-all">{torrent.trackers.join(', ')}</p>
                      )}
                    </div>
                  </details>

                  {/* Speed and earnings */}
                  <div className="flex items-center justify-between">
                    <div className="flex items-center gap-4 text-xs text-gray-400">
                      {torrent.downloadSpeed > 0 && (
                        <span className="flex items-center gap-1">
                          <Download size={11} className="text-blue-400" />
                          {formatSpeed(torrent.downloadSpeed)}
                        </span>
                      )}
                      {torrent.uploadSpeed > 0 && (
                        <span className="flex items-center gap-1">
                          <Upload size={11} className="text-emerald-400" />
                          {formatSpeed(torrent.uploadSpeed)}
                        </span>
                      )}
                      {torrent.etaSecs != null && (
                        <span className="flex items-center gap-1">
                          <Timer size={11} className="text-gray-400" />
                          ETA {formatEta(torrent.etaSecs)}
                        </span>
                      )}
                    </div>
                    <div className="flex items-center gap-3">
                      {torrent.vtrPendingEarnedSatoshis > 0 && (
                        <span className="flex items-center gap-1 text-xs text-amber-400 font-mono">
                          <Coins size={11} />
                          pending +{formatVTR(torrent.vtrPendingEarnedSatoshis)}
                        </span>
                      )}
                      {torrent.vtrSettledEarnedSatoshis > 0 && (
                        <span className="flex items-center gap-1 text-xs text-vtorrent-400 font-mono">
                          <Coins size={11} />
                          settled +{formatVTR(torrent.vtrSettledEarnedSatoshis)}
                        </span>
                      )}
                      {torrent.vtrSettledPaidSatoshis > 0 && (
                        <span className="flex items-center gap-1 text-xs text-red-400 font-mono">
                          paid -{formatVTR(torrent.vtrSettledPaidSatoshis)}
                        </span>
                      )}
                      {!share && (
                        <span
                          data-testid={`torrent-chat-unavailable-${torrent.id}`}
                          className="text-[11px] text-amber-400"
                        >
                          Invalid info hash — chat unavailable
                        </span>
                      )}
                      <button
                        type="button"
                        data-testid={`torrent-discuss-${torrent.id}`}
                        disabled={!share}
                        title={share ? `Discuss ${torrent.name} in chat` : chatUnavailableReason}
                        onClick={() => {
                          if (!share) return
                          navigate('/chat', { state: { thread: share.thread } })
                        }}
                        className="flex items-center gap-1 text-xs text-gray-400 hover:text-vtorrent-300 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                      >
                        <MessageCircle size={12} />
                        Discuss
                      </button>
                      <button
                        type="button"
                        data-testid={`torrent-share-${torrent.id}`}
                        disabled={!share}
                        title={share ? `Share ${torrent.name} in chat` : chatUnavailableReason}
                        onClick={() => {
                          if (!share) return
                          navigate('/chat', { state: share })
                        }}
                        className="flex items-center gap-1 text-xs text-gray-400 hover:text-vtorrent-300 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                      >
                        <Share2 size={12} />
                        Share
                      </button>
                      <div className="flex items-center gap-1">
                        <button
                          type="button"
                          onClick={() => setLimitsFor(limitsFor === torrent.id ? null : torrent.id)}
                          title="Per-torrent speed limits"
                          aria-label={`Limits for ${torrent.name}`}
                          className="p-1.5 rounded-lg text-gray-400 hover:bg-navy-800 hover:text-gray-200 transition-colors"
                        >
                          <Gauge size={13} />
                        </button>
                        {(torrent.state === 'Paused' || torrent.state === 'Stopped' || torrent.state === 'Error') &&
                          torrent.files.length > 0 && (
                            <button
                              type="button"
                              onClick={() => setFilesFor(filesFor === torrent.id ? null : torrent.id)}
                              title="Choose files"
                              aria-label={`Choose files for ${torrent.name}`}
                              className="p-1.5 rounded-lg text-gray-400 hover:bg-navy-800 hover:text-gray-200 transition-colors"
                            >
                              <ListChecks size={13} />
                            </button>
                          )}
                        {(torrent.state === 'Paused' || torrent.state === 'Stopped' || torrent.state === 'Error') && (
                          <button
                            type="button"
                            onClick={() => handleRecheck(torrent)}
                            title="Recheck downloaded data"
                            aria-label={`Recheck ${torrent.name}`}
                            className="p-1.5 rounded-lg text-gray-400 hover:bg-navy-800 hover:text-gray-200 transition-colors"
                          >
                            <RefreshCw size={13} />
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => handlePause(torrent)}
                          title={torrent.state === 'Paused' ? 'Resume torrent' : 'Pause torrent'}
                          aria-label={
                            torrent.state === 'Paused'
                              ? `Resume ${torrent.name}`
                              : `Pause ${torrent.name}`
                          }
                          className="p-1.5 rounded-lg text-gray-400 hover:bg-navy-800 hover:text-gray-200 transition-colors"
                        >
                          {torrent.state === 'Paused' ? <Play size={13} /> : <Pause size={13} />}
                        </button>
                        <button
                          onClick={() => handleRemove(torrent.id)}
                          aria-label={`Remove ${torrent.name}`}
                          className="p-1.5 rounded-lg hover:bg-red-900/20 text-gray-400 hover:text-red-400 transition-colors"
                        >
                          <Trash2 size={13} />
                        </button>
                      </div>
                    </div>
                    {limitsFor === torrent.id && (
                      <TorrentLimitsPanel torrent={torrent} onSaved={refresh} />
                    )}
                    {filesFor === torrent.id &&
                      torrent.files.length > 0 &&
                      (torrent.state === 'Paused' ||
                        torrent.state === 'Stopped' ||
                        torrent.state === 'Error') && (
                        <TorrentFilesPanel torrent={torrent} onSaved={refresh} />
                      )}
                  </div>
                  <TorrentPaymentFailureNotice torrent={torrent} canRetry={paymentsEnabled} onRetried={refresh} />
                </div>
              )
            })}
              </div>
            )}
          </>
        )}
      </div>
    </div>
  )
}


function RewardStat({
  label,
  value,
  tone,
}: {
  label: string
  value: string
  tone: 'amber' | 'red' | 'emerald' | 'gray'
}) {
  const color = tone === 'amber'
    ? 'text-amber-300'
    : tone === 'red'
      ? 'text-red-300'
      : tone === 'emerald'
        ? 'text-emerald-300'
        : 'text-gray-300'
  return (
    <div className="card">
      <p className="text-xs text-gray-400">{label}</p>
      <p className={`font-mono text-sm mt-1 ${color}`}>{value}</p>
    </div>
  )
}
