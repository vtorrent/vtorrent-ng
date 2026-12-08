import { useState } from 'react'
import { formatVTR } from '../hooks/useWallet'
import {
  quotePqColdStakeSpend,
  spendPqColdStake,
  type PqColdStakeKeys,
  type PqColdStakeSpendQuote,
} from '../hooks/useNode'

interface PqWithdrawPanelProps {
  contract: PqColdStakeKeys
  defaultAddress: string | null
  onDone: () => void
  onClose: () => void
}

export default function PqWithdrawPanel({
  contract,
  defaultAddress,
  onDone,
  onClose,
}: PqWithdrawPanelProps) {
  const [to, setTo] = useState(defaultAddress ?? '')
  const [amount, setAmount] = useState('')
  const [fee, setFee] = useState('10000')
  const [change, setChange] = useState(defaultAddress ?? '')
  const [quote, setQuote] = useState<PqColdStakeSpendQuote | null>(null)
  const [keyPath, setKeyPath] = useState('')
  const [keyPass, setKeyPass] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [txid, setTxid] = useState<string | null>(null)

  const clearQuote = () => {
    setQuote(null)
    setTxid(null)
  }

  const review = async () => {
    setBusy(true)
    setError(null)
    setTxid(null)
    try {
      const result = await quotePqColdStakeSpend(
        contract.scriptPubkey,
        to.trim(),
        Number(amount),
        Number(fee),
        change.trim() || defaultAddress || undefined,
      )
      setQuote(result)
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason))
    } finally {
      setBusy(false)
    }
  }

  const confirm = async () => {
    if (!quote) return
    setBusy(true)
    setError(null)
    try {
      const result = await spendPqColdStake(quote.quoteId, keyPath.trim(), keyPass)
      setTxid(result)
      setKeyPass('')
      onDone()
    } catch (reason) {
      setQuote(null)
      setTxid(null)
      setKeyPass('')
      setError(reason instanceof Error ? reason.message : String(reason))
    } finally {
      setBusy(false)
    }
  }

  const validAmount = Number(amount) > 0 && Number.isFinite(Number(amount))
  const validFee = Number(fee) > 0 && Number.isFinite(Number(fee))

  return (
    <div data-testid="pq-withdraw-panel" className="mt-4 border border-navy-700 rounded-lg p-3 space-y-3 text-xs">
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-white font-semibold">Withdraw from {contract.label ?? 'PQ cold-stake contract'}</h3>
        <button data-testid="pq-withdraw-close" className="text-gray-400 hover:text-gray-200" onClick={onClose}>
          Close
        </button>
      </div>

      <p className="text-gray-400">
        Spends the largest unspent output for this contract. The encrypted spending-key file signs in
        the backend; its seed never crosses IPC.
      </p>

      <label className="label" htmlFor="pq-withdraw-to">Destination (V… or Q…)</label>
      <input
        id="pq-withdraw-to"
        data-testid="pq-withdraw-to"
        className="input-field"
        value={to}
        onChange={event => { setTo(event.target.value); clearQuote() }}
      />

      <label className="label" htmlFor="pq-withdraw-amount">Amount (satoshis)</label>
      <input
        id="pq-withdraw-amount"
        data-testid="pq-withdraw-amount"
        className="input-field"
        inputMode="numeric"
        value={amount}
        onChange={event => { setAmount(event.target.value); clearQuote() }}
      />

      <label className="label" htmlFor="pq-withdraw-fee">Fee (satoshis)</label>
      <input
        id="pq-withdraw-fee"
        data-testid="pq-withdraw-fee"
        className="input-field"
        inputMode="numeric"
        value={fee}
        onChange={event => { setFee(event.target.value); clearQuote() }}
      />

      <label className="label" htmlFor="pq-withdraw-change">Change address (blank for no change)</label>
      <input
        id="pq-withdraw-change"
        data-testid="pq-withdraw-change"
        className="input-field"
        value={change}
        onChange={event => { setChange(event.target.value); clearQuote() }}
      />

      <button
        data-testid="pq-withdraw-review"
        className="btn-secondary text-xs"
        onClick={review}
        disabled={busy || quote !== null || !to.trim() || !validAmount || !validFee}
      >
        {busy && !quote ? 'Reviewing…' : 'Review withdrawal'}
      </button>

      {quote && (
        <div data-testid="pq-withdraw-quote" className="border border-navy-700 rounded-lg p-2 space-y-1">
          <div className="text-gray-300">Review</div>
          <div className="grid grid-cols-2 gap-2">
            <div><span className="text-gray-400">Available: </span>{formatVTR(quote.availableSatoshis)}</div>
            <div><span className="text-gray-400">Amount: </span>{formatVTR(quote.amountSatoshis)}</div>
            <div><span className="text-gray-400">Fee: </span>{formatVTR(quote.feeSatoshis)}</div>
            <div><span className="text-gray-400">Change: </span>{formatVTR(quote.changeSatoshis)}</div>
          </div>
          <div className="font-mono text-gray-500 break-all">
            {quote.utxoTxid}:{quote.utxoVout}
          </div>

          <label className="label" htmlFor="pq-withdraw-key-path">Encrypted spending-key file</label>
          <input
            id="pq-withdraw-key-path"
            data-testid="pq-withdraw-key-path"
            className="input-field"
            value={keyPath}
            onChange={event => setKeyPath(event.target.value)}
            placeholder="/path/to/wallet.pq-spending-key"
          />
          <label className="label" htmlFor="pq-withdraw-key-passphrase">File passphrase</label>
          <input
            id="pq-withdraw-key-passphrase"
            data-testid="pq-withdraw-key-passphrase"
            type="password"
            className="input-field"
            value={keyPass}
            onChange={event => setKeyPass(event.target.value)}
          />
          <button
            data-testid="pq-withdraw-confirm"
            className="btn-secondary text-xs"
            onClick={confirm}
            disabled={busy || txid !== null || !keyPath.trim() || !keyPass}
          >
            {busy ? 'Signing…' : 'Sign and broadcast'}
          </button>
        </div>
      )}

      {txid && (
        <p data-testid="pq-withdraw-txid" className="text-emerald-400 break-all">
          Withdrawal txid: {txid}
        </p>
      )}
      {error && <p data-testid="pq-withdraw-error" className="text-red-400">{error}</p>}
    </div>
  )
}
