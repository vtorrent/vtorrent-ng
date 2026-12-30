import { isTauri, tauriInvoke } from '../api'

export interface TorrentCatalogEntry {
  infoHash: string
  name: string
  totalSize: number
  category: string
  publisher: string | null
  tracker: string | null
  txid: string
  blockHeight: number
  blockHash: string
  announcedAt: number
}

export interface TorrentCatalogAnnouncement {
  txid: string
  infoHash: string
  totalSize: number
  name: string
  tracker: string | null
  feeSatoshis: number
  relayed: boolean
}

export interface TorrentCatalogAvailability {
  seeders: number | null
  leechers: number | null
  checkedAt: number
  error: string | null
}

function camelEntry(raw: Record<string, unknown>): TorrentCatalogEntry {
  return {
    infoHash: String(raw.info_hash ?? ''),
    name: String(raw.name ?? ''),
    totalSize: Number(raw.total_size ?? 0),
    category: String(raw.category ?? '') || 'other',
    publisher: typeof raw.publisher === 'string' && raw.publisher ? raw.publisher : null,
    tracker: typeof raw.tracker === 'string' ? raw.tracker : null,
    txid: String(raw.txid ?? ''),
    blockHeight: Number(raw.block_height ?? 0),
    blockHash: String(raw.block_hash ?? ''),
    announcedAt: Number(raw.announced_at ?? 0),
  }
}

/** On-chain torrent announcements indexed by the embedded node. Tauri-only. */
export async function listTorrentCatalog(): Promise<TorrentCatalogEntry[]> {
  if (!isTauri()) {
    throw new Error('The on-chain torrent catalog requires the desktop app')
  }
  const raw = await tauriInvoke<Record<string, unknown>[]>('list_torrent_catalog')
  return (raw ?? []).map(camelEntry)
}

export function validateDiscoverTracker(tracker: string): Promise<boolean> {
  return tauriInvoke<boolean>('validate_discover_tracker', { tracker })
}

/** Best-effort tracker scrape for one listing. */
export async function getTorrentCatalogAvailability(
  infoHash: string,
  tracker: string,
): Promise<TorrentCatalogAvailability> {
  if (!isTauri()) {
    throw new Error('Tracker availability requires the desktop app')
  }
  const raw = await tauriInvoke<Record<string, unknown>>(
    'get_torrent_catalog_availability',
    { infoHash, tracker },
  )
  return {
    seeders: raw.seeders == null ? null : Number(raw.seeders),
    leechers: raw.leechers == null ? null : Number(raw.leechers),
    checkedAt: Number(raw.checked_at ?? 0),
    error: typeof raw.error === 'string' ? raw.error : null,
  }
}

/** Announce the selected public seed after the node rechecks the preview. */
export async function announceTorrentCatalog(request: {
  infoHash: string
  name: string
  totalSize: number
  category: string
  selection: { sessionId: string; tracker: string | null }
  passphrase: string
  otpCode?: string
}): Promise<TorrentCatalogAnnouncement> {
  if (!isTauri()) {
    throw new Error('The on-chain torrent catalog requires the desktop app')
  }
  const raw = await tauriInvoke<Record<string, unknown>>('announce_torrent_catalog', request)
  return {
    txid: String(raw.txid ?? ''),
    infoHash: String(raw.info_hash ?? request.infoHash),
    totalSize: Number(raw.total_size ?? request.totalSize),
    name: String(raw.name ?? request.name),
    tracker: typeof raw.tracker === 'string' ? raw.tracker : null,
    feeSatoshis: Number(raw.fee_satoshis ?? 0),
    relayed: raw.relayed === true,
  }
}
