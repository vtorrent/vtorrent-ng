import { useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { describeError } from '../api'
import {
  Plus, CheckCircle, XCircle,
  Zap, Info, RefreshCw, AlertCircle, ArrowRightLeft, MessageCircle
} from 'lucide-react'
import { formatVTR, useWallet } from '../hooks/useWallet'
import { fetchBtcAddress } from '../hooks/useBtc'
import SwapWorkspace from '../components/SwapWorkspace'
import {
  useDexOrders, cancelDexOrder, placeDexOrder, btcFund, vtrClaim, btcClaim, swapRefund,
  getSwapStatus, reconcileBtcSwap, type BtcChainStatus, type SwapChainStatus, type DexOrder,
  getVtrRefundHistory, bumpVtrRefund, type VtrRefundHistory,
} from '../hooks/useNode'
import { buildTradeDiscussion } from '../utils/chatThreads'

// ─── Helpers ──────────────────────────────────────────────────────────────────

/** Convert a Unix timestamp to a relative expiry string like "23h" or "expired". */
function expiresIn(expiresAt: number): string {
  const diff = expiresAt - Math.floor(Date.now() / 1000)
  if (diff <= 0) return 'expired'
  if (diff < 3600) return `${Math.floor(diff / 60)}m`
  if (diff < 86400) return `${Math.floor(diff / 3600)}h`
  return `${Math.floor(diff / 86400)}d`
}

/** Convert a Unix timestamp to a relative "created" string like "5m ago". */
function createdAgo(createdAt: number): string {
  const diff = Math.floor(Date.now() / 1000) - createdAt
  if (diff < 60) return `${diff}s ago`
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`
  return `${Math.floor(diff / 86400)}d ago`
}

/** Derive order side from offer/request assets. */
function orderSide(order: DexOrder): 'buy' | 'sell' {
  // If the maker is offering BTC and requesting VTR → buy order (from VTR perspective)
  // If the maker is offering VTR and requesting BTC → sell order
  return order.offerAsset.toUpperCase() === 'VTR' ? 'sell' : 'buy'
}

// ─── Component ────────────────────────────────────────────────────────────────

function saleTerms(amount: string, price: string) {
  const units = (value: string) => {
    if (!/^\d{1,8}(?:\.\d{1,8})?$/.test(value)) return 0n
    const [whole, fraction = ''] = value.split('.')
    return BigInt(whole + fraction.padEnd(8, '0'))
  }
  const offer = units(amount)
  const product = offer * units(price)
  if (!product || product % 100_000_000n) return null
  const request = product / 100_000_000n
  if (offer > Number.MAX_SAFE_INTEGER || request > Number.MAX_SAFE_INTEGER) return null
  return { offerAmountSatoshis: Number(offer), requestAmountSatoshis: Number(request) }
}

export default function TradePage() {
  const navigate = useNavigate()
  const { defaultAddress, defaultPqAddress } = useWallet()
  const { data: orders, loading, error, refresh } = useDexOrders(10_000)
  const [tab, setTab] = useState<'orderbook' | 'create' | 'myorders' | 'swap'>('orderbook')
  const [password, setPassword] = useState('')
  const [otp, setOtp] = useState('')
  const [placing, setPlacing] = useState(false)
  const [placementError, setPlacementError] = useState('')
  const [placedId, setPlacedId] = useState('')
  const [amount, setAmount] = useState('')
  const [price, setPrice] = useState('')
  const [cancelling, setCancelling] = useState<string | null>(null)

  // Swap lifecycle state
  const [swapOrderId, setSwapOrderId] = useState('')
  const [takerPassphrase, setTakerPassphrase] = useState('')
  const [takerOtp, setTakerOtp] = useState('')
  const [btcRefundAddress, setBtcRefundAddress] = useState('')
  const [preimage, setPreimage] = useState('')
  const [swapBusy, setSwapBusy] = useState(false)
  const [swapResult, setSwapResult] = useState<string | null>(null)
  const [swapError, setSwapError] = useState<string | null>(null)
  const [chainStatus, setChainStatus] = useState<SwapChainStatus | null>(null)
  const [btcStatus, setBtcStatus] = useState<{ orderId: string; observation: BtcChainStatus } | null>(null)
  const [refundHistory, setRefundHistory] = useState<VtrRefundHistory | null>(null)
  const [refundFee, setRefundFee] = useState('')
  const [refundFeeApproved, setRefundFeeApproved] = useState(false)
  const latestRefund = refundHistory?.orderId === swapOrderId ? refundHistory.versions[refundHistory.versions.length - 1] : undefined
  const parsedRefundFee = /^\d+$/.test(refundFee) ? Number(refundFee) : NaN
  const validRefundFee = Number.isSafeInteger(parsedRefundFee) && parsedRefundFee > (latestRefund?.totalFeeSatoshis ?? Infinity)

  const terms = saleTerms(amount, price)
  const total = terms ? (terms.requestAmountSatoshis / 100_000_000).toFixed(8) : '—'
  const placeSale = async () => {
    if (!terms || !defaultAddress || !defaultPqAddress || !password || placing) return
    setPlacing(true)
    setPlacementError('')
    try {
      const makerBtcAddress = await fetchBtcAddress()
      if (!makerBtcAddress) throw new Error('BTC receive address unavailable')
      const result = await placeDexOrder({ ...terms, makerAddress: defaultAddress, makerBtcAddress,
        offerAsset: 'VTR', requestAsset: 'BTC', expirySecs: 86400, passphrase: password, otpCode: otp || undefined })
      setPlacedId(result.orderId)
      refresh()
      setTab('swap')
    } catch (err) {
      setPlacementError(err instanceof Error ? err.message : String(err))
    } finally {
      setPassword('')
      setOtp('')
      setPlacing(false)
    }
  }

  // Separate open orders into sides
  const openOrders = orders.filter(o => o.status === 'open')
  const sells = openOrders.filter(o => orderSide(o) === 'sell').sort((a, b) => a.rate - b.rate)
  const buys  = openOrders.filter(o => orderSide(o) === 'buy').sort((a, b) => b.rate - a.rate)
  const spread = sells.length && buys.length
    ? ((sells[0].rate - buys[0].rate) / sells[0].rate * 100).toFixed(2)
    : null

  const discussOrder = (order: DexOrder) => {
    const discussion = buildTradeDiscussion(order)
    if (!discussion) return
    navigate('/chat', { state: discussion })
  }

  const handleCancel = async (id: string) => {
    setCancelling(id)
    try {
      await cancelDexOrder(id)
      refresh()
    } catch {
      // best-effort
    } finally {
      setCancelling(null)
    }
  }

  const runSwap = async (action: () => Promise<unknown>, success: string) => {
    setSwapBusy(true)
    setSwapError(null)
    setSwapResult(null)
    setChainStatus(null)
    setBtcStatus(null)
    setRefundHistory(null)
    setRefundFeeApproved(false)
    try {
      await action()
      setSwapResult(success)
      refresh()
    } catch (e) {
      setSwapError(describeError(e, 'Request failed'))
    } finally {
      setSwapBusy(false)
    }
  }

  return (
    <div className="p-6 space-y-6">
      {/* Header */}
      <div className="flex items-center justify-between">
        <div>
          <h1 className="text-xl font-bold text-white">P2P Trade</h1>
          <p className="text-gray-400 text-sm mt-0.5">Trade VTR directly with other users via atomic swaps. No exchange. No custodian.</p>
        </div>
        <button
          onClick={refresh}
          className="p-2 rounded-lg hover:bg-navy-800 text-gray-400 hover:text-gray-300 transition-colors"
          title="Refresh order book"
          aria-label="Refresh order book"
        >
          <RefreshCw size={14} className={loading ? 'animate-spin' : ''} />
        </button>
      </div>

      {/* How it works banner */}
      <div className="bg-vtorrent-900/20 border border-vtorrent-800/30 rounded-xl p-4">
        <div className="flex items-start gap-3">
          <Zap size={18} className="text-vtorrent-400 flex-shrink-0 mt-0.5" />
          <div>
            <p className="text-vtorrent-300 font-medium text-sm mb-1">Atomic Swap Trading — No Exchange Required</p>
            <p className="text-gray-400 text-xs leading-relaxed">
              The maker locks VTR first. The taker verifies the contract and locks BTC.
              The maker claims BTC, then the taker claims VTR. If the trade stalls, check the refund deadlines.
            </p>
          </div>
        </div>
      </div>

      {/* Tabs */}
      <div className="flex flex-wrap gap-1 bg-navy-900/60 rounded-xl p-1 w-fit max-w-full">
        {(['orderbook', 'create', 'myorders', 'swap'] as const).map(t => (
          <button
            key={t}
            onClick={() => setTab(t)}
            className={`px-4 py-2 rounded-lg text-sm font-medium transition-all ${
              tab === t
                ? 'bg-vtorrent-500/15 text-vtorrent-300 border border-vtorrent-500/20'
                : 'text-gray-400 hover:text-gray-300'
            }`}
          >
            {t === 'orderbook' ? 'Order Book' : t === 'create' ? 'Create Order' : t === 'myorders' ? 'My Orders' : 'Swap'}
          </button>
        ))}
      </div>

      {/* Order Book — live data */}
      {tab === 'orderbook' && (
        <>
          {error ? (
            <div className="flex items-center gap-2 text-xs text-red-400 py-4">
              <AlertCircle size={13} />
              Could not load order book — node may be offline.
            </div>
          ) : loading && orders.length === 0 ? (
            <div className="flex items-center gap-2 text-xs text-gray-400 py-4">
              <RefreshCw size={12} className="animate-spin" />
              Loading order book…
            </div>
          ) : (
            <div className="grid grid-cols-2 gap-4">
              {/* Sell orders (asks) */}
              <div className="card">
                <h3 className="text-sm font-semibold text-red-400 mb-3">Sell Orders (Asks)</h3>
                <div className="space-y-1">
                  <div className="grid grid-cols-[1.2fr_1fr_1fr_auto] gap-2 text-xs text-gray-400 pb-2 border-b border-navy-800">
                    <span>Rate</span>
                    <span className="text-right">Amount (VTR)</span>
                    <span className="text-right">Expires</span>
                    <span className="text-right">Chat</span>
                  </div>
                  {sells.length === 0 ? (
                    <p className="text-xs text-gray-400 py-3">No sell orders.</p>
                  ) : sells.map((order: DexOrder) => {
                    const discussion = buildTradeDiscussion(order)
                    const reason = 'Cannot open chat: invalid order reference'
                    return (
                      <div key={order.id} className="grid grid-cols-[1.2fr_1fr_1fr_auto] items-center gap-2 text-xs py-1.5 hover:bg-red-900/10 rounded px-1 cursor-pointer transition-colors">
                        <span className="text-red-400 font-mono">{order.rate.toFixed(8)}</span>
                        <span className="text-right text-gray-300 font-mono">{formatVTR(order.offerAmountSatoshis)}</span>
                        <span className="text-right text-gray-400">{expiresIn(order.expiresAt)}</span>
                        <button
                          type="button"
                          data-testid={`trade-discuss-${order.id}`}
                          disabled={!discussion}
                          title={discussion ? `Discuss order ${order.id}` : reason}
                          onClick={event => {
                            event.stopPropagation()
                            discussOrder(order)
                          }}
                          className="flex items-center justify-end gap-1 text-vtorrent-300 hover:text-vtorrent-200 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                        >
                          <MessageCircle size={11} />
                          Discuss
                        </button>
                      </div>
                    )
                  })}
                </div>
              </div>

              {/* Buy orders (bids) */}
              <div className="card">
                <h3 className="text-sm font-semibold text-emerald-400 mb-3">Buy Orders (Bids)</h3>
                <div className="space-y-1">
                  <div className="grid grid-cols-[1.2fr_1fr_1fr_auto] gap-2 text-xs text-gray-400 pb-2 border-b border-navy-800">
                    <span>Rate</span>
                    <span className="text-right">Amount (VTR)</span>
                    <span className="text-right">Expires</span>
                    <span className="text-right">Chat</span>
                  </div>
                  {buys.length === 0 ? (
                    <p className="text-xs text-gray-400 py-3">No buy orders.</p>
                  ) : buys.map((order: DexOrder) => {
                    const discussion = buildTradeDiscussion(order)
                    const reason = 'Cannot open chat: invalid order reference'
                    return (
                      <div key={order.id} className="grid grid-cols-[1.2fr_1fr_1fr_auto] items-center gap-2 text-xs py-1.5 hover:bg-emerald-900/10 rounded px-1 cursor-pointer transition-colors">
                        <span className="text-emerald-400 font-mono">{order.rate.toFixed(8)}</span>
                        <span className="text-right text-gray-300 font-mono">{formatVTR(order.requestAmountSatoshis)}</span>
                        <span className="text-right text-gray-400">{expiresIn(order.expiresAt)}</span>
                        <button
                          type="button"
                          data-testid={`trade-discuss-${order.id}`}
                          disabled={!discussion}
                          title={discussion ? `Discuss order ${order.id}` : reason}
                          onClick={event => {
                            event.stopPropagation()
                            discussOrder(order)
                          }}
                          className="flex items-center justify-end gap-1 text-vtorrent-300 hover:text-vtorrent-200 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                        >
                          <MessageCircle size={11} />
                          Discuss
                        </button>
                      </div>
                    )
                  })}
                </div>
              </div>

              {spread && (
                <div className="col-span-2 text-center text-xs text-gray-400">
                  Spread: <span className="text-vtorrent-400 font-mono">{spread}%</span>
                  &nbsp;·&nbsp;
                  Best ask: <span className="text-red-400 font-mono">{sells[0]?.rate.toFixed(8)}</span>
                  &nbsp;·&nbsp;
                  Best bid: <span className="text-emerald-400 font-mono">{buys[0]?.rate.toFixed(8)}</span>
                </div>
              )}
            </div>
          )}
        </>
      )}

      {/* Create Order */}
      {tab === 'create' && (
        <div className="max-w-md card">
          <h3 className="font-semibold text-white text-sm mb-4 flex items-center gap-2">
            <Plus size={16} className="text-vtorrent-400" />
            Create Atomic Swap Order
          </h3>

          <p className="text-sm mb-4">Sell VTR for BTC. To buy VTR, share your addresses from the Swap tab with the maker.</p>
          <div className="space-y-4">
            <div>
              <label className="label" htmlFor="sale-amount">Amount (VTR)</label>
              <input
                id="sale-amount"
                type="number"
                className="input-field font-mono"
                placeholder="0.00000000"
                value={amount}
                onChange={e => setAmount(e.target.value)}
              />
            </div>
            <div>
              <label className="label" htmlFor="sale-price">Price per VTR (BTC)</label>
              <input
                id="sale-price"
                type="number"
                className="input-field font-mono"
                placeholder="0.00000000"
                value={price}
                onChange={e => setPrice(e.target.value)}
              />
            </div>
            <div className="bg-navy-800/60 rounded-lg p-3 flex justify-between text-sm">
              <span className="text-gray-400">Total</span>
              <span className="font-mono text-gray-300">{total} BTC</span>
            </div>

            <div className="flex gap-2 bg-navy-800/40 border border-navy-700/40 rounded-lg p-3 text-xs text-gray-400">
              <Info size={13} className="flex-shrink-0 mt-0.5 text-gray-400" />
              <p>Only match after checking both recipient addresses. Matching locks your VTR.</p>
            </div>
            <input className="input-field" type="password" aria-label="Maker wallet passphrase" placeholder="Maker wallet passphrase" value={password} onChange={e => setPassword(e.target.value)} />
            <input className="input-field" aria-label="2FA code (if enabled)" placeholder="2FA code (if enabled)" value={otp} onChange={e => setOtp(e.target.value)} />
            {placementError && <p role="alert" className="text-red-400">{placementError}</p>}
            <button disabled={!terms || !password || !defaultAddress || !defaultPqAddress || placing}
              className="btn-primary w-full" onClick={placeSale}>
              {placing ? 'Placing…' : 'Place Sell Order'}
            </button>
          </div>
        </div>
      )}

      {/* My Orders — live data filtered by status */}
      {tab === 'myorders' && (
        <div className="card">
          <h3 className="font-semibold text-white text-sm mb-4">My Orders</h3>
          {error ? (
            <div className="flex items-center gap-2 text-xs text-red-400 py-4">
              <AlertCircle size={13} />
              Could not load orders — node may be offline.
            </div>
          ) : orders.length === 0 ? (
            <p className="text-xs text-gray-400 py-4">No orders yet. Create one in the "Create Order" tab.</p>
          ) : (
            <div className="space-y-3">
              {orders.map((order: DexOrder) => {
                const side = orderSide(order)
                const discussion = buildTradeDiscussion(order)
                const discussReason = 'Cannot open chat: invalid order reference'
                return (
                  <div key={order.id} className="flex items-center gap-4 py-3 border-b border-navy-800/60 last:border-0">
                    <div className={`w-2 h-2 rounded-full flex-shrink-0 ${
                      side === 'buy' ? 'bg-emerald-400' : 'bg-red-400'
                    }`} />
                    <div className="flex-1">
                      <div className="flex items-center gap-2">
                        <span className={`text-xs font-medium ${side === 'buy' ? 'text-emerald-400' : 'text-red-400'}`}>
                          {side.toUpperCase()}
                        </span>
                        <span className="text-xs text-gray-400">
                          {formatVTR(side === 'sell' ? order.offerAmountSatoshis : order.requestAmountSatoshis)}
                        </span>
                        <span className="text-xs text-gray-400">@ {order.rate.toFixed(8)}</span>
                      </div>
                      <p className="text-xs text-gray-400 mt-0.5">{createdAgo(order.createdAt)}</p>
                      {order.makerPqAddress && (
                        <p className="text-[10px] text-gray-400 font-mono mt-0.5" title={order.makerPqAddress}>
                          Refund key {order.makerPqAddress.slice(0, 10)}…{order.makerPqAddress.slice(-6)}
                        </p>
                      )}
                    </div>
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        data-testid={`trade-discuss-${order.id}`}
                        disabled={!discussion}
                        title={discussion ? `Discuss order ${order.id}` : discussReason}
                        onClick={() => discussOrder(order)}
                        className="text-xs text-vtorrent-300 hover:text-vtorrent-200 transition-colors disabled:opacity-40 disabled:cursor-not-allowed inline-flex items-center gap-1"
                      >
                        <MessageCircle size={11} />
                        Discuss
                      </button>
                      {order.status === 'open' && (
                        <>
                          <span className="badge-yellow">Open</span>
                          <button
                            onClick={() => handleCancel(order.id)}
                            disabled={cancelling === order.id}
                            className="text-xs text-red-400 hover:text-red-300 transition-colors disabled:opacity-50"
                          >
                            {cancelling === order.id ? 'Cancelling…' : 'Cancel'}
                          </button>
                        </>
                      )}
                      {order.status === 'completed' && (
                        <span className="badge-green flex items-center gap-1"><CheckCircle size={10} /> Completed</span>
                      )}
                      {order.status === 'cancelled' && (
                        <span className="badge-red flex items-center gap-1"><XCircle size={10} /> Cancelled</span>
                      )}
                      {order.status === 'matched' && (
                        <span className="badge-blue">Matched</span>
                      )}
                    </div>
                  </div>
                )
              })}
            </div>
          )}
        </div>
      )}

      {/* Swap lifecycle */}
      {tab === 'swap' && (
        <div className="space-y-6">
          <SwapWorkspace orders={orders} onRefresh={refresh} initialId={placedId} />
          <details className="max-w-md card">
            <summary className="cursor-pointer font-semibold text-white text-sm flex items-center gap-2">
              <ArrowRightLeft size={16} className="text-vtorrent-400" />
              Advanced swap controls
            </summary>
            <p className="text-xs text-gray-400 mt-3 mb-4">
              Match (fund VTR), fund BTC, let the maker claim BTC, then claim VTR. Expiry only enables a refund; it does not prove one occurred.
            </p>

            <div className="space-y-4">
            <div>
              <label className="label" htmlFor="swap-order-id">Order ID</label>
              <input
                id="swap-order-id"
                className="input-field font-mono"
                placeholder="Hex order ID"
                value={swapOrderId}
                onChange={e => { setSwapOrderId(e.target.value); setChainStatus(null); setBtcStatus(null); setRefundHistory(null); setRefundFeeApproved(false) }}
              />
            </div>

            <div>
              <label className="label" htmlFor="swap-passphrase">Wallet passphrase (VTR claim and refund replacement)</label>
              <input
                id="swap-passphrase"
                type="password"
                className="input-field"
                placeholder="Wallet passphrase"
                value={takerPassphrase}
                onChange={e => setTakerPassphrase(e.target.value)}
              />
              <input
                type="text"
                className="input-field mt-2"
                aria-label="Advanced swap 2FA code (if enabled)"
                placeholder="2FA code (if enabled)"
                value={takerOtp}
                onChange={e => setTakerOtp(e.target.value)}
              />
              <p className="text-xs text-slate-400 mt-1">
                Signs with the imported wallet key — the private key never leaves the backend.
              </p>
            </div>

            <div>
              <label className="label" htmlFor="swap-btc-refund">BTC Refund Address</label>
              <input
                id="swap-btc-refund"
                className="input-field font-mono"
                placeholder="bc1q…"
                value={btcRefundAddress}
                onChange={e => setBtcRefundAddress(e.target.value)}
              />
            </div>

            <div>
              <label className="label" htmlFor="swap-preimage">Preimage (hex, for claim)</label>
              <input
                id="swap-preimage"
                className="input-field font-mono"
                placeholder="64 hex chars"
                value={preimage}
                onChange={e => setPreimage(e.target.value)}
              />
            </div>

            {swapError && (
              <div className="flex gap-2 bg-red-900/20 border border-red-800/40 rounded-lg p-3">
                <AlertCircle size={16} className="text-red-400 flex-shrink-0 mt-0.5" />
                <p className="text-red-300 text-sm">{swapError}</p>
              </div>
            )}
            <button
              disabled={swapBusy || !swapOrderId}
              onClick={() => runSwap(async () => {
                const result = await getSwapStatus(swapOrderId)
                setChainStatus(result)
                if (result.btc) setBtcStatus({ orderId: swapOrderId, observation: result.btc })
              }, 'VTR chain state checked; any BTC snapshot is cached')}
              className="btn-secondary text-xs disabled:opacity-50"
            >
              Check VTR chain state
            </button>
            <button disabled={swapBusy || !swapOrderId}
              onClick={() => runSwap(async () => { setRefundHistory(await getVtrRefundHistory(swapOrderId)) }, 'VTR refund fee history loaded')}
              className="btn-secondary text-xs disabled:opacity-50">
              Load VTR refund fee history
            </button>
            {latestRefund && (
              <div className="text-xs space-y-2 border border-gray-700 rounded p-3">
                <p className="break-all">Latest prepared refund: {latestRefund.txid}</p>
                <p>Current total fee: {latestRefund.totalFeeSatoshis} satoshis. Saved versions: {refundHistory?.versions.length}.</p>
                <label className="block">New total fee (VTR satoshis, not an additional fee)
                  <input className="input-field" inputMode="numeric" value={refundFee}
                    onChange={e => { setRefundFee(e.target.value); setRefundFeeApproved(false) }} />
                </label>
                <label className="flex gap-2">
                  <input type="checkbox" checked={refundFeeApproved} disabled={!validRefundFee || swapBusy}
                    onChange={e => setRefundFeeApproved(e.target.checked)} />
                  I approve a total fee of {validRefundFee ? parsedRefundFee : '…'} satoshis, reducing my refund by {validRefundFee ? parsedRefundFee - latestRefund.totalFeeSatoshis : '…'} more satoshis.
                </label>
                <button disabled={swapBusy || !validRefundFee || !refundFeeApproved}
                  onClick={() => runSwap(() => bumpVtrRefund(swapOrderId, latestRefund.txid, parsedRefundFee, takerPassphrase, takerOtp || undefined), 'VTR refund replacement recorded/submitted — check chain state')}
                  className="btn-secondary text-xs disabled:opacity-50">Approve and submit VTR refund replacement</button>
                <p className="text-amber-400">VTR refunds only. History is not confirmation evidence. Original and replacement transactions remain saved. After an uncertain result, use Refund VTR to retry the latest saved version.</p>
              </div>
            )}
            <button
              disabled={swapBusy || !swapOrderId}
              onClick={() => runSwap(async () => {
                const observation = await reconcileBtcSwap(swapOrderId)
                setBtcStatus({ orderId: swapOrderId, observation })
              }, 'BTC scan completed — this is a dated snapshot, not irreversible finality')}
              className="btn-secondary text-xs disabled:opacity-50"
            >
              Scan BTC chain (up to 2 minutes)
            </button>
            {chainStatus && chainStatus.orderId === swapOrderId && (
              <div className="text-xs text-gray-300 space-y-1" aria-live="polite">
                <p>VTR: {chainStatus.vtr.state.replace(/_/g, ' ')} at block {chainStatus.vtr.tipHeight}</p>
                <p>Funding confirmations: {chainStatus.vtr.funding?.confirmations ?? 0}</p>
                <p>Spend confirmations: {chainStatus.vtr.spend?.confirmations ?? 0}</p>
                {chainStatus.vtr.reorgCount > 0 && <p className="text-amber-400">Reorg/resync warnings: {chainStatus.vtr.reorgCount}</p>}
                <p className="text-amber-400">VTR evidence alone does not prove that both legs are complete.</p>
              </div>
            )}
            {btcStatus && btcStatus.orderId === swapOrderId && (
              <div className="text-xs text-gray-300 space-y-1" aria-live="polite">
                <p>BTC snapshot ({btcStatus.observation.network}): {btcStatus.observation.state.replace(/_/g, ' ')}</p>
                <p>Observed: {new Date(btcStatus.observation.observedAt * 1000).toLocaleString()}</p>
                <p>Scanned blocks {btcStatus.observation.scanStart}–{btcStatus.observation.tipHeight}; funding confirmations: {btcStatus.observation.funding?.confirmations ?? 0}; spend confirmations: {btcStatus.observation.spend?.confirmations ?? 0}</p>
                {btcStatus.observation.reorgCount > 0 && <p className="text-amber-400">BTC reorg/resync warnings: {btcStatus.observation.reorgCount}</p>}
                <p className="text-amber-400">Not a live view. No BTC mempool check; an absent transaction may be unconfirmed or outside the scan window. No reservations are released.</p>
              </div>
            )}
            {swapResult && (
              <div className="flex gap-2 bg-emerald-900/20 border border-emerald-800/40 rounded-lg p-3">
                <CheckCircle size={16} className="text-emerald-400 flex-shrink-0 mt-0.5" />
                <p className="text-emerald-300 text-sm">{swapResult}</p>
              </div>
            )}

            <div className="grid grid-cols-2 gap-2">
              <button
                disabled={swapBusy || !swapOrderId || !btcRefundAddress || !takerPassphrase}
                onClick={() => runSwap(
                  () => btcFund({ orderId: swapOrderId, btcRefundAddress, passphrase: takerPassphrase, otpCode: takerOtp || undefined }),
                  'BTC funding broadcast attempted — verify confirmation'
                )}
                className="btn-primary text-xs disabled:opacity-50"
              >
                Fund BTC
              </button>
              <button
                disabled={swapBusy || !swapOrderId || !preimage || !takerPassphrase}
                onClick={() => runSwap(
                  () => vtrClaim({ orderId: swapOrderId, preimage, passphrase: takerPassphrase, otpCode: takerOtp || undefined }),
                  'VTR claim submitted — confirmation pending'
                )}
                className="btn-primary text-xs disabled:opacity-50"
              >
                Claim VTR
              </button>
              <button
                disabled={swapBusy || !swapOrderId || !takerPassphrase}
                onClick={() => runSwap(
                  () => btcClaim(swapOrderId, takerPassphrase, takerOtp || undefined),
                  'BTC claim broadcast attempted — verify confirmation'
                )}
                className="btn-primary text-xs disabled:opacity-50"
              >
                Claim BTC
              </button>
              <button
                disabled={swapBusy || !swapOrderId || !takerPassphrase}
                onClick={() => runSwap(
                  () => swapRefund(swapOrderId, 'vtr', takerPassphrase, takerOtp || undefined),
                  'VTR refund submitted'
                )}
                className="btn-secondary text-xs disabled:opacity-50"
              >
                Refund VTR
              </button>
              <button
                disabled={swapBusy || !swapOrderId || !takerPassphrase}
                onClick={() => runSwap(
                  () => swapRefund(swapOrderId, 'btc', takerPassphrase, takerOtp || undefined),
                  'BTC refund submitted'
                )}
                className="btn-secondary text-xs disabled:opacity-50"
              >
                Refund BTC
              </button>
            </div>
          </div>
        </details>
      </div>
      )}
    </div>
  )
}
