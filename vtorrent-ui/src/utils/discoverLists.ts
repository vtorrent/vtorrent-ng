export type DiscoverListName = 'favorites' | 'watchlist'

const STORAGE_KEYS: Record<DiscoverListName, string> = {
  favorites: 'vtorrent.discover.favorites',
  watchlist: 'vtorrent.discover.watchlist',
}

const MAX_ITEMS = 512

function normalizeHash(value: unknown): string | null {
  if (typeof value !== 'string') return null
  const normalized = value.trim().toLowerCase()
  return /^[0-9a-f]{40}$/.test(normalized) ? normalized : null
}

function sanitize(raw: unknown): string[] {
  if (!Array.isArray(raw)) return []
  const seen = new Set<string>()
  const result: string[] = []
  for (const value of raw) {
    const hash = normalizeHash(value)
    if (!hash || seen.has(hash)) continue
    seen.add(hash)
    result.push(hash)
    if (result.length >= MAX_ITEMS) break
  }
  return result
}

export function readDiscoverList(
  list: DiscoverListName,
  storage: Pick<Storage, 'getItem'> = window.localStorage
): string[] {
  try {
    const raw = storage.getItem(STORAGE_KEYS[list])
    if (!raw) return []
    return sanitize(JSON.parse(raw))
  } catch {
    return []
  }
}

export function toggleDiscoverList(
  list: DiscoverListName,
  infoHash: string,
  storage: Pick<Storage, 'getItem' | 'setItem'> = window.localStorage
): string[] {
  const hash = normalizeHash(infoHash)
  if (!hash) return readDiscoverList(list, storage)
  const current = readDiscoverList(list, storage)
  const next = current.includes(hash)
    ? current.filter(item => item !== hash)
    : [hash, ...current].slice(0, MAX_ITEMS)
  try {
    storage.setItem(STORAGE_KEYS[list], JSON.stringify(next))
  } catch {
    // Storage may be unavailable; the in-memory list still updates this session.
  }
  return next
}
