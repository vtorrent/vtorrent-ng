import { useState } from 'react'
import { Link } from 'react-router-dom'
import { describeError } from '../api'
import { addTorrent } from '../hooks/useNode'
import type { ChatMagnetCard as ChatMagnetCardData } from '../hooks/useChat'

export function formatMagnetSize(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  return `${bytes} B`
}

export function shortMagnetHash(hash: string): string {
  return hash.length > 16 ? `${hash.slice(0, 8)}…${hash.slice(-8)}` : hash
}

interface ChatMagnetCardProps {
  messageId: string
  card: ChatMagnetCardData
  walletAddress: string | null
}

export default function ChatMagnetCard({
  messageId,
  card,
  walletAddress,
}: ChatMagnetCardProps): JSX.Element {
  const [downloading, setDownloading] = useState(false)
  const [added, setAdded] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const address = walletAddress?.trim() ?? ''
  const canDownload = address.length > 0 && !downloading && !added

  const handleDownload = async () => {
    if (!canDownload) return
    setDownloading(true)
    setError(null)
    try {
      await addTorrent(card.magnet, 'magnet', address)
      setAdded(true)
    } catch (reason) {
      setError(describeError(reason, 'Could not add torrent'))
    } finally {
      setDownloading(false)
    }
  }

  return (
    <div
      data-testid={`chat-magnet-card-${messageId}`}
      className="mt-2 space-y-2 rounded-lg border border-navy-700 bg-navy-950/60 p-3 text-xs text-gray-300"
    >
      <div className="space-y-0.5">
        <p className="text-[10px] uppercase tracking-wide text-gray-500">Claimed torrent</p>
        <p>
          <span className="text-gray-400">Claimed name: </span>
          <span data-testid={`chat-magnet-name-${messageId}`} className="break-words text-gray-200">
            {card.name}
          </span>
        </p>
        {card.totalSize != null && (
          <p>
            <span className="text-gray-400">Claimed size: </span>
            <span data-testid={`chat-magnet-size-${messageId}`}>
              {formatMagnetSize(card.totalSize)}
            </span>
          </p>
        )}
        <p>
          <span className="text-gray-400">Info hash: </span>
          <code data-testid={`chat-magnet-hash-${messageId}`} className="font-mono text-gray-400">
            {shortMagnetHash(card.infoHash)}
          </code>
        </p>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <button
          type="button"
          data-testid={`chat-magnet-download-${messageId}`}
          disabled={!canDownload}
          onClick={() => void handleDownload()}
          className="rounded-lg bg-vtorrent-500 px-3 py-1.5 text-xs font-medium text-white disabled:opacity-50"
        >
          Download
        </button>
        {address.length === 0 && (
          <p data-testid={`chat-magnet-wallet-reason-${messageId}`} className="text-amber-300">
            Unlock a wallet address to download
          </p>
        )}
      </div>
      {error && (
        <p data-testid={`chat-magnet-error-${messageId}`} role="alert" className="text-red-300">
          {error}
        </p>
      )}
      {added && (
        <div
          data-testid={`chat-magnet-added-${messageId}`}
          className="flex flex-wrap items-center gap-2 text-emerald-300"
        >
          <span>Torrent added</span>
          <Link to="/torrents" className="underline">
            View torrents
          </Link>
        </div>
      )}
    </div>
  )
}
