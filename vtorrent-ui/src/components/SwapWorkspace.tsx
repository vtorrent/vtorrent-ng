import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import {
  AlertCircle,
  CheckCircle,
  Clock,
  RefreshCw,
  ShieldCheck,
  Zap,
} from 'lucide-react'
import { isRpcTimeout } from '../api'
import { formatVTR, useWallet } from '../hooks/useWallet'
import { useBtcAddress } from '../hooks/useBtc'
import {
  btcClaim,
  btcFund,
  getSwapDeadlines,
  getSwapStatus,
  importSwapBtcFunding,
  importSwapMatch,
  matchDexOrder,
  reconcileBtcSwap,
  swapRefund,
  vtrClaim,
  type DexOrder,
  type SwapChainStatus,
  type SwapDeadline,
} from '../hooks/useNode'

const VTR_STATE_LABELS: Record<string, string> = {
  not_funded: 'Not funded',
  funding_missing: 'Funding missing',
  funding_prepared: 'Funding prepared',
  funding_pending: 'Funding pending',
  funding_confirming: 'Funding confirming',
  funded: 'Funded',
  invalid_funding: 'Invalid funding',
  claim_prepared: 'Claim prepared',
  claim_pending: 'Claim pending',
  claim_confirming: 'Claim confirming',
  claimed: 'Claimed',
  refund_prepared: 'Refund prepared',
  refund_pending: 'Refund pending',
  refund_confirming: 'Refund confirming',
  refunded: 'Refunded',
  competing_spend_pending: 'Competing spend pending',
  spent_elsewhere: 'Spent elsewhere',
  spend_unknown: 'Spend unknown',
}

// Settlement can see older funding than the fresh BTC claim scan in vtorrent-btc.
const BTC_CLAIM_SCAN_BLOCKS = 1_008
const MIN_BTC_CLAIM_SECONDS = 3_600
const MAX_TIMER_DELAY_MS = 2_147_483_647
const BTC_CLAIM_TIMEOUT_MESSAGE =
  'BTC claim outcome is uncertain. Refresh chain state to reconcile before retrying; do not submit another claim.'

const BTC_STATE_LABELS: Record<string, string> = {
  funding_not_observed: 'Not observed',
  invalid_funding: 'Invalid funding',
  funding_immature: 'Funding immature',
  funding_confirming: 'Funding confirming',
  funded: 'Funded',
  claim_confirming: 'Claim confirming',
  claimed: 'Claimed',
  refund_confirming: 'Refund confirming',
  refunded: 'Refunded',
  spent_elsewhere: 'Spent elsewhere',
}

function orderSide(order: DexOrder): 'buy' | 'sell' {
  return order.offerAsset.toUpperCase() === 'VTR' ? 'sell' : 'buy'
}

function formatAsset(satoshis: number, asset: string): string {
  return asset.toUpperCase() === 'VTR'
    ? formatVTR(satoshis)
    : `${(satoshis / 100_000_000).toFixed(8)} ${asset.toUpperCase()}`
}

