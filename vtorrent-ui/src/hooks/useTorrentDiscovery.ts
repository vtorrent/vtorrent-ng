import { useEffect, useRef, useState } from 'react'
import { isTauri, tauriInvoke } from '../api'
import type { TorrentCatalogEntry } from './useTorrentCatalog'

type Listing = Pick<TorrentCatalogEntry, 'infoHash' | 'blockHash' | 'txid'> & { network: string }
type Settings = { find: boolean; help: boolean; share: boolean; kib: number }
type Status = {
  available: boolean
  settings: Settings
  verified: Listing[]
  seeds: { listing: Listing; sessionId: string; files: string[]; enabled: boolean }[]
  sessions: { sessionId: string; infoHash: string; status: string }[]
  sent: number
  received: number
  drops: number
  lastFailure: string | null
}
type Change =
  | { action: 'settings'; settings: Settings }
  | { action: 'consent'; listing: Listing; sessionId: string; enabled: boolean }
  | { action: 'add'; listing: Listing; walletAddress: string; downloadDir?: string }
  | { action: 'retry'; listing: Listing; sessionId: string }
  | { action: 'tracker'; sessionId: string; tracker: string }

function invoke(request: Change | { action: 'status' }) {
  return tauriInvoke<Status>('torrent_discovery', { request })
}

export function verifiedListing(status: Status | null, entry: TorrentCatalogEntry) {
  if (!status?.available || !status.settings.find || entry.tracker || !entry.txid || !entry.blockHash || !entry.infoHash) return
  const matches = status.verified.filter(row => row.txid === entry.txid &&
    row.blockHash === entry.blockHash && row.infoHash === entry.infoHash)
  if (matches.length !== 1 || !matches[0].network) return
  const { network, blockHash, txid, infoHash } = matches[0]
  return { network, blockHash, txid, infoHash }
}

export function useTorrentDiscovery() {
  const [status, setStatus] = useState<Status | null>(null)
  const generation = useRef(0)
  const writing = useRef(false)

  useEffect(() => {
    if (!isTauri()) return
    let disposed = false
    let timer: ReturnType<typeof setTimeout>
    async function poll() {
      if (!writing.current) {
        const start = generation.current
        const result = await invoke({ action: 'status' }).catch(() => null)
        if (disposed) return
        if (start === generation.current) {
          setStatus(previous => result ?? (previous && { ...previous, available: false, verified: [], sessions: [] }))
        }
      }
      timer = setTimeout(poll, 3000)
    }
    void poll()
    return () => { disposed = true; clearTimeout(timer) }
  }, [])

  async function change(request: Change) {
    if (writing.current) throw new Error('Discovery update in progress')
    writing.current = true
    generation.current++
    try {
      const result = await invoke(request)
      if (!result?.available) {
        setStatus(result ?? null)
        throw new Error('Unavailable')
      }
      setStatus(result)
    } finally {
      writing.current = false
    }
  }
  return { status, change }
}
