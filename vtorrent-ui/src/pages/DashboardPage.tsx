import { useRef, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import {
  Copy, Plus, RefreshCw, TrendingUp, Coins, ArrowUpRight,
  ArrowDownLeft, Clock, Wifi, WifiOff, Send, X, CheckCircle, AlertCircle,
} from 'lucide-react'
import { useWallet, formatVTR, type VtrQuote } from '../hooks/useWallet'
import { useNetwork } from '../hooks/useNetwork'
import { useTestnetConfig } from '../hooks/useTestnetConfig'
import TestnetStatusCard from '../components/TestnetStatusCard'
import { formatInvokeError, describeError } from '../api'
import { useTransactions, useNodeInfo, useStakingStatus, createPaymentRequest, listPaymentRequests, parsePaymentUri, getWalletUtxos, type StoredPaymentRequest, type TxRecord, type WalletUtxo } from '../hooks/useNode'
import { useEffect } from 'react'
import QRCode from 'qrcode.react'

// ─── Helpers ──────────────────────────────────────────────────────────────────

/** Convert a Unix timestamp to a human-readable relative time string. */
function relativeTime(ts: number): string {
  const diff = Math.floor(Date.now() / 1000) - ts
  if (diff < 60) return `${diff}s ago`
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`
  return `${Math.floor(diff / 86400)}d ago`
}

/** Derive a UI-friendly tx type from the Rust TxType debug string. */
function txKind(txType: string): 'receive' | 'send' | 'stake' | 'other' {
  const t = txType.toLowerCase()
  if (t.includes('stake') || t.includes('coinbase') || t.includes('reward')) return 'stake'
  if (t.includes('send') || t.includes('transfer')) return 'send'
  if (t.includes('receive') || t.includes('payment')) return 'receive'
  return 'other'
}

/** Shorten a txid for display. */
function shortTxid(txid: string): string {
  if (txid.length <= 16) return txid
  return `${txid.slice(0, 8)}…${txid.slice(-8)}`
}

/** Parse a VTR amount string like "1.5" into satoshis (u64). */
function parseVtrAmount(value: string): number {
  const trimmed = value.trim()
  if (!/^\d+(?:\.\d{0,8})?$/.test(trimmed)) return 0
  const [whole, fraction = ''] = trimmed.split('.')
  const satoshis = Number(whole) * 100_000_000 + Number(fraction.padEnd(8, '0'))
  return Number.isSafeInteger(satoshis) ? satoshis : 0
}

// ─── Send VTR Modal ───────────────────────────────────────────────────────────

type SendStatus = 'idle' | 'sending' | 'success' | 'error'

interface SendModalProps {
  onClose: () => void
  onSent: () => void
}


function satsToVtr(sats: number): string {
  const whole = Math.floor(sats / 100_000_000)
  const frac = String(sats % 100_000_000).padStart(8, '0').replace(/0+$/, '')
  return frac ? `${whole}.${frac}` : String(whole)
}

function SendModal({ onClose, onSent }: SendModalProps) {
  const { sendVtr, quoteVtr, has2FA } = useWallet()
  const [toAddress, setToAddress] = useState('')
  const [amount, setAmount] = useState('')
  const [passphrase, setPassphrase] = useState('')
  const [otpCode, setOtpCode] = useState('')
  const [status, setStatus] = useState<SendStatus>('idle')
  const [txid, setTxid] = useState('')
  const [errorMsg, setErrorMsg] = useState('')
  const [quote, setQuote] = useState<VtrQuote | null>(null)
  const [quoting, setQuoting] = useState(false)
  const [uriNotice, setUriNotice] = useState<string | null>(null)
  const uriParseSeq = useRef(0)

  const amountSats = parseVtrAmount(amount)
  const isValid = toAddress.trim().length > 10 && amountSats > 0
  const canSend = passphrase.length > 0 && (!has2FA || otpCode.trim().length > 0)

  const handleReview = async () => {
    if (!isValid) return
    setQuoting(true)
    setErrorMsg('')
    try {
      const result = await quoteVtr(toAddress.trim(), amountSats)
      setQuote(result)
      setStatus('idle')
    } catch (err) {
      setErrorMsg(formatInvokeError(err, 'Could not build the transaction quote'))
      setStatus('error')
    } finally {
      setQuoting(false)
    }
  }

  const handleSend = async () => {
    if (!isValid || !quote || !canSend) return
    setStatus('sending')
    setErrorMsg('')
    try {
      const result = await sendVtr(
        toAddress.trim(),
        amountSats,
        quote.quoteId,
        passphrase,
        has2FA ? otpCode.trim() : undefined
      )
      setTxid(result)
      setStatus('success')
      onSent()
    } catch (err) {
      setErrorMsg(formatInvokeError(err, 'Transaction failed'))
      setStatus('error')
    }
  }

  const shortAddress = (value: string) =>
    value.length > 20 ? `${value.slice(0, 10)}…${value.slice(-8)}` : value
  const networkLabel = quote?.network === 'vtorrent-mainnet' ? 'Mainnet' : 'Testnet / Regtest'


  return (
    /* Backdrop */
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
      onClick={e => { if (e.target === e.currentTarget) onClose() }}
    >
      <div className="bg-navy-900 border border-navy-700 rounded-2xl w-full max-w-sm mx-4 shadow-2xl">
        {/* Header */}
        <div className="flex items-center justify-between px-5 py-4 border-b border-navy-800">
          <div className="flex items-center gap-2">
            <Send size={16} className="text-vtorrent-400" />
            <h2 className="text-sm font-semibold text-white">{quote ? 'Review transaction' : 'Send VTR'}</h2>
          </div>
          <button
            onClick={onClose}
            aria-label="Close send dialog"
            className="text-gray-400 hover:text-gray-400 transition-colors"
          >
            <X size={16} />
          </button>
        </div>

        {/* Body */}
        <div className="px-5 py-4 space-y-4">
          {status === 'success' ? (
            <div className="text-center py-4 space-y-3">
              <CheckCircle size={40} className="text-emerald-400 mx-auto" />
              <p className="text-sm font-medium text-white">Transaction Sent</p>
              <p className="text-xs text-gray-400 font-mono break-all">{txid}</p>
              <button onClick={onClose} className="btn-primary w-full mt-2">
                Done
              </button>
            </div>
          ) : quote ? (
            <>
              <div className="space-y-2 text-sm">
                <div className="flex justify-between gap-4">
                  <span className="text-gray-400">From</span>
                  <span className="font-mono text-gray-300 text-right">{shortAddress(quote.fromAddress)}</span>
                </div>
                <div className="flex justify-between gap-4">
                  <span className="text-gray-400">To</span>
                  <span className="font-mono text-gray-300 text-right">{shortAddress(quote.toAddress)}</span>
                </div>
                <div className="flex justify-between gap-4">
                  <span className="text-gray-400">Amount</span>
                  <span className="font-mono text-gray-200 text-right">
                    {formatVTR(quote.amountSatoshis)}
                    <span className="block text-xs text-gray-400">{quote.amountSatoshis.toLocaleString()} sats</span>
                  </span>
                </div>
                <div className="flex justify-between gap-4">
                  <span className="text-gray-400">Network fee</span>
                  <span className="font-mono text-gray-200 text-right">
                    {formatVTR(quote.feeSatoshis)}
                    <span className="block text-xs text-gray-400">
                      {quote.feeSatoshis.toLocaleString()} sats · {quote.feeRate} sat/vB
                    </span>
                  </span>
                </div>
                <div className="flex justify-between gap-4 border-t border-navy-800 pt-2">
                  <span className="text-gray-400 font-medium">Total debit</span>
                  <span className="font-mono text-vtorrent-300 font-medium text-right">
                    {formatVTR(quote.totalDebitSatoshis)}
                  </span>
                </div>
                {quote.changeSatoshis > 0 && (
                  <div className="flex justify-between gap-4">
                    <span className="text-gray-400">Change</span>
                    <span className="font-mono text-gray-400 text-right">{formatVTR(quote.changeSatoshis)}</span>
                  </div>
                )}
                <div className="flex justify-between gap-4">
                  <span className="text-gray-400">Inputs</span>
                  <span className="text-gray-400">{quote.inputCount}</span>
                </div>
                <div className="flex justify-between gap-4">
                  <span className="text-gray-400">Network</span>
                  <span className="text-gray-400">{networkLabel}</span>
                </div>
              </div>

              <div className="space-y-3 border-t border-navy-800 pt-3">
                <div>
                  <label htmlFor="send-passphrase" className="block text-xs text-gray-400 mb-1.5">
                    Wallet passphrase
                  </label>
                  <input
                    id="send-passphrase"
                    type="password"
                    value={passphrase}
                    onChange={e => setPassphrase(e.target.value)}
                    placeholder="Required for every send"
                    className="w-full bg-navy-800 border border-navy-700 rounded-lg px-3 py-2.5 text-sm text-white placeholder-gray-400 focus:border-vtorrent-600 transition-colors"
                    disabled={status === 'sending'}
                  />
                </div>
                {has2FA && (
                  <div>
                    <label htmlFor="send-otp" className="block text-xs text-gray-400 mb-1.5">
                      2FA code
                    </label>
                    <input
                      id="send-otp"
                      type="text"
                      inputMode="numeric"
                      autoComplete="one-time-code"
                      value={otpCode}
                      onChange={e => setOtpCode(e.target.value)}
                      placeholder="6-digit code"
                      className="w-full bg-navy-800 border border-navy-700 rounded-lg px-3 py-2.5 text-sm text-white font-mono placeholder-gray-400 focus:border-vtorrent-600 transition-colors"
                      disabled={status === 'sending'}
                    />
                  </div>
                )}
              </div>

              {status === 'error' && errorMsg && (
                <div className="flex items-start gap-2 bg-red-900/20 border border-red-800/30 rounded-lg px-3 py-2.5">
                  <AlertCircle size={14} className="text-red-400 flex-shrink-0 mt-0.5" />
                  <p className="text-xs text-red-300">{errorMsg}</p>
                </div>
              )}

              <p className="text-xs text-gray-400">
                The final fee can change if the chain changes before broadcast.
              </p>

              <div className="flex gap-3 pt-1">
                <button
                  onClick={() => { setQuote(null); setStatus('idle') }}
                  className="flex-1 btn-secondary"
                  disabled={status === 'sending'}
                >
                  Back
                </button>
                <button
                  onClick={handleSend}
                  disabled={status === 'sending' || !canSend}
                  className="flex-1 btn-primary flex items-center justify-center gap-2"
                >
                  {status === 'sending' ? (
                    <>
                      <RefreshCw size={13} className="animate-spin" />
                      Sending…
                    </>
                  ) : (
                    <>
                      <Send size={13} />
                      Confirm & Send
                    </>
                  )}
                </button>
              </div>
            </>
          ) : (
            <>
              <div>
                <label htmlFor="send-recipient" className="block text-xs text-gray-400 mb-1.5">Recipient Address</label>
                <input
                  id="send-recipient"
                  type="text"
                  value={toAddress}
                  onChange={e => {
                    const value = e.target.value
                    const sequence = ++uriParseSeq.current
                    setToAddress(value)
                    if (!value.startsWith('vtorrent:')) {
                      setUriNotice(null)
                      return
                    }
                    void parsePaymentUri(value)
                      .then(parsed => {
                        if (sequence !== uriParseSeq.current) return
                        setToAddress(parsed.address)
                        setAmount(parsed.amountSats == null ? '' : satsToVtr(parsed.amountSats))
                        setUriNotice(
                          [parsed.label, parsed.message].filter(Boolean).join(' · ') ||
                            'Confirm the resolved address before sending.'
                        )
                        setQuote(null)
                        setStatus('idle')
                        setErrorMsg('')
                      })
                      .catch(error => {
                        if (sequence !== uriParseSeq.current) return
                        setStatus('error')
                        setErrorMsg(describeError(error, 'Invalid payment URI'))
                      })
                  }}
                  placeholder="V… or Q…"
                  className="w-full bg-navy-800 border border-navy-700 rounded-lg px-3 py-2.5 text-sm text-white font-mono placeholder-gray-400 focus:border-vtorrent-600 transition-colors"
                  disabled={quoting}
                />
              </div>

              {uriNotice && (
                <p className="text-xs text-amber-300" data-testid="payment-uri-notice">
                  Payment request: {uriNotice}. Confirm the address above before sending.
                </p>
              )}

              <div>
                <label htmlFor="send-amount" className="block text-xs text-gray-400 mb-1.5">Amount (VTR)</label>
                <div className="relative">
                  <input
                    id="send-amount"
                    type="text"
                    inputMode="decimal"
                    value={amount}
                    onChange={e => setAmount(e.target.value)}
                    placeholder="0.00000000"
                    className="w-full bg-navy-800 border border-navy-700 rounded-lg px-3 py-2.5 text-sm text-white font-mono placeholder-gray-400 focus:border-vtorrent-600 transition-colors pr-14"
                    disabled={quoting}
                  />
                  <span className="absolute right-3 top-1/2 -translate-y-1/2 text-xs text-gray-400 font-medium">
                    VTR
                  </span>
                </div>
                {amountSats > 0 && (
                  <p className="text-xs text-gray-400 mt-1">
                    = {amountSats.toLocaleString()} satoshis
                  </p>
                )}
              </div>

              {status === 'error' && errorMsg && (
                <div className="flex items-start gap-2 bg-red-900/20 border border-red-800/30 rounded-lg px-3 py-2.5">
                  <AlertCircle size={14} className="text-red-400 flex-shrink-0 mt-0.5" />
                  <p className="text-xs text-red-300">{errorMsg}</p>
                </div>
              )}

              <div className="flex gap-3 pt-1">
                <button onClick={onClose} className="flex-1 btn-secondary" disabled={quoting}>
                  Cancel
                </button>
                <button
                  onClick={handleReview}
                  disabled={!isValid || quoting}
                  className="flex-1 btn-primary flex items-center justify-center gap-2"
                >
                  {quoting ? (
                    <>
                      <RefreshCw size={13} className="animate-spin" />
                      Building quote…
                    </>
                  ) : (
                    <>
                      <Send size={13} />
                      Review
                    </>
                  )}
                </button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  )
}

// ─── Main Component ───────────────────────────────────────────────────────────

export default function DashboardPage() {
  const [expiring, setExpiring] = useState<WalletUtxo[]>([])
  useEffect(() => {
    let cancelled = false
    const load = async () => {
      try {
        const utxos = await getWalletUtxos()
        if (!cancelled) {
          // 30 days at ~60 s blocks. Only outputs with an active expiry warn.
          const warnWithin = 30 * 24 * 60
          setExpiring(
            utxos
              .filter(u => u.blocksUntilExpiry !== undefined && u.blocksUntilExpiry <= warnWithin)
              .sort((a, b) => (a.blocksUntilExpiry ?? 0) - (b.blocksUntilExpiry ?? 0))
          )
        }
      } catch {
        // Expiry is informational; a locked wallet or stopped node is not an error here.
      }
    }
    void load()
    const timer = window.setInterval(load, 60_000)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [])

  const navigate = useNavigate()
  const { keys, defaultAddress, defaultPqAddress, totalBalance, legacyImportCount, generateAddress } = useWallet()
  const watchedKeys = keys.filter(key => key.watchOnly)
  const watchedBalance = watchedKeys.reduce((sum, key) => sum + key.balance, 0)
  const { network } = useNetwork()
  const testnetConfig = useTestnetConfig()
  const [copied, setCopied] = useState('')
  const [generatingKey, setGeneratingKey] = useState(false)
  const [showSendModal, setShowSendModal] = useState(false)

  // Live node info (block height, connections, sync status)
  const { data: nodeInfo } = useNodeInfo(10_000)
  const { data: stakingStatus, loading: stakingLoading } = useStakingStatus()
  // Staking is only "active" when the backend reports an enabled staker with
  // an owned address; the card must never advertise it on a cold wallet.
  const stakingActive = !!stakingStatus?.enabled && stakingStatus?.owned === true

  // Live transaction history — last 20 confirmed txs
  const { data: txs, loading: txLoading, error: txError, refresh: refreshTxs } = useTransactions(20)

  const copyAddress = (addr: string) => {
    navigator.clipboard.writeText(addr)
    setCopied(addr)
    setTimeout(() => setCopied(''), 2000)
  }

  const handleGenerateKey = async () => {
    setGeneratingKey(true)
    try {
      await generateAddress()
    } finally {
      setGeneratingKey(false)
    }
  }

  return (
    <div className="p-6 space-y-6">
      <TestnetStatusCard
        network={network}
        config={testnetConfig}
        node={nodeInfo}
        defaultAddress={defaultAddress}
        defaultPqAddress={defaultPqAddress}
      />
      {expiring.length > 0 && (
        <div className="card border-amber-500/40 bg-amber-900/10">
          <h2 className="font-semibold text-amber-300 text-sm flex items-center gap-2">
            <Clock size={16} /> Outputs nearing expiry
          </h2>
          <p className="text-xs text-amber-200/80 mt-1">
            State rent is active. Spend these outputs before their expiry height or they are burned.
          </p>
          <ul className="mt-2 space-y-1 text-xs text-slate-300">
            {expiring.slice(0, 5).map(u => (
              <li key={`${u.txid}:${u.vout}`} className="font-mono">
                {u.txid.slice(0, 12)}…:{u.vout} · {formatVTR(u.valueSatoshis)} ·{' '}
                {u.blocksUntilExpiry === 0
                  ? 'expired'
                  : `${u.blocksUntilExpiry} blocks left`}
              </li>
            ))}
          </ul>
          <button
            className="btn-secondary text-xs mt-3"
            onClick={() => setShowSendModal(true)}
          >
            Send VTR
          </button>
        </div>
      )}

      {/* Send VTR modal */}
      {showSendModal && (
        <SendModal
          onClose={() => setShowSendModal(false)}
          onSent={refreshTxs}
        />
      )}

      {/* Page header */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-xl font-bold text-white">Dashboard</h1>
          <p className="text-gray-400 text-sm mt-0.5">Your vTorrent wallet overview</p>
        </div>
        <div className="flex items-center gap-3">
          {/* Send button */}
          <button
            onClick={() => setShowSendModal(true)}
            className="btn-primary flex items-center gap-1.5 text-xs px-3 py-1.5"
          >
            <Send size={12} />
            Send VTR
          </button>
          {/* Node connectivity badge */}
          {nodeInfo ? (
            <div className="flex items-center gap-1.5 text-xs text-emerald-400">
              <Wifi size={13} />
              <span>Block {nodeInfo.blockHeight.toLocaleString()} · {nodeInfo.connections} peers</span>
            </div>
          ) : (
            <div className="flex items-center gap-1.5 text-xs text-gray-400">
              <WifiOff size={13} />
              <span>Node offline</span>
            </div>
          )}
        </div>
      </div>

      {/* Stats row */}
      <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
        <div className="card">
          <p className="text-xs text-gray-400 mb-1">Total Balance</p>
          <p className="text-xl font-bold text-vtorrent-300 font-mono">{formatVTR(totalBalance)}</p>
          <p className="text-xs text-gray-400 mt-1">≈ $0.00 USD</p>
          {watchedKeys.length > 0 && (
            <p className="text-xs text-sky-300 mt-1">
              Watched separately: {formatVTR(watchedBalance)}
            </p>
          )}
        </div>
        <div className="card">
          <p className="text-xs text-gray-400 mb-1">Addresses</p>
          <p className="text-xl font-bold text-white">{keys.length - watchedKeys.length}</p>
          {legacyImportCount > 0 && (
            <p className="text-xs text-amber-400 mt-1">{legacyImportCount} legacy imported</p>
          )}
          {watchedKeys.length > 0 && (
            <p className="text-xs text-sky-300 mt-1">{watchedKeys.length} watch-only</p>
          )}
        </div>
        <div className="card">
          <p className="text-xs text-gray-400 mb-1">Staking Status</p>
          {stakingLoading ? (
            <p className="text-xl font-bold text-gray-400">Checking…</p>
          ) : stakingActive ? (
            <p className="text-xl font-bold text-emerald-400">Active</p>
          ) : (
            <p className="text-xl font-bold text-gray-400">Inactive</p>
          )}
          <p className="text-xs text-gray-400 mt-1">
            {stakingActive ? '~5% APR' : nodeInfo ? 'Not staking' : 'Node offline'}
          </p>
        </div>
      </div>

      {/* Receive / payment request */}
      <ReceiveCard />

      <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
        {/* Addresses */}
        <div className="card">
          <div className="flex items-center justify-between mb-4">
            <h2 className="font-semibold text-white text-sm">Addresses</h2>
            <button
              onClick={handleGenerateKey}
              disabled={generatingKey}
              className="flex items-center gap-1.5 text-xs text-vtorrent-400 hover:text-vtorrent-300 transition-colors"
            >
              {generatingKey
                ? <RefreshCw size={12} className="animate-spin" />
                : <Plus size={12} />
              }
              New Address
            </button>
          </div>

          <div className="space-y-2">
            {keys.map(key => (
              <div
                key={key.address}
                className={`rounded-lg p-3 border transition-all ${
                  key.address === defaultAddress
                    ? 'bg-vtorrent-500/8 border-vtorrent-700/40'
                    : 'bg-navy-800/40 border-navy-700/40'
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="flex-1 min-w-0">
                    <div className="flex items-center gap-2 mb-1">
                      {key.address === defaultAddress && (
                        <span className="text-xs text-vtorrent-400 font-medium">Default</span>
                      )}
                      {key.isLegacyImport && (
                        <span className="badge-yellow text-xs">Legacy</span>
                      )}
                      {key.isPq && (
                        <span className="badge-green text-xs">PQ</span>
                      )}
                      {key.watchOnly && (
                        <span className="text-xs px-1.5 py-0.5 rounded bg-sky-900/40 text-sky-300">
                          Watch-only
                        </span>
                      )}
                    </div>
                    <p className="font-mono text-xs text-vtorrent-300 truncate">{key.address}</p>
                    {key.label && (
                      <p className="text-xs text-gray-400 mt-0.5">{key.label}</p>
                    )}
                  </div>
                  <button
                    onClick={() => copyAddress(key.address)}
                    aria-label={`Copy address ${key.address}`}
                    className="text-gray-400 hover:text-vtorrent-400 transition-colors flex-shrink-0"
                  >
                    {copied === key.address
                      ? <span className="text-xs text-vtorrent-400">Copied!</span>
                      : <Copy size={12} />
                    }
                  </button>
                </div>
                <div className="mt-2 flex items-center justify-between">
                  <span className="font-mono text-xs text-gray-400">{formatVTR(key.balance)}</span>
                  {key.watchOnly ? (
                    <span className="text-xs text-gray-500">Read-only</span>
                  ) : (
                    /* Quick-send from this address */
                    <button
                      onClick={() => setShowSendModal(true)}
                      className="text-xs text-vtorrent-600 hover:text-vtorrent-400 transition-colors flex items-center gap-1"
                    >
                      <Send size={10} />
                      Send
                    </button>
                  )}
                </div>
              </div>
            ))}
          </div>
        </div>

        {/* Recent transactions — live data */}
        <div className="card">
          <div className="flex items-center justify-between mb-4">
            <h2 className="font-semibold text-white text-sm">Recent Transactions</h2>
            <div className="flex items-center gap-3">
              <button
                onClick={() => navigate('/activity')}
                className="text-xs text-vtorrent-400 hover:text-vtorrent-300 transition-colors"
              >
                View all
              </button>
              <button
                onClick={refreshTxs}
                className="text-gray-400 hover:text-vtorrent-400 transition-colors"
                title="Refresh"
                aria-label="Refresh transactions"
              >
                <RefreshCw size={12} />
              </button>
            </div>
          </div>

          {txLoading && txs.length === 0 ? (
            <div className="flex items-center gap-2 text-gray-400 text-xs py-4">
              <RefreshCw size={12} className="animate-spin" />
              Loading transactions…
            </div>
          ) : txError ? (
            <div className="text-xs text-red-400 py-4">
              Could not load transactions — node may be offline.
            </div>
          ) : txs.length === 0 ? (
            <div className="flex items-center gap-2 text-gray-400 text-xs py-4">
              <Clock size={12} />
              No confirmed transactions yet.
            </div>
          ) : (
            <div className="space-y-3">
              {txs.map((tx: TxRecord) => {
                const kind = txKind(tx.txType)
                return (
                  <div key={tx.txid} className="flex items-center gap-3 py-2 border-b border-navy-800/60 last:border-0">
                    <div className={`w-8 h-8 rounded-lg flex items-center justify-center flex-shrink-0 ${
                      kind === 'receive' ? 'bg-emerald-900/30' :
                      kind === 'send'    ? 'bg-red-900/30'     :
                      kind === 'stake'   ? 'bg-vtorrent-900/30' :
                      'bg-gray-800/40'
                    }`}>
                      {kind === 'receive' ? <ArrowDownLeft size={14} className="text-emerald-400" /> :
                       kind === 'send'    ? <ArrowUpRight  size={14} className="text-red-400" />     :
                       kind === 'stake'   ? <TrendingUp    size={14} className="text-vtorrent-400" /> :
                       <Clock size={14} className="text-gray-400" />}
                    </div>
                    <div className="flex-1 min-w-0">
                      <p className="text-xs font-medium text-gray-300 capitalize">{tx.txType.toLowerCase()}</p>
                      <p className="text-xs text-gray-400 font-mono truncate">{shortTxid(tx.txid)}</p>
                    </div>
                    <div className="text-right flex-shrink-0">
                      <p className={`text-xs font-mono font-medium ${
                        kind === 'send' ? 'text-red-400' : 'text-emerald-400'
                      }`}>
                        {kind === 'send' ? '-' : '+'}{tx.display}
                      </p>
                      <p className="text-xs text-gray-400">{relativeTime(tx.timestamp)}</p>
                    </div>
                  </div>
                )
              })}
            </div>
          )}

          {/* Claim legacy VTR CTA */}
          {legacyImportCount > 0 && (
            <div className="mt-4 bg-amber-900/15 border border-amber-800/30 rounded-lg p-3">
              <div className="flex items-center gap-2 mb-1">
                <Coins size={14} className="text-amber-400" />
                <p className="text-amber-300 text-xs font-medium">Legacy VTR Ready to Claim</p>
              </div>
              <p className="text-gray-400 text-xs">
                You have {legacyImportCount} imported legacy address{legacyImportCount !== 1 ? 'es' : ''}.
                Claim your VTR once the new chain launches.
              </p>
              <button
                onClick={() => navigate('/claim')}
                className="mt-2 text-xs text-amber-400 hover:text-amber-300 font-medium transition-colors"
              >
                Claim Now →
              </button>
            </div>
          )}
        </div>
      </div>
    </div>
  )
}

