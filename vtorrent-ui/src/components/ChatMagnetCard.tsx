import { useRef, useState } from 'react'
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

interface ClaimedMagnetMetadataProps {
  heading: string
  name: string
  totalSize: number | null
  infoHash: string
  nameTestId?: string
  sizeTestId?: string
  hashTestId?: string
}

export function ClaimedMagnetMetadata({
  heading,
  name,
  totalSize,
  infoHash,
  nameTestId,
  sizeTestId,
  hashTestId,
}: ClaimedMagnetMetadataProps): JSX.Element {
  return (
    <div className="space-y-0.5">
      <p className="text-[10px] uppercase tracking-wide text-gray-500">{heading}</p>
      <p>
        <span className="text-gray-400">Claimed name: </span>
        <span data-testid={nameTestId} className="break-words text-gray-200">
          {name}
        </span>
      </p>
      {totalSize != null && (
        <p>
          <span className="text-gray-400">Claimed size: </span>
          <span data-testid={sizeTestId}>{formatMagnetSize(totalSize)}</span>
        </p>
      )}
      <p>
        <span className="text-gray-400">Info hash: </span>
        <code data-testid={hashTestId} className="font-mono text-gray-400">
          {shortMagnetHash(infoHash)}
        </code>
      </p>
    </div>
  )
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
  const inFlightRef = useRef(false)
  const address = walletAddress?.trim() ?? ''
  const canDownload = address.length > 0 && !downloading && !added

  const handleDownload = async () => {
    if (!canDownload || inFlightRef.current) return
    inFlightRef.current = true
    setDownloading(true)
    setError(null)
    try {
      await addTorrent(card.magnet, 'magnet', address)
      setAdded(true)
    } catch (reason) {
      setError(describeError(reason, 'Could not add torrent'))
    } finally {
      inFlightRef.current = false
      setDownloading(false)
    }
  }

  return (
    <div
      data-testid={`chat-magnet-card-${messageId}`}
      className="mt-2 space-y-2 rounded-lg border border-navy-700 bg-navy-950/60 p-3 text-xs text-gray-300"
    >
      <ClaimedMagnetMetadata
        heading="Claimed torrent"
        name={card.name}
        totalSize={card.totalSize}
        infoHash={card.infoHash}
        nameTestId={`chat-magnet-name-${messageId}`}
        sizeTestId={`chat-magnet-size-${messageId}`}
        hashTestId={`chat-magnet-hash-${messageId}`}
      />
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
