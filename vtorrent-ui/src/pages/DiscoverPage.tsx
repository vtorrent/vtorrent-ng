import { useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router-dom'
import { Check, Compass, Copy, Plus, Search, Users } from 'lucide-react'
import { formatInvokeError } from '../api'
import { addTorrent } from '../hooks/useNode'
import {
  getTorrentCatalogAvailability,
  listTorrentCatalog,
  type TorrentCatalogAvailability,
  type TorrentCatalogEntry,
} from '../hooks/useTorrentCatalog'

const CATEGORIES = ['all', 'other', 'movies', 'tv', 'music', 'games', 'software', 'books', 'adult']

function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  return `${bytes} B`
}

function shortHash(hash: string): string {
  return hash.length > 16 ? `${hash.slice(0, 8)}…${hash.slice(-8)}` : hash
}

function trackerHost(entry: TorrentCatalogEntry): string {
  if (!entry.tracker) return 'no tracker'
  try {
    return new URL(entry.tracker).host
  } catch {
    return entry.tracker
  }
}

function magnet(entry: TorrentCatalogEntry): string {
  const tracker = entry.tracker ? `&tr=${encodeURIComponent(entry.tracker)}` : ''
  return `magnet:?xt=urn:btih:${entry.infoHash}&dn=${encodeURIComponent(entry.name)}${tracker}`
}

function duplicateKey(entry: TorrentCatalogEntry): string {
  return `${entry.name.trim().toLowerCase()}|${entry.totalSize}`
}

function AvailabilityBadge({ entry }: { entry: TorrentCatalogEntry }) {
  const supported = !!entry.tracker && /^https?:/i.test(entry.tracker)
  const [value, setValue] = useState<'loading' | TorrentCatalogAvailability | null>(
    supported ? 'loading' : null,
  )
  useEffect(() => {
    if (!supported) return
    let cancelled = false
    void (async () => {
      try {
        const result = await getTorrentCatalogAvailability(entry.infoHash, entry.tracker!)
        if (!cancelled) setValue(result)
      } catch {
        if (!cancelled) setValue(null)
      }
    })()
    return () => {
      cancelled = true
    }
  }, [entry.infoHash, entry.tracker, supported])

  const label =
    value === 'loading'
      ? 'Checking peers…'
      : value && value.seeders != null
        ? `${value.seeders} seeders · ${value.leechers ?? 0} leechers`
        : 'Peers unknown'
  return (
    <span className="flex items-center gap-1" data-testid="discover-availability">
      <Users size={11} /> {label}
    </span>
  )
}