// ─── Receive (payment request + QR) ───────────────────────────────────────────

function ReceiveCard() {
  const { defaultAddress, defaultPqAddress } = useWallet()
  const [amount, setAmount] = useState('')
  const [uri, setUri] = useState('')
  const [address, setAddress] = useState('')
  const [usePq, setUsePq] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [requests, setRequests] = useState<StoredPaymentRequest[]>([])

  useEffect(() => {
    void Promise.resolve(listPaymentRequests()).then(value => setRequests(Array.isArray(value) ? value : [])).catch(() => {})
  }, [])

  const build = async () => {
    setBusy(true)
    setError(null)
    try {
      // Parse the decimal VTR amount to satoshis with integer math.
      let amountSats: number | undefined
      if (amount.trim()) {
        const [i, f = ''] = amount.trim().split('.')
        if (!/^\d*$/.test(i) || !/^\d*$/.test(f) || f.length > 8) {
          throw new Error('invalid amount')
        }
        const frac = (f + '00000000').slice(0, 8)
        amountSats = Number(i || '0') * 100_000_000 + Number(frac)
      }
      const receiveAddress = usePq ? defaultPqAddress : defaultAddress
      const r = await createPaymentRequest({
        amountSats,
        address: receiveAddress ?? undefined,
      })
      setUri(r.uri)
      setAddress(r.address)
      void Promise.resolve(listPaymentRequests()).then(value => setRequests(Array.isArray(value) ? value : [])).catch(() => {})
    } catch (e) {
      setError(describeError(e, 'Request failed'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="card">
      <h2 className="font-semibold text-white text-sm mb-3">Receive</h2>
      {defaultPqAddress && (
        <div className="flex gap-1 mb-2" role="group" aria-label="Receive address type">
          <button
            type="button"
            onClick={() => setUsePq(false)}
            className={`text-xs px-2 py-1 rounded ${!usePq ? 'bg-vtorrent-500/20 text-vtorrent-300' : 'text-gray-400 hover:text-gray-200'}`}
          >
            Standard (V…)
          </button>
          <button
            type="button"
            onClick={() => setUsePq(true)}
            className={`text-xs px-2 py-1 rounded ${usePq ? 'bg-vtorrent-500/20 text-vtorrent-300' : 'text-gray-400 hover:text-gray-200'}`}
          >
            Post-quantum (Q…)
          </button>
        </div>
      )}
      <div className="flex gap-2 items-end">
        <div className="flex-1">
          <label className="label" htmlFor="receive-amount">Amount (VTR, optional)</label>
          <input
            id="receive-amount"
            className="input-field"
            placeholder="0.0"
            value={amount}
            onChange={e => setAmount(e.target.value)}
          />
        </div>
        <button onClick={build} disabled={busy} className="btn-primary text-xs">
          {busy ? 'Building…' : 'Create request'}
        </button>
      </div>
      {error && <p className="text-xs text-red-400 mt-2">{error}</p>}
      {requests.length > 0 && (
        <div className="mt-3 space-y-1 text-xs">
          <p className="text-gray-400">Recent requests</p>
          {requests.slice(0, 5).map(request => (
            <div key={request.id} className="flex justify-between gap-2 text-gray-400">
              <span className="font-mono truncate">{request.id}</span>
              <span className={request.status === 'paid' ? 'text-emerald-400' : ''}>{request.status}</span>
            </div>
          ))}
        </div>
      )}
      {uri && (
        <div className="mt-3 flex items-center gap-4">
          <QRCode value={uri} size={120} />
          <div className="min-w-0">
            <p className="font-mono text-xs text-vtorrent-300 break-all">{address}</p>
            <p className="font-mono text-[10px] text-gray-400 break-all mt-1">{uri}</p>
            <button
              onClick={() => navigator.clipboard.writeText(uri)}
              className="text-xs text-vtorrent-400 hover:text-vtorrent-300 mt-2"
            >
              Copy URI
            </button>
          </div>
        </div>
      )}
    </div>
  )
}
