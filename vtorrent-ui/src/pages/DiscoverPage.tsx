import { useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router-dom'
import { Bookmark, Check, Compass, Copy, Plus, Search, Star, Users } from 'lucide-react'
import { formatInvokeError } from '../api'
import SelectField from '../components/SelectField'
import { addTorrent, pauseTorrent } from '../hooks/useNode'
import { useTorrentDiscovery, verifiedListing } from '../hooks/useTorrentDiscovery'
import {
  readDiscoverList,
  toggleDiscoverList,
  type DiscoverListName,
} from '../utils/discoverLists'
import {
  getTorrentCatalogAvailability,
  listTorrentCatalog,
  validateDiscoverTracker,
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

function magnet(entry: TorrentCatalogEntry, url = entry.tracker): string {
  const tracker = url ? `&tr=${encodeURIComponent(url)}` : ''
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

function TrackerReview({ busy, replacing, cancel, add }: {
  busy: boolean
  replacing: boolean
  cancel: () => void
  add: (tracker: string | null) => void
}) {
  const [value, setValue] = useState('')
  const tracker = value.trim()
  return (
    <form
      className="mt-3 space-y-2 border-t border-navy-700 pt-3 text-xs"
      onSubmit={event => {
        event.preventDefault()
        if (tracker && !busy) add(tracker)
      }}
    >
      {!replacing && (
        <p className="text-amber-300" role="status">
          No tracker listed. On public testnet, this download may never find a peer because DHT is disabled.
        </p>
      )}
      <p className="text-gray-400">
        Use a trusted public HTTP(S) tracker without credentials or tokens. It receives your IP address
        and the torrent hash. Your client saves this URL with the download. The listing and copied
        magnet stay unchanged.
      </p>
      <label className="block text-gray-300">
        Tracker URL
        <input
          className="input-field mt-1"
          placeholder="https://tracker.example/announce"
          autoComplete="off"
          spellCheck={false}
          disabled={busy}
          value={value}
          onChange={event => setValue(event.target.value)}
        />
      </label>
      <div className="flex flex-wrap gap-2">
        <button className="btn-primary" disabled={!tracker || busy}>Add with tracker</button>
        {!replacing && (
          <button type="button" className="btn-secondary" disabled={busy} onClick={() => add(null)}>
            Add without tracker
          </button>
        )}
        <button type="button" className="btn-secondary" disabled={busy} onClick={cancel}>Cancel</button>
      </div>
    </form>
  )
}

export default function DiscoverPage() {
  const { status, change } = useTorrentDiscovery()
  const [entries, setEntries] = useState<TorrentCatalogEntry[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [query, setQuery] = useState('')
  const [category, setCategory] = useState('all')
  const [sort, setSort] = useState<'newest' | 'name' | 'size'>('newest')
  const [adding, setAdding] = useState('')
  const [review, setReview] = useState<string | null>(null)
  const [reviewSession, setReviewSession] = useState<string | undefined>()
  const [reviewError, setReviewError] = useState('')
  const [added, setAdded] = useState('')
  const [copied, setCopied] = useState('')
  const [favorites, setFavorites] = useState<string[]>(() => readDiscoverList('favorites'))
  const [watchlist, setWatchlist] = useState<string[]>(() => readDiscoverList('watchlist'))
  const [listFilter, setListFilter] = useState<'all' | DiscoverListName>('all')
  const favoriteSet = useMemo(() => new Set(favorites), [favorites])
  const watchlistSet = useMemo(() => new Set(watchlist), [watchlist])

  const toggleList = (list: DiscoverListName, infoHash: string) => {
    const next = toggleDiscoverList(list, infoHash)
    if (list === 'favorites') setFavorites(next)
    else setWatchlist(next)
  }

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
      const hash = entry.infoHash.toLowerCase()
      if (listFilter === 'favorites' && !favoriteSet.has(hash)) return false
      if (listFilter === 'watchlist' && !watchlistSet.has(hash)) return false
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
  }, [entries, query, category, sort, listFilter, favoriteSet, watchlistSet])

  const copyMagnet = async (entry: TorrentCatalogEntry) => {
    try {
      await navigator.clipboard.writeText(magnet(entry))
      setCopied(entry.infoHash)
    } catch (reason) {
      setError(formatInvokeError(reason, 'Could not copy the magnet link'))
    }
  }

  const reviewTracker = (txid: string | null, sessionId?: string) => {
    setError('')
    setReviewError('')
    setAdded('')
    setReview(txid)
    setReviewSession(sessionId)
  }

  type Action =
    | { kind: 'ordinary'; tracker?: string | null; sessionId?: string }
    | { kind: 'lookup'; listing: NonNullable<ReturnType<typeof verifiedListing>>; sessionId?: string }
    | { kind: 'cancel'; sessionId: string }

  const handleAdd = async (entry: TorrentCatalogEntry, action: Action) => {
    setAdding(entry.infoHash)
    setAdded('')
    setError('')
    setReviewError('')
    try {
      const { sessionId } = action
      if (action.kind === 'cancel') {
        await pauseTorrent(action.sessionId)
      } else if (action.kind === 'lookup') {
        await change(sessionId
          ? { action: 'retry', sessionId, listing: action.listing }
          : { action: 'add', listing: action.listing, walletAddress: '' })
      } else {
        const { tracker } = action
        if (tracker && !(await validateDiscoverTracker(tracker).catch(() => false))) {
          setReviewError('Enter a public HTTP(S) tracker that resolves, with no credentials, query, or path other than /announce.')
          return
        }
        if (sessionId) {
          if (!tracker) return
          await change({ action: 'tracker', sessionId, tracker })
        } else {
          await addTorrent(magnet(entry, tracker ?? entry.tracker), 'magnet', '')
        }
      }
      setReview(null)
      setAdded(`${action.kind === 'cancel' ? 'Paused' : sessionId ? 'Updated' : 'Added'} ${entry.name}`)
    } catch (reason) {
      const message = formatInvokeError(reason, 'Could not add the catalog torrent')
      if (action.kind === 'lookup' && !action.sessionId) {
        reviewTracker(entry.txid)
        setReviewError(message)
      } else if (review === entry.txid) setReviewError(message)
      else setError(message)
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

      <div className="card grid gap-3 sm:grid-cols-[minmax(0,1fr)_10rem_8rem]">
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
        <SelectField
          className="input-field"
          value={category}
          onChange={setCategory}
          aria-label="Category"
          data-testid="discover-category"
          options={CATEGORIES.map(value => ({
            value,
            label: value === 'all' ? 'All categories' : value,
          }))}
        />
        <SelectField
          className="input-field"
          value={sort}
          onChange={value => {
            if (value === 'newest' || value === 'name' || value === 'size') setSort(value)
          }}
          aria-label="Sort"
          data-testid="discover-sort"
          options={[
            { value: 'newest', label: 'Newest' },
            { value: 'name', label: 'Name' },
            { value: 'size', label: 'Largest' },
          ]}
        />
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-1 rounded-xl border border-slate-700 p-1">
          {([
            { value: 'all', label: 'All' },
            { value: 'favorites', label: `Favorites (${favorites.length})` },
            { value: 'watchlist', label: `Watchlist (${watchlist.length})` },
          ] as const).map(item => (
            <button
              key={item.value}
              type="button"
              aria-pressed={listFilter === item.value}
              onClick={() => setListFilter(item.value)}
              className={`px-3 py-1.5 rounded-lg text-xs font-medium transition-all ${
                listFilter === item.value
                  ? 'bg-vtorrent-500/15 text-vtorrent-300'
                  : 'text-gray-400 hover:text-gray-200'
              }`}
            >
              {item.label}
            </button>
          ))}
        </div>
        <span className="text-[11px] text-gray-400">
          Favorites and watchlist are saved locally on this device.
        </span>
      </div>

      {error && (
        <p role="alert" className="text-xs text-red-400" data-testid="discover-error">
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
          {visible.map(entry => {
            const listing = verifiedListing(status, entry)
            const session = !entry.tracker && status?.available ? status.sessions.find(row => row.infoHash === entry.infoHash) : undefined
            const active = session && ['finding', 'Finding a seed', 'queued', 'downloading', 'connecting'].includes(session.status)
            const reviewing = review === entry.txid && reviewSession === session?.sessionId
            const discovery = status && !entry.tracker
            return (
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
                    {discovery && (
                      <span>{!status.available ? 'Unavailable' : !status.settings.find ? 'Off' : listing ? 'Verified for lookup' : 'Waiting for verified metadata'}</span>
                    )}
                    {session && <span>{session.status === 'finding' ? 'Finding a seed' : session.status}</span>}
                    {(listing || session) && (
                      <button type="button" className="text-vtorrent-300 hover:underline" disabled={!!adding || reviewing}
                        onClick={() => reviewTracker(entry.txid, session?.sessionId)}>Use a tracker</button>
                    )}
                    {entry.tracker && (
                      <button
                        type="button"
                        className="text-vtorrent-300 hover:underline"
                        disabled={!!adding || review === entry.txid}
                        onClick={() => reviewTracker(entry.txid)}
                      >
                        Use another tracker
                      </button>
                    )}
                  </p>
                  {listing && <p className="mt-1 text-[11px] text-gray-400">Only the metadata is verified. A seed may be unreachable. Lookup reveals this listing to your neighbor and contacted seeds, and your address to the seed.</p>}
                </div>
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    className="p-2 rounded-lg text-gray-400 hover:text-amber-300 hover:bg-navy-800/60 transition-colors"
                    data-testid={`discover-favorite-${entry.txid}`}
                    aria-label={
                      favoriteSet.has(entry.infoHash.toLowerCase())
                        ? `Remove ${entry.name} from favorites`
                        : `Add ${entry.name} to favorites`
                    }
                    aria-pressed={favoriteSet.has(entry.infoHash.toLowerCase())}
                    title="Favorite (saved locally)"
                    onClick={() => toggleList('favorites', entry.infoHash)}
                  >
                    <Star
                      size={14}
                      className={
                        favoriteSet.has(entry.infoHash.toLowerCase())
                          ? 'fill-amber-400 text-amber-400'
                          : ''
                      }
                    />
                  </button>
                  <button
                    type="button"
                    className="p-2 rounded-lg text-gray-400 hover:text-sky-300 hover:bg-navy-800/60 transition-colors"
                    data-testid={`discover-watchlist-${entry.txid}`}
                    aria-label={
                      watchlistSet.has(entry.infoHash.toLowerCase())
                        ? `Remove ${entry.name} from watchlist`
                        : `Add ${entry.name} to watchlist`
                    }
                    aria-pressed={watchlistSet.has(entry.infoHash.toLowerCase())}
                    title="Watchlist (saved locally)"
                    onClick={() => toggleList('watchlist', entry.infoHash)}
                  >
                    <Bookmark
                      size={14}
                      className={
                        watchlistSet.has(entry.infoHash.toLowerCase())
                          ? 'fill-sky-400 text-sky-400'
                          : ''
                      }
                    />
                  </button>
                  <button
                    type="button"
                    className="btn-secondary text-xs flex items-center gap-1"
                    onClick={() => void copyMagnet(entry)}
                  >
                    {copied === entry.infoHash ? <Check size={11} /> : <Copy size={11} />}
                    {copied === entry.infoHash ? 'Copied' : 'Magnet'}
                  </button>
                  {session ? (
                    <>
                      {!active && <button type="button" className="btn-primary text-xs" disabled={!listing || !!adding || reviewing}
                        onClick={() => listing && void handleAdd(entry, { kind: 'lookup', listing, sessionId: session.sessionId })}>Try again</button>}
                      {!reviewing && <button type="button" className="btn-secondary text-xs" disabled={!!adding}
                        onClick={() => void handleAdd(entry, { kind: 'cancel', sessionId: session.sessionId })}>Cancel</button>}
                    </>
                  ) : <button
                    type="button"
                    className="btn-primary text-xs flex items-center gap-1"
                    onClick={() => {
                      reviewTracker(entry.tracker || listing ? null : entry.txid)
                      if (entry.tracker) void handleAdd(entry, { kind: 'ordinary' })
                      else if (listing) void handleAdd(entry, { kind: 'lookup', listing })
                    }}
                    disabled={!!adding || reviewing}
                  >
                    <Plus size={11} />
                    {adding === entry.infoHash ? 'Adding…' : 'Add'}
                  </button>}
                </div>
              </div>
              {reviewing && (
                <>
                  <TrackerReview
                    busy={!!adding}
                    replacing={!!entry.tracker || !!reviewSession}
                    cancel={() => reviewTracker(null)}
                    add={tracker => void handleAdd(entry, { kind: 'ordinary', tracker, sessionId: reviewSession })}
                  />
                  {reviewError && <p role="alert" className="mt-2 text-xs text-red-400">{reviewError}</p>}
                </>
              )}
            </li>
            )
          })}
        </ul>
      )}
    </div>
  )
}
