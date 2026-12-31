import { useState } from 'react'
import { formatInvokeError } from '../api'
import { useTorrentDiscovery } from '../hooks/useTorrentDiscovery'

export default function TorrentDiscoverySettings() {
  const { status, change } = useTorrentDiscovery()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  if (!status?.available) return null
  const { settings, seeds, sent, received, drops } = status

  async function save(request: Parameters<typeof change>[0]) {
    setBusy(true)
    setError('')
    try {
      await change(request)
    } catch (reason) {
      setError(formatInvokeError(reason, 'Could not update discovery'))
    } finally {
      setBusy(false)
    }
  }

  function toggle(key: 'find' | 'help' | 'share', label: string) {
    return (
      <label className="flex items-center gap-2 text-gray-200">
        <input type="checkbox" checked={settings[key]} onChange={event =>
          void save({ action: 'settings', settings: { ...settings, [key]: event.target.checked } })} />
        {label}
      </label>
    )
  }

  return (
    <fieldset disabled={busy} className="space-y-2 border-t border-navy-700 pt-3 text-xs text-gray-400">
      <legend className="text-sm text-white">Experimental discovery</legend>
      <p>These choices apply immediately and reset when the node restarts.</p>
      {toggle('find', 'Find peers for trackerless Discover downloads')}
      <p>Adding a verified listing tells your neighbor and contacted seeds which listing you chose. The seed sees your address. Turning this off stops future lookups. Pause or remove a torrent to stop an established transfer.</p>
      {toggle('help', 'Help other peers find seeds')}
      <p>Forwarding metadata and introductions uses bandwidth and reveals the requester’s overlay identity to the seed. No file bytes are relayed.</p>
      {toggle('share', 'Share public seed availability')}
      <p>Choose each seed separately. Other clients receive file paths and piece hashes. Distributed metadata cannot be recalled. Cached requests may arrive after withdrawal. Turning sharing off clears all selections.</p>
      {settings.share && seeds.map(({ listing, sessionId, files, enabled }) => (
        <div className="space-y-1 break-all" key={JSON.stringify([sessionId, listing])}>
          <p>{listing.network} · {listing.txid} · {listing.infoHash}</p>
          <ul className="whitespace-pre-wrap text-gray-200">{files.map((file, index) => <li key={index}><bdi>{file}</bdi></li>)}</ul>
          <button type="button" className="btn-secondary" disabled={!enabled && !files.length}
            onClick={() => void save({ action: 'consent', listing, sessionId, enabled: !enabled })}>
            {enabled ? 'Stop sharing this seed' : 'Share this seed'}
          </button>
        </div>
      ))}
      <label className="block">Additional discovery traffic (KiB/s per direction)
        <select className="input-field" value={settings.kib} onChange={event =>
          void save({ action: 'settings', settings: { ...settings, kib: Number(event.target.value) } })}>
          {Array.from({ length: 32 }, (_, i) => <option key={i} value={i + 1}>{i + 1}</option>)}
        </select>
      </label>
      <p>Lower torrent limits also apply. Incoming limits cap local processing. Payload limits remain separate per torrent.</p>
      <p>Sent {sent} B · Received {received} B · Drops {drops}</p>
      {status.lastFailure && <p>Last discovery issue: {status.lastFailure}</p>}
      {error && <p role="alert" className="text-red-400">{error}</p>}
    </fieldset>
  )
}
