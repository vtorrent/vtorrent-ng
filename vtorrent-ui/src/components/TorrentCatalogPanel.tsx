import { useCallback, useEffect, useState } from 'react'
import { Check, Copy, Globe2, RefreshCw } from 'lucide-react'
import { formatInvokeError } from '../api'
import { addTorrent, useTorrentSessions } from '../hooks/useNode'
import { formatVTR } from '../hooks/useWallet'
import {
  announceTorrentCatalog,
  listTorrentCatalog,
  type TorrentCatalogEntry,
} from '../hooks/useTorrentCatalog'

function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  return `${bytes} B`
}

function shortHash(hash: string): string {
  return hash.length > 16 ? `${hash.slice(0, 8)}…${hash.slice(-8)}` : hash
}

export default function TorrentCatalogPanel() {
  const { data: sessions, loading: sessionsLoading, error: sessionsError } = useTorrentSessions(10_000)
  const seeds = sessionsLoading || sessionsError ? [] : sessions.flatMap(session => {
    if (!session.catalogPreview) return []
    const { id, infoHash, name, sizeBytes, catalogPreview } = session
    return [{ id, infoHash, name, sizeBytes, catalogPreview }]
  })
  const [entries, setEntries] = useState<TorrentCatalogEntry[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [adding, setAdding] = useState('')
  const [added, setAdded] = useState('')
  const [copied, setCopied] = useState('')
  const [selected, setSelected] = useState<typeof seeds[number] | undefined>()
  const [passphrase, setPassphrase] = useState('')
  const [otpCode, setOtpCode] = useState('')
  const [announcing, setAnnouncing] = useState(false)
  const [category, setCategory] = useState('other')
  const [announceError, setAnnounceError] = useState('')
  const [announcement, setAnnouncement] = useState('')

  const refresh = useCallback(async () => {
    setLoading(true)
    setError('')
    try {
      setEntries(await listTorrentCatalog())
    } catch (reason) {
      setError(formatInvokeError(reason, 'Could not load the on-chain catalog'))
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    void (async () => {
      try {
        const loaded = await listTorrentCatalog()
        if (!cancelled) {
          setEntries(loaded)
          setError('')
        }
      } catch (reason) {
        if (!cancelled) {
          setError(formatInvokeError(reason, 'Could not load the on-chain catalog'))
        }
      } finally {
        if (!cancelled) setLoading(false)
      }
    })()
    return () => {
      cancelled = true
    }
  }, [])

  const stream = (entry: TorrentCatalogEntry) => {
    const tracker = entry.tracker ? `&tr=${encodeURIComponent(entry.tracker)}` : ''
    return `magnet:?xt=urn:btih:${entry.infoHash}&dn=${encodeURIComponent(entry.name)}${tracker}`
  }

  const trackerHost = (entry: TorrentCatalogEntry) => {
    if (!entry.tracker) return 'no tracker'
    try {
      return new URL(entry.tracker).host
    } catch {
      return entry.tracker
    }
  }

  const copyMagnet = async (entry: TorrentCatalogEntry) => {
    try {
      await navigator.clipboard.writeText(stream(entry))
      setCopied(entry.infoHash)
    } catch (reason) {
      setError(formatInvokeError(reason, 'Could not copy the magnet link'))
    }
  }

  const handleAdd = async (entry: TorrentCatalogEntry) => {
    setAdding(entry.infoHash)
    setAdded('')
    setError('')
    try {
      await addTorrent(stream(entry), 'magnet', '')
      setAdded(`Added ${entry.name}`)
    } catch (reason) {
      setError(formatInvokeError(reason, 'Could not add the catalog torrent'))
    } finally {
      setAdding('')
    }
  }

  const chooseSession = (id: string) => {
    setSelected(seeds.find(seed => seed.id === id))
    setPassphrase('')
    setOtpCode('')
    setAnnounceError('')
  }

  const chosen = selected && seeds.find(seed =>
    seed.id === selected.id && seed.infoHash === selected.infoHash &&
    seed.name === selected.name && seed.sizeBytes === selected.sizeBytes &&
    seed.catalogPreview.name === selected.catalogPreview.name &&
    seed.catalogPreview.tracker === selected.catalogPreview.tracker,
  )
  if (selected && !chosen) chooseSession('')

  const handleAnnounce = async (event: React.FormEvent) => {
    event.preventDefault()
    if (!chosen || announcing || !passphrase.trim()) return
    setAnnouncing(true)
    setAnnounceError('')
    try {
      const result = await announceTorrentCatalog({
        infoHash: chosen.infoHash,
        name: chosen.name,
        totalSize: chosen.sizeBytes,
        selection: { sessionId: chosen.id, tracker: chosen.catalogPreview.tracker },
        passphrase,
        otpCode: otpCode || undefined,
        category,
      })
      setAnnouncement(
        result.relayed
          ? `Announcement admitted and relayed · txid ${result.txid} · fee ${formatVTR(result.feeSatoshis)}. It appears after it is mined in a block.`
          : `Announcement admitted locally · txid ${result.txid} · fee ${formatVTR(result.feeSatoshis)}. Relay is unavailable, so peers may not receive it until a block includes it.`,
      )
      setPassphrase('')
      setOtpCode('')
    } catch (reason) {
      const message = formatInvokeError(reason, 'Could not announce the torrent')
      if (/^(WalletLocked|Wallet (is )?locked)$/i.test(message)) {
        chooseSession('')
        setAnnounceError('Unlock the correct wallet, then select the torrent and review the listing again.')
      } else {
        setAnnounceError(message)
      }
    } finally {
      setAnnouncing(false)
    }
  }

  return (
    <div className="card space-y-4" data-testid="torrent-catalog-panel">
      <div className="flex items-start justify-between gap-3">
        <div>
          <h2 className="text-sm font-semibold text-white flex items-center gap-2">
            <Globe2 size={15} className="text-vtorrent-400" /> On-chain catalog
          </h2>
          <p className="text-xs text-gray-400 mt-1">
            Torrents announced in standard OP_RETURN outputs. Adding one uses a magnet link; the
            node fetches the metadata from peers (DHT or trackers).
          </p>
        </div>
        <button
          type="button"
          className="btn-secondary text-xs flex items-center gap-1"
          onClick={() => void refresh()}
          disabled={loading}
          data-testid="torrent-catalog-refresh"
        >
          <RefreshCw size={12} className={loading ? 'animate-spin' : ''} /> Refresh
        </button>
      </div>

      {error && (
        <p className="text-xs text-red-400" data-testid="torrent-catalog-error">
          {error}
        </p>
      )}
      {added && <p className="text-xs text-emerald-400">{added}</p>}

      {loading && entries.length === 0 ? (
        <p className="text-xs text-gray-400">Loading announcements…</p>
      ) : entries.length === 0 ? (
        <p className="text-xs text-gray-400">
          No on-chain announcements indexed yet.
        </p>
      ) : (
        <ul className="space-y-2" data-testid="torrent-catalog-list">
          {entries.map(entry => (
            <li
              key={entry.txid}
              className="rounded-lg border border-navy-700/60 bg-navy-900/40 p-3 flex items-center gap-3"
              data-testid="torrent-catalog-entry"
            >
              <div className="min-w-0 flex-1">
                <p className="text-sm text-white truncate">{entry.name || 'unnamed torrent'}</p>
                <p className="text-[11px] text-gray-400 font-mono">
                  {entry.category} · {shortHash(entry.infoHash)} · {formatBytes(entry.totalSize)} · block{' '}
                  {entry.blockHeight} · tracker {trackerHost(entry)}
                  {entry.publisher ? ` · by ${shortHash(entry.publisher)}` : ''}
                </p>
              </div>
              <button
                type="button"
                className="btn-secondary text-xs flex items-center gap-1"
                onClick={() => void copyMagnet(entry)}
                data-testid="torrent-catalog-copy"
              >
                {copied === entry.infoHash ? <Check size={11} /> : <Copy size={11} />}
                {copied === entry.infoHash ? 'Copied' : 'Copy magnet'}
              </button>
              <button
                type="button"
                className="btn-secondary text-xs"
                onClick={() => void handleAdd(entry)}
                disabled={adding === entry.infoHash}
                data-testid="torrent-catalog-add"
              >
                {adding === entry.infoHash ? 'Adding…' : 'Add'}
              </button>
            </li>
          ))}
        </ul>
      )}

      <form onSubmit={handleAnnounce} className="space-y-3 border-t border-navy-700/60 pt-4">
        <p className="text-xs font-medium text-gray-300">Announce a public torrent</p>
        {sessionsLoading ? (
          <p className="text-xs text-gray-400">Loading sessions…</p>
        ) : sessionsError ? (
          <p className="text-xs text-red-400">{sessionsError}</p>
        ) : seeds.length === 0 ? (
          <p className="text-xs text-gray-400">
            Start seeding a complete public torrent to announce it here.
          </p>
        ) : (
          <>
            <div>
              <label className="label" htmlFor="torrent-catalog-session">
                Session
              </label>
              <select
                id="torrent-catalog-session"
                data-testid="torrent-catalog-session"
                className="input-field"
                value={chosen?.id ?? ''}
                onChange={event => chooseSession(event.target.value)}
                disabled={announcing}
                required
              >
                <option value="">Choose a torrent</option>
                {seeds.map(session => (
                  <option key={session.id} value={session.id}>
                    {session.name} · {shortHash(session.infoHash)}
                  </option>
                ))}
              </select>
            </div>
            <div>
              <label className="label" htmlFor="torrent-catalog-category">
                Category
              </label>
              <select
                id="torrent-catalog-category"
                data-testid="torrent-catalog-category"
                className="input-field"
                value={category}
                onChange={event => setCategory(event.target.value)}
                disabled={announcing || !chosen}
              >
                {['other', 'movies', 'tv', 'music', 'games', 'software', 'books', 'adult'].map(
                  option => (
                    <option key={option} value={option}>
                      {option}
                    </option>
                  ),
                )}
              </select>
            </div>
            {chosen && (
              <div id="torrent-catalog-preview" className="space-y-1 text-xs text-gray-300 break-all" data-testid="torrent-catalog-preview">
                <p>This permanent public listing links your wallet to the torrent. Check for private details before signing.</p>
                <p>Name: <bdi className="whitespace-pre-wrap">{chosen.catalogPreview.name}</bdi></p>
                <p>Info hash: <span className="font-mono">{chosen.infoHash}</span></p>
                <p>Size: {chosen.sizeBytes} bytes · Category: {category}</p>
                {chosen.catalogPreview.tracker ? (
                  <p>Tracker: <span className="font-mono">{chosen.catalogPreview.tracker}</span></p>
                ) : (
                  <p className="text-amber-300">No tracker will be published. Downloaders may not find peers.</p>
                )}
                <p>Cost: {chosen.catalogPreview.tracker ? '2 sats' : '1 sat'} plus the network fee.</p>
              </div>
            )}
            <div className="grid grid-cols-2 gap-2">
              <div>
                <label className="label" htmlFor="torrent-catalog-passphrase">
                  Wallet passphrase
                </label>
                <input
                  id="torrent-catalog-passphrase"
                  data-testid="torrent-catalog-passphrase"
                  type="password"
                  className="input-field"
                  value={passphrase}
                  onChange={event => setPassphrase(event.target.value)}
                  autoComplete="current-password"
                  aria-describedby={chosen ? 'torrent-catalog-preview' : undefined}
                  disabled={announcing || !chosen}
                  required
                />
              </div>
              <div>
                <label className="label" htmlFor="torrent-catalog-otp">
                  2FA code <span className="text-gray-400 font-normal">(if enabled)</span>
                </label>
                <input
                  id="torrent-catalog-otp"
                  data-testid="torrent-catalog-otp"
                  type="text"
                  inputMode="numeric"
                  maxLength={6}
                  className="input-field font-mono"
                  value={otpCode}
                  onChange={event => setOtpCode(event.target.value.replace(/\D/g, ''))}
                  placeholder="000000"
                  disabled={announcing || !chosen}
                />
              </div>
            </div>
            {announceError && (
              <p className="text-xs text-red-400" data-testid="torrent-catalog-announce-error">
                {announceError}
              </p>
            )}
            <button
              type="submit"
              className="btn-primary text-xs"
              aria-describedby={chosen ? 'torrent-catalog-preview' : undefined}
              disabled={announcing || !passphrase.trim() || !chosen}
              data-testid="torrent-catalog-announce"
            >
              {announcing ? 'Announcing…' : 'Announce on-chain'}
            </button>
          </>
        )}
      </form>
      {announcement && (
        <p className="text-xs text-emerald-400 break-all" data-testid="torrent-catalog-result">
          {announcement}
        </p>
      )}
    </div>
  )
}