function relativeTime(seconds: number): string {
  if (seconds <= 0) return 'expired'
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`
  return `${Math.floor(seconds / 86400)}d`
}

const STEP_STATUS = { done: 'complete', active: 'in progress', pending: 'pending', error: 'error' }

function btcLockStep(btc: SwapChainStatus['btc'] | undefined): keyof typeof STEP_STATUS {
  if (!btc) return 'pending'
  switch (btc.state) {
    case 'invalid_funding':
    case 'spent_elsewhere':
      return 'error'
    case 'funded':
    case 'claim_confirming':
    case 'claimed':
    case 'refund_confirming':
    case 'refunded':
      return (btc.funding?.confirmations ?? 0) >= 6 ? 'done' : 'active'
    default:
      return 'active'
  }
}

function Step({
  label,
  detail,
  state,
}: {
  label: string
  detail?: string
  state: keyof typeof STEP_STATUS
}) {
  const icon = state === 'done'
    ? <CheckCircle size={15} className="text-emerald-400" />
    : state === 'error'
      ? <AlertCircle size={15} className="text-red-400" />
      : state === 'active'
        ? <Clock size={15} className="text-amber-400" />
        : <span className="w-[15px] h-[15px] rounded-full border border-gray-700 block" />
  return (
    <div className="flex items-start gap-3">
      <div className="mt-0.5" role="img" aria-label={`${label}: ${STEP_STATUS[state]}`}>{icon}</div>
      <div>
        <p aria-hidden="true" className={`text-sm ${state === 'pending' ? 'text-gray-400' : 'text-gray-200'}`}>{label}</p>
        {detail && <p className="text-xs text-gray-400 mt-0.5">{detail}</p>}
      </div>
    </div>
  )
}

interface SwapWorkspaceProps {
  initialId?: string
  orders: DexOrder[]
  onRefresh: () => void
}

export default function SwapWorkspace({ orders, onRefresh, initialId }: SwapWorkspaceProps) {
  const [selectedId, setSelectedId] = useState(initialId)
  const selected = selectedId ? orders.find(o => o.id === selectedId)
    : orders.find(o => o.status === 'matched') ?? orders[0]
  return <SwapPanel key={selected?.id} orders={orders} selected={selected} onRefresh={onRefresh} setSelectedId={setSelectedId} />
}

function SwapPanel({ orders, selected, onRefresh, setSelectedId }: SwapWorkspaceProps & {
  selected: DexOrder | undefined
  setSelectedId: (id: string) => void
}) {
  const { defaultAddress, defaultPqAddress } = useWallet()
  const { address: btcAddress, generate: generateBtcAddress } = useBtcAddress()
  const [status, setStatus] = useState<SwapChainStatus | null>(null)
  const [deadline, setDeadline] = useState<(SwapDeadline & { claimCutoff: number }) | null>(null)
  const statusReads = useRef({ started: 0, completed: 0 })
  const [now, setNow] = useState(0)
  const [loading, setLoading] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [statusError, setStatusError] = useState('')
  const [message, setMessage] = useState('')
  const [passphrase, setPassphrase] = useState('')
  const [otpCode, setOtpCode] = useState('')
  const [recipient, setRecipient] = useState('')
  const [recipientPq, setRecipientPq] = useState('')
  const [btcClaimSubmitted, setBtcClaimSubmitted] = useState(false)
  const [btcClaimUncertain, setBtcClaimUncertain] = useState(false)
  const [btcRefundAddress, setBtcRefundAddress] = useState('')
  const [importJson, setImportJson] = useState('')
  const [importBusy, setImportBusy] = useState(false)
  const [importError, setImportError] = useState('')
  const [importMessage, setImportMessage] = useState('')
  const [btcFundingImportJson, setBtcFundingImportJson] = useState('')
  const [btcFundingImportBusy, setBtcFundingImportBusy] = useState(false)
  const [btcFundingImportError, setBtcFundingImportError] = useState('')
  const [btcFundingImportMessage, setBtcFundingImportMessage] = useState('')
  const [btcFundingCopied, setBtcFundingCopied] = useState(false)

  useEffect(() => {
    if (!btcAddress) generateBtcAddress()
  }, [btcAddress, generateBtcAddress])

  const effectiveBtcRefundAddress = btcRefundAddress || btcAddress || ''
  const role = selected && defaultAddress === selected.makerAddress ? 'maker' : 'taker'

  const loadStatus = useCallback(async (orderId: string) => {
    await Promise.resolve()
    const reads = statusReads.current
    const request = ++reads.started
    const requestedAt = Math.floor(Date.now() / 1000)
    setLoading(true)
    try {
      const [nextStatus, deadlines] = await Promise.all([
        getSwapStatus(orderId),
        getSwapDeadlines(),
      ])
      if (request < reads.completed) return
      if (nextStatus.orderId !== orderId) throw new Error('Unexpected swap order ID')
      const next = deadlines.find(item => item.orderId === orderId && item.btcExpiry > 0
        && Number.isFinite(item.btcExpiry) && Number.isFinite(item.secondsRemaining))
      setStatusError('')
      setStatus(nextStatus)
      if (typeof nextStatus.btcClaimRecorded === 'boolean') {
        setBtcClaimUncertain(false)
        setError(current => current === BTC_CLAIM_TIMEOUT_MESSAGE ? '' : current)
      }
      setNow(Math.floor(Date.now() / 1000))
      setDeadline(next ? {
        ...next,
        claimCutoff: Math.min(next.btcExpiry, requestedAt + next.secondsRemaining) - MIN_BTC_CLAIM_SECONDS,
      } : null)
    } catch (err) {
      if (request < reads.completed) return
      setStatus(null)
      setDeadline(null)
      setStatusError(err instanceof Error ? err.message : String(err))
    } finally {
      reads.completed = Math.max(reads.completed, request)
      if (request === reads.started) setLoading(false)
    }
  }, [])

  useEffect(() => {
    const orderId = selected?.id
    if (!orderId || selected?.status === 'open') return
    const first = window.setTimeout(() => loadStatus(orderId), 0)
    const timer = window.setInterval(() => loadStatus(orderId), 10_000)
    return () => {
      window.clearTimeout(first)
      window.clearInterval(timer)
    }
  }, [selected?.id, selected?.status, loadStatus])

  const claimCutoff = deadline?.claimCutoff ?? 0
  useEffect(() => {
    if (role !== 'maker' || claimCutoff <= now) return
    const delay = Math.min(claimCutoff * 1000 - Date.now(), MAX_TIMER_DELAY_MS)
    const timer = window.setTimeout(() => setNow(Math.floor(Date.now() / 1000)), delay)
    return () => window.clearTimeout(timer)
  }, [role, claimCutoff, now])

  const runAction = async (
    action: () => Promise<unknown>,
    success: string,
    options?: { timeoutMessage?: string; onTimeout?: () => void },
  ) => {
    const orderId = selected?.id
    if (!orderId) return
    setBusy(true)
    setError('')
    setMessage('')
    try {
      await action()
      setMessage(success)
      await loadStatus(orderId)
      onRefresh()
    } catch (err) {
      if (isRpcTimeout(err) && options?.timeoutMessage) {
        setError(options.timeoutMessage)
        options.onTimeout?.()
      } else {
        setError(err instanceof Error ? err.message : String(err))
      }
    } finally {
      setBusy(false)
      setPassphrase('')
      setOtpCode('')
    }
  }

  const runImport = async () => {
    setImportBusy(true)
    setImportError('')
    setImportMessage('')
    try {
      const parsed = JSON.parse(importJson) as Record<string, unknown>
      const str = (snake: string, camel: string) => {
        const value = parsed[camel] ?? parsed[snake]
        return typeof value === 'string' ? value : ''
      }
      const num = (snake: string, camel: string) => {
        const value = Number(parsed[camel] ?? parsed[snake])
        if (!Number.isFinite(value)) throw new Error(`Match response is missing ${camel}`)
        return value
      }
      const orderId = str('order_id', 'orderId')
      const makerAddress = str('maker_address', 'makerAddress')
      const hashLock = str('hash_lock', 'hashLock')
      const fundingTxid = str('funding_txid', 'fundingTxid')
      const makerBtcAddress = str('maker_btc_address', 'makerBtcAddress') || undefined
      const importedTaker = str('taker_address', 'takerAddress')
      const makerPqAddress = str('maker_pq_address', 'makerPqAddress')
      const takerPqAddress = str('taker_pq_address', 'takerPqAddress')
      if (!orderId || !makerAddress || !hashLock || !fundingTxid) {
        throw new Error('Match response is missing required fields')
      }
      if (!makerPqAddress) throw new Error('Match response is missing the maker PQ address')
      if (!defaultAddress) throw new Error('No wallet address is available')
      const effectiveTakerPq = takerPqAddress || defaultPqAddress
      if (!effectiveTakerPq) throw new Error('No PQ authorisation address is available')
      if ((importedTaker && importedTaker !== defaultAddress) || effectiveTakerPq !== defaultPqAddress) throw new Error('Match recipient does not match this wallet')
      if (!passphrase) throw new Error('Wallet passphrase is required')
      await importSwapMatch({
        orderId,
        makerAddress,
        takerAddress: importedTaker || defaultAddress,
        makerPqAddress,
        takerPqAddress: effectiveTakerPq,
        vtrAmount: num('vtr_amount', 'vtrAmount'),
        targetAsset: str('target_asset', 'targetAsset') || 'BTC',
        targetAmount: num('target_amount', 'targetAmount'),
        hashLock,
        expiry: num('expiry', 'expiry'),
        fundingTxid,
        makerBtcAddress,
        passphrase,
        otpCode: otpCode || undefined,
      })
      setImportMessage('Match imported. Fund the BTC side next.')
      setPassphrase('')
      setOtpCode('')
      setSelectedId(orderId)
      onRefresh()
    } catch (err) {
      setImportError(err instanceof Error ? err.message : String(err))
    } finally {
      setImportBusy(false)
    }
  }

  const runBtcFundingImport = async () => {
    if (!selected) return
    setBtcFundingImportBusy(true)
    setBtcFundingImportError('')
    setBtcFundingImportMessage('')
    try {
      const parsed: unknown = JSON.parse(btcFundingImportJson)
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        throw new Error('BTC funding details must be a JSON object')
      }
      const record = parsed as Record<string, unknown>
      const str = (snake: string, camel: string) => {
        const value = record[camel] ?? record[snake]
        return typeof value === 'string' ? value.trim() : ''
      }
      const orderId = str('order_id', 'orderId')
      const txid = str('btc_funding_txid', 'btcFundingTxid')
      const refundAddress = str('btc_refund_address', 'btcRefundAddress')
      const expiryValue = Number(record.btc_expiry ?? record.btcExpiry)
      if (!orderId || !txid || !refundAddress || !Number.isFinite(expiryValue) || expiryValue <= 0) {
        throw new Error('BTC funding details are missing required fields')
      }
      if (orderId !== selected.id) {
        throw new Error('BTC funding order id does not match the selected order')
      }
      if (!passphrase) throw new Error('Wallet passphrase is required')
      await importSwapBtcFunding({
        orderId: selected.id,
        btcFundingTxid: txid,
        btcRefundAddress: refundAddress,
        btcExpiry: expiryValue,
        passphrase,
        otpCode: otpCode || undefined,
      })
      setBtcFundingImportMessage('BTC funding details imported.')
      setPassphrase('')
      setOtpCode('')
      setBtcFundingImportJson('')
      await loadStatus(selected.id)
      onRefresh()
    } catch (err) {
      setBtcFundingImportError(err instanceof Error ? err.message : String(err))
    } finally {
      setBtcFundingImportBusy(false)
    }
  }

  const copyBtcFundingDetails = async () => {
    if (!selected || !status?.btcFunding) return
    const text = JSON.stringify({
      order_id: selected.id,
      btc_funding_txid: status.btcFunding.txid,
      btc_refund_address: status.btcFunding.refundAddress,
      btc_expiry: status.btcFunding.expiry,
    }, null, 2)
    try {
      await navigator.clipboard.writeText(text)
      setBtcFundingCopied(true)
      window.setTimeout(() => setBtcFundingCopied(false), 2000)
    } catch {
      setError('Could not copy BTC funding details')
    }
  }

  const vtr = status?.vtr
  const btc = status?.btc
  const btcFunding = status?.btcFunding ?? null
  const match = selected?.matchDetails
  const publicMatch = match && match.orderId === selected?.id ? JSON.stringify(match, [
    'orderId', 'makerAddress', 'makerPqAddress', 'takerAddress', 'takerPqAddress',
    'makerBtcAddress', 'vtrAmount', 'targetAmount', 'targetAsset', 'hashLock', 'expiry', 'fundingTxid',
  ]) : ''
  const vtrFunded = (vtr?.funding?.confirmations ?? 0) >= 6
  const btcLock = btcLockStep(btc)
  const btcFundingDepth = btc?.funding?.confirmations ?? 0
  const btcClaimRecorded = Boolean(selected?.btcClaimRecorded || status?.btcClaimRecorded)
  const btcClaimPending = btcClaimSubmitted || btcClaimRecorded || btcClaimUncertain
  const makerClaim = role === 'maker' && !btcClaimPending && btc?.state === 'funded' && btcFundingDepth >= 6
  const btcFundingDetailsText = selected && btcFunding
    ? JSON.stringify({
        order_id: selected.id,
        btc_funding_txid: btcFunding.txid,
        btc_refund_address: btcFunding.refundAddress,
        btc_expiry: btcFunding.expiry,
      }, null, 2)
    : ''
  const vtrClaimed = vtr?.state === 'claimed'
  const btcClaimed = btc?.state === 'claimed'
  const refunded = Boolean(
    vtr?.state.startsWith('refund') || btc?.state.startsWith('refund')
  )
  const remaining = role === 'maker' && selected && now ? selected.expiresAt - now : deadline?.secondsRemaining
  const expired = remaining !== undefined && remaining <= 0
  const refundable = role === 'maker' ? vtr?.state === 'funded' : btc?.state === 'funded'

  let actionTitle = 'Waiting'
  let actionBody = 'Select an order to see the next step.'
  let actionControls: ReactNode = null
  const actionOtp = (
    <input
      className="input-field"
      aria-label="Action 2FA code (if enabled)"
      placeholder="Action 2FA code (if enabled)"
      value={otpCode}
      onChange={e => setOtpCode(e.target.value)}
    />
  )

  if (selected?.status === 'open') {
    if (role === 'taker') {
      actionTitle = 'Share your recipient addresses'
      actionBody = 'Ask the maker to send you the match JSON after funding.'
    } else {
      actionTitle = 'Match this order'
      actionBody = `Check both taker addresses before locking ${formatVTR(selected.offerAmountSatoshis)} for ${formatAsset(selected.requestAmountSatoshis, selected.requestAsset)}.`
      actionControls = (
        <div className="space-y-3">
          <input className="input-field" aria-label="Taker VTR address" placeholder="Taker VTR address" value={recipient} onChange={e => setRecipient(e.target.value.trim())} disabled={busy} />
          <input className="input-field" aria-label="Taker PQ address" placeholder="Taker PQ address" value={recipientPq} onChange={e => setRecipientPq(e.target.value.trim())} disabled={busy} />
          <input
            type="password"
            className="input-field"
            aria-label="Wallet passphrase"
            placeholder="Wallet passphrase"
            value={passphrase}
            onChange={event => setPassphrase(event.target.value)}
            disabled={busy}
          />
          <input
            type="text"
            className="input-field"
            aria-label="2FA code (if enabled)"
            placeholder="2FA code (if enabled)"
            value={otpCode}
            onChange={event => setOtpCode(event.target.value)}
            disabled={busy}
          />
          <button
            type="button"
            className="btn-primary w-full"
            disabled={!passphrase || !recipient || !recipientPq || recipient === defaultAddress || recipientPq === defaultPqAddress || busy}
            onClick={() => runAction(
              () => matchDexOrder({
                orderId: selected.id,
                takerAddress: recipient,
                takerPqAddress: recipientPq,
                passphrase,
                otpCode: otpCode || undefined,
              }),
              'VTR funding submitted. Share the match with the taker.'
            )}
          >
            {busy ? 'Matching…' : 'Match order'}
          </button>
        </div>
      )
    }
  } else if (selected) {
    if (refunded) {
      actionTitle = vtr?.state === 'refunded' && btc?.state === 'refunded' ? 'Swap refunded' : 'Check refund status'
      actionBody = 'Verify each funded leg independently.'
    } else if (vtrClaimed && btcClaimed) {
      actionTitle = 'Swap complete'
      actionBody = 'Both claims are confirmed. The trade is settled.'
    } else if (vtr?.state.startsWith('claim')) {
      actionTitle = 'Waiting for claim confirmations'
      actionBody = 'Refresh chain state to check BTC. Each claim needs six confirmations.'
    } else if (role === 'maker' && (btcClaimRecorded || btcClaimSubmitted) && !btc?.state?.startsWith('claim')) {
      actionTitle = 'BTC claim recorded'
      actionBody = 'A BTC claim was already submitted, so its secret may be public and refunding VTR is unavailable. Refresh chain state to reconcile the claim before taking another action.'
    } else if (role === 'maker' && btcClaimUncertain && !btc?.state?.startsWith('claim')) {
      actionTitle = 'BTC claim outcome uncertain'
      actionBody = 'The node did not answer before the timeout. A claim may or may not have been submitted. Refresh chain state to reconcile before retrying; do not submit another claim or refund VTR yet.'
    } else if (!vtrFunded || vtr?.state !== 'funded') {
      actionTitle = 'Waiting for VTR funding'
      actionBody = role === 'maker'
        ? 'Your VTR HTLC is being funded and confirmed.'
        : 'The maker is funding the VTR HTLC. This step is automatic.'
    } else if (!btcFunding && !btc) {
      if (role === 'taker') {
        actionTitle = 'Fund the BTC side'
        actionBody = 'Send BTC to the HTLC. Your BTC refund address is used if the swap expires.'
        actionControls = (
          <div className="space-y-3">
            {actionOtp}
            <input
              className="input-field font-mono"
              aria-label="BTC refund address"
              placeholder="BTC refund address"
              value={effectiveBtcRefundAddress}
              onChange={event => setBtcRefundAddress(event.target.value)}
              disabled={busy}
            />
            <input
              type="password"
              className="input-field"
              aria-label="Wallet passphrase"
              placeholder="Wallet passphrase"
              value={passphrase}
              onChange={event => setPassphrase(event.target.value)}
              disabled={busy}
            />
            <button
              type="button"
              className="btn-primary w-full"
              disabled={!effectiveBtcRefundAddress || !passphrase || busy}
              onClick={() => runAction(
                () => btcFund({ orderId: selected.id, btcRefundAddress: effectiveBtcRefundAddress, passphrase, otpCode: otpCode || undefined }),
                'BTC funding submitted. Wait for confirmation.'
              )}
            >
              {busy ? 'Funding BTC…' : 'Fund BTC'}
            </button>
          </div>
        )
      } else {
        actionTitle = 'Waiting for BTC funding'
        actionBody = 'The taker must fund the BTC HTLC before the swap can settle.'
        actionControls = (
          <div className="space-y-3">
            <p className="text-xs text-gray-400">
              Paste the taker&apos;s BTC funding details JSON. The exact HTLC terms
              and confirmed funding transaction are verified before the swap records them.
            </p>
            <textarea
              className="input-field font-mono text-xs"
              rows={4}
              aria-label="Taker's BTC funding JSON"
              placeholder="Paste the taker's BTC funding JSON"
              value={btcFundingImportJson}
              onChange={event => setBtcFundingImportJson(event.target.value)}
              disabled={btcFundingImportBusy}
            />
            <input
              type="password"
              className="input-field"
              aria-label="Maker wallet passphrase"
              placeholder="Maker wallet passphrase"
              value={passphrase}
              onChange={event => setPassphrase(event.target.value)}
              disabled={btcFundingImportBusy}
            />
            <input
              type="text"
              className="input-field"
              aria-label="Maker 2FA code (if enabled)"
              placeholder="Maker 2FA code (if enabled)"
              value={otpCode}
              onChange={event => setOtpCode(event.target.value)}
              disabled={btcFundingImportBusy}
            />
            <button
              type="button"
              data-testid="import-btc-funding"
              className="btn-primary w-full"
              disabled={!btcFundingImportJson || !passphrase || btcFundingImportBusy}
              onClick={() => void runBtcFundingImport()}
            >
              {btcFundingImportBusy ? 'Importing BTC funding…' : 'Import BTC funding'}
            </button>
            {btcFundingImportError && (
              <p className="text-xs text-red-400">{btcFundingImportError}</p>
            )}
            {btcFundingImportMessage && (
              <p className="text-xs text-emerald-400">{btcFundingImportMessage}</p>
            )}
          </div>
        )
      }
    } else if (btc?.state === 'funding_not_observed' && btc.scanStart > 1) {
      actionTitle = 'BTC funding not observed'
      actionBody = `The BTC scan started at block ${btc.scanStart}. Check the original funding height. Do not fund this swap again.`
    } else if (!btcClaimPending && btc?.state === 'funded' && btcFundingDepth > BTC_CLAIM_SCAN_BLOCKS) {
      const leg = role === 'maker' ? 'VTR' : 'BTC'
      actionTitle = 'BTC funding is outside the claim window'
      actionBody = `BTC claims require funding in the last ${BTC_CLAIM_SCAN_BLOCKS.toLocaleString()} blocks. After your ${leg} deadline, refresh chain state to check refund eligibility.`
    } else if (makerClaim && !deadline) {
      actionTitle = 'BTC refund deadline is unavailable'
      actionBody = 'Refresh chain state to check when the BTC claim window closes.'
    } else if (makerClaim && now >= claimCutoff) {
      actionTitle = 'BTC claim window closed'
      actionBody = 'BTC claims require more than one hour before the BTC refund deadline. After your VTR deadline, refresh chain state to check refund eligibility.'
    } else if (makerClaim || (role === 'taker' && btcClaimed)) {
      const maker = role === 'maker'
      actionTitle = maker ? 'Claim BTC' : 'Claim VTR'
      actionBody = maker ? 'Claiming BTC reveals the secret to the taker.' : 'Use the secret verified from the BTC claim.'
      actionControls = (
        <div className="space-y-3">
          {actionOtp}
          <input type="password" className="input-field" aria-label="Wallet passphrase" placeholder="Wallet passphrase" value={passphrase} onChange={e => setPassphrase(e.target.value)} />
          <button type="button" className="btn-primary w-full" disabled={!passphrase || busy}
            onClick={() => runAction(
              async () => {
                if (maker) {
                  try {
                    await btcClaim(selected.id, passphrase, otpCode || undefined)
                    setBtcClaimUncertain(false)
                    setBtcClaimSubmitted(true)
                  } catch (err) {
                    if (!isRpcTimeout(err)) {
                      await loadStatus(selected.id)
                      onRefresh()
                    }
                    throw err
                  }
                } else {
                  await vtrClaim({ orderId: selected.id, preimage: '', passphrase, otpCode: otpCode || undefined })
                }
              },
              maker ? 'BTC claim submitted.' : 'VTR claim submitted.',
              maker ? {
                timeoutMessage: BTC_CLAIM_TIMEOUT_MESSAGE,
                onTimeout: () => setBtcClaimUncertain(true),
              } : undefined
            )}>{actionTitle}</button>
        </div>
      )
    } else if (btc?.state === 'invalid_funding') {
      actionTitle = 'BTC funding is invalid'
      actionBody = 'The observed BTC funding does not match the swap HTLC terms. Do not fund this swap again. Review the recorded funding details and recovery state.'
    } else if (btc?.state === 'spent_elsewhere') {
      actionTitle = 'BTC funding was spent elsewhere'
      actionBody = 'A different transaction spent the BTC funding input. Do not fund or claim this swap again. Check recovery details and wait for reconciliation.'
    } else {
      actionTitle = 'Waiting for chain confirmation'
      actionBody = 'Refresh chain state to check BTC. Each claim needs six confirmations.'
    }

    if (
      expired && refundable && !btc?.state.startsWith('claim') && !vtr?.state.startsWith('claim')
      && !(role === 'maker' && btcClaimPending)
    ) {
      actionTitle = 'Swap expired'
      actionBody = btc?.state === 'invalid_funding'
        ? 'The HTLC deadline passed and the observed BTC funding is invalid. Refund only the side you funded; do not fund this swap again.'
        : btc?.state === 'spent_elsewhere'
          ? 'The HTLC deadline passed and the BTC funding input was spent elsewhere. Refund only the side you funded; do not fund or claim BTC again.'
          : 'The HTLC deadline passed. Refund the side you funded.'
      actionControls = (
        <div className="space-y-3">
          <input
            type="password"
            className="input-field"
            aria-label="Wallet passphrase"
            placeholder="Wallet passphrase"
            value={passphrase}
            onChange={event => setPassphrase(event.target.value)}
            disabled={busy}
          />
          <input
            type="text"
            className="input-field"
            aria-label="2FA code (if enabled)"
            placeholder="2FA code (if enabled)"
            value={otpCode}
            onChange={event => setOtpCode(event.target.value)}
            disabled={busy}
          />
          <div className="flex gap-2">
            <button
              type="button"
              className="flex-1 btn-secondary"
              disabled={busy || !passphrase}
              onClick={() => runAction(
                () => swapRefund(selected.id, role === 'maker' ? 'vtr' : 'btc', passphrase, otpCode || undefined),
                'Refund submitted.'
              )}
            >
              {role === 'maker' ? 'Refund VTR' : 'Refund BTC'}
            </button>
          </div>
        </div>
      )
    }
  }

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <div>
          <h2 className="font-semibold text-white flex items-center gap-2">
            <Zap size={16} className="text-vtorrent-400" />
            Swap workspace
          </h2>
          <p className="text-xs text-gray-400 mt-1">
            Select an order, follow the timeline, and take the next valid action.
          </p>
        </div>
        <button
          type="button"
          onClick={() => selected && loadStatus(selected.id)}
          disabled={!selected || loading}
          className="btn-secondary text-xs flex items-center gap-1.5"
        >
          <RefreshCw size={12} className={loading ? 'animate-spin' : ''} />
          Refresh
        </button>
      </div>

      <div className="card space-y-2">
        <p>Share these public addresses with the maker to receive VTR.</p>
        <input readOnly aria-label="Your VTR address" className="input-field" value={defaultAddress ?? ''} />
        <input readOnly aria-label="Your PQ address" className="input-field" value={defaultPqAddress ?? ''} />
      </div>
      <details className="card">
        <summary className="text-sm font-medium text-gray-200 cursor-pointer">
          Import a match from another node
        </summary>
        <div className="space-y-3 mt-3">
          <p className="text-xs text-gray-400">
            Paste the maker&apos;s match response JSON. Your wallet address becomes
            the taker, and every term is verified against the confirmed VTR HTLC.
          </p>
          <textarea
            className="input-field font-mono text-xs"
            rows={4}
            aria-label="Maker's match response JSON"
            placeholder="Paste the maker's match response JSON"
            value={importJson}
            onChange={event => setImportJson(event.target.value)}
            disabled={importBusy}
          />
          <input
            type="password"
            className="input-field"
            aria-label="Import wallet passphrase"
            placeholder="Import wallet passphrase"
            value={passphrase}
            onChange={event => setPassphrase(event.target.value)}
            disabled={importBusy}
          />
          <input
            type="text"
            className="input-field"
            aria-label="Import 2FA code (if enabled)"
            placeholder="2FA code (if enabled)"
            value={otpCode}
            onChange={event => setOtpCode(event.target.value)}
            disabled={importBusy}
          />
          <button
            type="button"
            className="btn-primary w-full"
            disabled={!importJson || !passphrase || importBusy}
            onClick={runImport}
          >
            {importBusy ? 'Importing…' : 'Import match'}
          </button>
          {importError && <p className="text-xs text-red-400">{importError}</p>}
          {importMessage && <p className="text-xs text-emerald-400">{importMessage}</p>}
        </div>
      </details>

      {orders.length === 0 ? (
        <div className="card text-sm text-gray-400">
          No orders yet. Create an order or wait for the order book to update.
        </div>
      ) : (
        <div className="grid gap-2">
          {orders.map(order => {
            const side = orderSide(order)
            return (
              <button
                key={order.id}
                type="button"
                onClick={() => setSelectedId(order.id)}
                className={`w-full text-left rounded-xl border px-4 py-3 transition-colors ${
                  order.id === selected?.id
                    ? 'border-vtorrent-500/60 bg-vtorrent-500/10'
                    : 'border-navy-700/60 bg-navy-900/30 hover:border-navy-600'
                }`}
              >
                <div className="flex items-center justify-between gap-3">
                  <div className="flex items-center gap-2">
                    <span className={`text-xs font-semibold ${side === 'buy' ? 'text-emerald-400' : 'text-red-400'}`}>
                      {side.toUpperCase()}
                    </span>
                    <span className="text-sm text-gray-200">
                      {formatAsset(order.offerAmountSatoshis, order.offerAsset)}
                    </span>
                    <span className="text-xs text-gray-400">for</span>
                    <span className="text-sm text-gray-300">
                      {formatAsset(order.requestAmountSatoshis, order.requestAsset)}
                    </span>
                  </div>
                  <span className={`text-xs px-2 py-0.5 rounded-full ${
                    order.status === 'matched'
                      ? 'bg-vtorrent-900/40 text-vtorrent-300'
                      : order.status === 'open'
                        ? 'bg-emerald-900/30 text-emerald-300'
                        : 'bg-navy-800 text-gray-400'
                  }`}>
                    {order.status}
                  </span>
                </div>
                <div className="flex items-center gap-3 mt-1 text-xs text-gray-400">
                  <span className="font-mono">{order.rate.toFixed(8)}</span>
                  <span>expires {new Date(order.expiresAt * 1000).toLocaleDateString()}</span>
                  <span className="font-mono truncate">{order.id.slice(0, 12)}…</span>
                </div>
              </button>
            )
          })}
        </div>
      )}

      {selected && (
        <div className="card space-y-5">
          <div className="flex items-center justify-between gap-3">
            <div>
              <p className="text-sm font-medium text-white">
                {orderSide(selected) === 'buy' ? 'Buy' : 'Sell'}{' '}
                {formatAsset(selected.offerAmountSatoshis, selected.offerAsset)}
              </p>
              <p className="text-xs text-gray-400 mt-0.5">
                You are the {role}. Order {selected.id.slice(0, 12)}…
              </p>
            </div>
            <span className="text-xs text-gray-400">
              {selected.status === 'matched' ? 'Active swap' : selected.status}
            </span>
          </div>

          {selected.status !== 'open' && (
            <>
              <div className="space-y-3">
                <Step
                  label="VTR locked"
                  detail={vtr ? VTR_STATE_LABELS[vtr.state] ?? vtr.state : 'Loading…'}
                  state={vtrFunded ? 'done' : vtr?.state === 'invalid_funding' ? 'error' : 'active'}
                />
                <Step
                  label="BTC locked"
                  detail={btc ? BTC_STATE_LABELS[btc.state] ?? btc.state : 'BTC state not scanned'}
                  state={btcLock}
                />
                <Step
                  label="BTC claimed"
                  detail={btcClaimed ? 'Confirmed' : 'Waiting for the maker'}
                  state={btcClaimed ? 'done' : btcLock === 'done' ? 'active' : 'pending'}
                />
                <Step
                  label="VTR claimed"
                  detail={vtrClaimed ? 'Confirmed' : 'Waiting for the taker'}
                  state={vtrClaimed ? 'done' : vtrFunded ? 'active' : 'pending'}
                />
              </div>

              {remaining !== undefined && (
                <div className={`rounded-lg border px-3 py-2.5 text-xs ${
                  expired
                    ? 'border-red-800/40 bg-red-900/15 text-red-300'
                    : deadline?.atRisk
                      ? 'border-amber-800/40 bg-amber-900/15 text-amber-300'
                      : 'border-navy-700/60 bg-navy-900/40 text-gray-400'
                }`}>
                  {role === 'maker' ? 'VTR' : 'BTC'} refund deadline: {relativeTime(remaining)}
                </div>
              )}

              {role === 'maker' && publicMatch && (
                <div className="space-y-2">
                  <p>Share the match with the taker after six VTR confirmations.</p>
                  <textarea readOnly className="input-field" aria-label="Match JSON" onFocus={e => e.target.select()} value={publicMatch} />
                  <button className="btn-secondary" onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(publicMatch)
                      setMessage('Match copied')
                    } catch { setError('Select and copy the match JSON manually.') }
                  }}>Copy match details</button>
                </div>
              )}
              {role === 'taker' && btcFunding && (
                <div
                  data-testid="btc-funding-details"
                  className="rounded-lg border border-navy-700/60 bg-navy-900/40 p-3 space-y-2"
                >
                  <p className="text-xs text-gray-300">
                    Share these BTC funding details with the maker:
                  </p>
                  <pre className="text-[11px] font-mono text-gray-400 whitespace-pre-wrap break-all">
                    {btcFundingDetailsText}
                  </pre>
                  <button
                    type="button"
                    className="btn-secondary text-xs"
                    onClick={() => void copyBtcFundingDetails()}
                  >
                    {btcFundingCopied ? 'Copied' : 'Copy BTC funding details'}
                  </button>
                </div>
              )}

              <div className="rounded-xl border border-vtorrent-900/40 bg-vtorrent-900/10 p-4 space-y-3">
                <div className="flex items-start gap-2">
                  <ShieldCheck size={16} className="text-vtorrent-400 flex-shrink-0 mt-0.5" />
                  <div>
                    <p className="text-sm font-medium text-white">{actionTitle}</p>
                    <p className="text-xs text-gray-400 mt-0.5">{actionBody}</p>
                  </div>
                </div>
                {actionControls}
              </div>
            </>
          )}

          {selected.status === 'open' && actionControls && (
            <div className="rounded-xl border border-vtorrent-900/40 bg-vtorrent-900/10 p-4 space-y-3">
              <div>
                <p className="text-sm font-medium text-white">{actionTitle}</p>
                <p className="text-xs text-gray-400 mt-0.5">{actionBody}</p>
              </div>
              {actionControls}
            </div>
          )}

          {selected.status === 'open' && !actionControls && (
            <div className="rounded-xl border border-navy-700/60 bg-navy-900/40 p-4">
              <p className="text-sm font-medium text-white">{actionTitle}</p>
              <p className="text-xs text-gray-400 mt-0.5">{actionBody}</p>
            </div>
          )}

          {error && (
            <div className="flex items-start gap-2 bg-red-900/20 border border-red-800/30 rounded-lg px-3 py-2.5">
              <AlertCircle size={14} className="text-red-400 flex-shrink-0 mt-0.5" />
              <p className="text-xs text-red-300">{error}</p>
            </div>
          )}
          {statusError && (
            <div className="flex items-start gap-2 bg-red-900/20 border border-red-800/30 rounded-lg px-3 py-2.5">
              <AlertCircle size={14} className="text-red-400 flex-shrink-0 mt-0.5" />
              <p className="text-xs text-red-300">{statusError}</p>
            </div>
          )}

          {message && (
            <div className="flex items-start gap-2 bg-emerald-900/15 border border-emerald-800/30 rounded-lg px-3 py-2.5">
              <CheckCircle size={14} className="text-emerald-400 flex-shrink-0 mt-0.5" />
              <p className="text-xs text-emerald-300">{message}</p>
            </div>
          )}

          <div className="flex items-center justify-between gap-3">
            <button
              type="button"
              className="btn-secondary text-xs"
              disabled={busy}
              onClick={() => runAction(
                () => reconcileBtcSwap(selected.id),
                'BTC chain state refreshed.',
                {
                  timeoutMessage: 'BTC chain state is uncertain until a fresh scan completes. Refresh again or check the recorded claim; no claim or refund was retried automatically.',
                }
              )}
            >
              {busy ? 'Refreshing…' : 'Refresh chain state'}
            </button>
            <details className="text-xs text-gray-400">
              <summary className="cursor-pointer hover:text-gray-300">Advanced details</summary>
              <div className="mt-2 space-y-1 font-mono text-[11px] text-gray-400 break-all">
                <p>order: {selected.id}</p>
                <p>vtr: {vtr?.state ?? 'unknown'}</p>
                <p>btc: {btc?.state ?? 'not scanned'}</p>
                <p>vtr funding: {vtr?.funding?.txid ?? 'none'}</p>
                <p>btc funding: {btc?.funding?.txid ?? 'none'}</p>
                <p>vtr spend: {vtr?.spend?.txid ?? vtr?.pendingSpendTxid ?? 'none'}</p>
                <p>btc spend: {btc?.spend?.txid ?? 'none'}</p>
                <p>deadline: {deadline ? `${deadline.btcExpiry} (${deadline.secondsRemaining}s)` : 'none'}</p>
              </div>
            </details>
          </div>
        </div>
      )}
    </div>
  )
}