export default function DiscoverPage() {
  const [entries, setEntries] = useState<TorrentCatalogEntry[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [query, setQuery] = useState('')
  const [category, setCategory] = useState('all')
  const [sort, setSort] = useState<'newest' | 'name' | 'size'>('newest')
  const [adding, setAdding] = useState('')
  const [added, setAdded] = useState('')
  const [copied, setCopied] = useState('')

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

  const duplicates = useMemo(() => {
    const counts = new Map<string, number>()
    for (const entry of entries) {
      const key = duplicateKey(entry)
      counts.set(key, (counts.get(key) ?? 0) + 1)
    }
    return counts
  }, [entries])

  const visible = useMemo(() => {
    const needle = query.trim().toLowerCase()
    const filtered = entries.filter(entry => {
      if (category !== 'all' && entry.category !== category) return false
      if (!needle) return true
      return (
        entry.name.toLowerCase().includes(needle) ||
        (entry.publisher ?? '').toLowerCase().includes(needle)
      )
    })
    switch (sort) {
      case 'name':
        return filtered.sort((a, b) => a.name.localeCompare(b.name))
      case 'size':
        return filtered.sort((a, b) => b.totalSize - a.totalSize)
      default:
        return filtered.sort((a, b) => b.announcedAt - a.announcedAt)
    }
  }, [entries, query, category, sort])

  const copyMagnet = async (entry: TorrentCatalogEntry) => {
    try {
      await navigator.clipboard.writeText(magnet(entry))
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
      await addTorrent(magnet(entry), 'magnet', '')
      setAdded(`Added ${entry.name}`)
    } catch (reason) {
      setError(formatInvokeError(reason, 'Could not add the catalog torrent'))
    } finally {
      setAdding('')
    }
  }

  return (
    <div className="p-6 space-y-6">
      <div className="flex items-center justify-between gap-3">
        <div>
          <h1 className="text-xl font-bold text-white flex items-center gap-2">
            <Compass size={18} className="text-vtorrent-400" /> Discover
          </h1>
          <p className="text-sm text-gray-400 mt-0.5">
            Torrents announced on the VTR chain. Browsing is free; downloads require the holding
            policy shown on the Torrents page.
          </p>
        </div>
        <Link to="/torrents" className="btn-secondary text-xs">
          My torrents
        </Link>
      </div>

      <div className="card grid gap-3 sm:grid-cols-[1fr_auto_auto]">
        <label className="relative block">
          <span className="sr-only">Search torrents</span>
          <Search size={14} className="absolute left-3 top-1/2 -translate-y-1/2 text-gray-400" />
          <input
            className="input-field pl-9"
            placeholder="Search by name or publisher"
            value={query}
            onChange={event => setQuery(event.target.value)}
            data-testid="discover-search"
          />
        </label>
        <select
          className="input-field"
          value={category}
          onChange={event => setCategory(event.target.value)}
          aria-label="Category"
          data-testid="discover-category"
        >
          {CATEGORIES.map(value => (
            <option key={value} value={value}>
              {value === 'all' ? 'All categories' : value}
            </option>
          ))}
        </select>
        <select
          className="input-field"
          value={sort}
          onChange={event => {
            const value = event.target.value
            if (value === 'newest' || value === 'name' || value === 'size') setSort(value)
          }}
          aria-label="Sort"
          data-testid="discover-sort"
        >
          <option value="newest">Newest</option>
          <option value="name">Name</option>
          <option value="size">Largest</option>
        </select>
      </div>

      {error && (
        <p className="text-xs text-red-400" data-testid="discover-error">
          {error}
        </p>
      )}
      {added && <p className="text-xs text-emerald-400">{added}</p>}

      {loading ? (
        <p className="text-sm text-gray-400">Loading announcements…</p>
      ) : visible.length === 0 ? (
        <p className="text-sm text-gray-400">
          No announcements match this filter. Try a different search or category.
        </p>
      ) : (
        <ul className="space-y-3" data-testid="discover-list">
          {visible.map(entry => (
            <li key={entry.txid} className="card" data-testid="discover-entry">
              <div className="flex items-start gap-3">
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <p className="text-sm font-medium text-white truncate">
                      {entry.name || 'unnamed torrent'}
                    </p>
                    <span className="rounded-full border border-navy-700/60 px-2 py-0.5 text-[10px] uppercase tracking-wide text-vtorrent-300">
                      {entry.category}
                    </span>
                    {(duplicates.get(duplicateKey(entry)) ?? 0) > 1 && (
                      <span
                        className="rounded-full border border-amber-500/30 px-2 py-0.5 text-[10px] text-amber-300"
                        data-testid="discover-duplicate"
                      >
                        Possible duplicate
                      </span>
                    )}
                  </div>
                  <p className="text-[11px] text-gray-400 font-mono mt-1">
                    {shortHash(entry.infoHash)} · {formatBytes(entry.totalSize)} · block{' '}
                    {entry.blockHeight} · {trackerHost(entry)}
                  </p>
                  <p className="text-[11px] text-gray-400 mt-1 flex flex-wrap items-center gap-2">
                    {entry.publisher ? (
                      <button
                        type="button"
                        className="hover:text-vtorrent-300 underline-offset-2 hover:underline"
                        title="Filter by this publisher"
                        onClick={() => setQuery(entry.publisher ?? '')}
                      >
                        by {shortHash(entry.publisher)}
                      </button>
                    ) : (
                      <span>publisher unknown</span>
                    )}
                    <AvailabilityBadge entry={entry} />
                  </p>
                </div>
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    className="btn-secondary text-xs flex items-center gap-1"
                    onClick={() => void copyMagnet(entry)}
                  >
                    {copied === entry.infoHash ? <Check size={11} /> : <Copy size={11} />}
                    {copied === entry.infoHash ? 'Copied' : 'Magnet'}
                  </button>
                  <button
                    type="button"
                    className="btn-primary text-xs flex items-center gap-1"
                    onClick={() => void handleAdd(entry)}
                    disabled={adding === entry.infoHash}
                  >
                    <Plus size={11} />
                    {adding === entry.infoHash ? 'Adding…' : 'Add'}
                  </button>
                </div>
              </div>
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}
