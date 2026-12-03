import { useState } from 'react'
import { Bitcoin, RefreshCw, Send } from 'lucide-react'
import { useBtcStatus, useBtcAddress, useSendBtc, usePendingBtcSends } from '../hooks/useBtc'

export default function BtcWalletPage() {
  const { status } = useBtcStatus()
  const { address, generate, loading } = useBtcAddress()
  const { send, rebroadcast, loading: sending, error: sendError } = useSendBtc()
  const pending = usePendingBtcSends()
  const [toAddress, setToAddress] = useState('')
  const [amount, setAmount] = useState('')
  const [passphrase, setPassphrase] = useState('')
  const [otpCode, setOtpCode] = useState('')
  const [sent, setSent] = useState<string | null>(null)

  const handleSend = async () => {
    const txid = await send(toAddress, Number(amount), passphrase, otpCode || null)
    if (txid) setSent(txid)
  }

  return (
    <div className="p-6 space-y-6">
      <h1 className="text-2xl font-bold flex items-center gap-2">
        <Bitcoin className="text-amber-400" /> Bitcoin Wallet
      </h1>

      <div className="grid grid-cols-3 gap-4">
        <div className="bg-navy-800 rounded-lg p-4">
          <p className="text-sm text-gray-400">Balance</p>
          <p className="text-2xl font-bold">
            {status?.balanceHidden
              ? '— BTC'
              : `${(status?.balanceSatoshis ?? 0) / 100_000_000} BTC`}
          </p>
          {status?.balanceHidden && (
            <p className="text-xs text-amber-400">
              balance hidden until the wallet can scan it
            </p>
          )}
        </div>
        <div className="bg-navy-800 rounded-lg p-4">
          <p className="text-sm text-gray-400">Sync Height</p>
          <p className="text-2xl font-bold">{status?.bestHeight ?? 0}</p>
        </div>
        <div className="bg-navy-800 rounded-lg p-4">
          <p className="text-sm text-gray-400">Status</p>
          <p className="text-2xl font-bold">
            {status?.initialized ? (status.synced ? 'Synced' : 'Syncing') : 'Not set up'}
          </p>
        </div>
      </div>

      <div className="bg-navy-800 rounded-lg p-4 space-y-3">
        <h2 className="font-semibold">Receive</h2>
        <div className="flex items-center gap-2">
          <code className="flex-1 bg-navy-900 p-2 rounded text-sm break-all">
            {address ?? 'Generate an address'}
          </code>
          <button
            onClick={generate}
            disabled={loading}
            aria-label="Refresh Bitcoin address"
            className="p-2 bg-vtorrent-600 rounded hover:bg-vtorrent-500 disabled:opacity-50"
          >
            <RefreshCw size={16} />
          </button>
        </div>
      </div>

      <div className="bg-navy-800 rounded-lg p-4 space-y-3">
        <h2 className="font-semibold">Send</h2>
        <input
          aria-label="Bitcoin destination address"
          value={toAddress}
          onChange={(e) => setToAddress(e.target.value)}
          placeholder="bc1q destination"
          className="w-full bg-navy-900 p-2 rounded text-sm"
        />
        <input
          aria-label="Amount in satoshis"
          value={amount}
          onChange={(e) => setAmount(e.target.value)}
          placeholder="amount in satoshis"
          className="w-full bg-navy-900 p-2 rounded text-sm"
        />
        <input
          aria-label="Wallet passphrase"
          type="password"
          value={passphrase}
          onChange={(e) => setPassphrase(e.target.value)}
          placeholder="wallet passphrase"
          autoComplete="current-password"
          className="w-full bg-navy-900 p-2 rounded text-sm"
        />
        <input
          aria-label="2FA code"
          value={otpCode}
          onChange={(e) => setOtpCode(e.target.value)}
          placeholder="2FA code (if enabled)"
          inputMode="numeric"
          autoComplete="one-time-code"
          className="w-full bg-navy-900 p-2 rounded text-sm"
        />
        <button
          onClick={handleSend}
          disabled={sending || status?.initialized !== true}
          className="flex items-center gap-2 px-4 py-2 bg-vtorrent-600 rounded hover:bg-vtorrent-500 disabled:opacity-50"
        >
          <Send size={16} /> {sending ? 'Sending...' : 'Send'}
        </button>
        {status?.initialized !== true && (
          <p className="text-sm text-gray-400">
            The Bitcoin wallet is not set up yet, so there is nothing to send from. It is
            created when the node starts with Bitcoin support enabled.
          </p>
        )}
        {sendError && <p className="text-sm text-red-400">{sendError}</p>}
        {sent && <p className="text-sm text-amber-400">Submitted; acceptance and confirmation are unconfirmed. TXID: {sent}</p>}
      </div>

      {pending.length > 0 && (
        <div className="bg-navy-800 rounded-lg p-4 space-y-3">
          <h2 className="font-semibold">Unconfirmed sends</h2>
          <p className="text-xs text-gray-400">
            These transactions may still reach the network. Their inputs stay unavailable
            until a scan observes the spend. Retrying does not release them.
          </p>
          {pending.map((entry) => (
            <div key={entry.txid} className="flex items-center gap-2">
              <code className="flex-1 bg-navy-900 p-2 rounded text-xs break-all">{entry.txid}</code>
              <button
                onClick={() => rebroadcast(entry.txid, passphrase, otpCode || null)}
                disabled={sending || !entry.hasRawTx}
                className="px-3 py-2 bg-vtorrent-600 rounded hover:bg-vtorrent-500 disabled:opacity-50 text-sm"
              >
                Retry
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}
