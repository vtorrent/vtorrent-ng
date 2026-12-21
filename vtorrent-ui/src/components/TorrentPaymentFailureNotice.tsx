import { useRef, useState } from 'react'
import { AlertCircle, RefreshCw } from 'lucide-react'
import { describeError } from '../api'
import { retryTorrentIncentivePayment, type TorrentSession } from '../hooks/useNode'

interface Props {
  torrent: Pick<
    TorrentSession,
    'id' | 'name' | 'vtrFailedPaymentPeers' | 'vtrLastPaymentError' | 'vtrNextPaymentRetryAt'
  >
  onRetried?: () => void
  canRetry?: boolean
}

export default function TorrentPaymentFailureNotice({ torrent, onRetried, canRetry = true }: Props) {
  const [pending, setPending] = useState(false)
  const [retried, setRetried] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const inFlightRef = useRef(false)

  const failedPeers = torrent.vtrFailedPaymentPeers
  const lastError = torrent.vtrLastPaymentError
  if (failedPeers <= 0 && !lastError) return null

  const retryDate = torrent.vtrNextPaymentRetryAt > 0
    ? new Date(torrent.vtrNextPaymentRetryAt * 1000)
    : null
  const retryText = retryDate && !Number.isNaN(retryDate.getTime())
    ? retryDate.toLocaleString()
    : null
  const title = failedPeers > 0
    ? `${failedPeers} ${failedPeers === 1 ? 'peer' : 'peers'} failed to receive payment`
    : 'Incentive payment failed'

  const handleRetry = async () => {
    if (inFlightRef.current) return
    inFlightRef.current = true
    setPending(true)
    setError(null)
    setRetried(false)
    try {
      await retryTorrentIncentivePayment(torrent.id)
      setRetried(true)
      onRetried?.()
    } catch (reason) {
      setError(describeError(reason, 'Could not request payment retry'))
    } finally {
      inFlightRef.current = false
      setPending(false)
    }
  }

  return (
    <div
      data-testid={`torrent-payment-failure-${torrent.id}`}
      className="mt-3 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-200"
    >
      <div className="flex items-start gap-2">
        <AlertCircle size={14} className="mt-0.5 flex-shrink-0 text-amber-400" />
        <div className="min-w-0 flex-1 space-y-1">
          <p className="font-medium text-amber-200">{title}</p>
          {lastError && <p className="break-words text-amber-100/90">{lastError}</p>}
          {canRetry && retryText && <p className="text-amber-300/80">Next retry: {retryText}</p>}
          {canRetry && retried && (
            <p role="status" className="text-emerald-300">
              Retry requested; the next settlement pass will retry.
            </p>
          )}
          {error && (
            <p role="alert" className="text-red-400">
              {error}
            </p>
          )}
        </div>
        {canRetry && (
          <button
            type="button"
            data-testid={`torrent-retry-payment-${torrent.id}`}
            disabled={pending}
            title={`Retry payment for ${torrent.name}`}
            onClick={() => void handleRetry()}
            className="btn-secondary flex flex-shrink-0 items-center gap-1 text-xs disabled:cursor-not-allowed disabled:opacity-50"
          >
            <RefreshCw size={12} className={pending ? 'animate-spin' : ''} />
            Retry payment
          </button>
        )}
      </div>
    </div>
  )
}
