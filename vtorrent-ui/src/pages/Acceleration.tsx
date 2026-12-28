import { useEffect, useRef, useState } from 'react'
import { describeError, tauriInvoke } from '../api'
import { useWallet } from '../hooks/useWallet'

type Range = { minimum_fee_sats: number; maximum_fee_sats: number }
type Output = { vout: number; address: string; value_sats: number; mixed: Range | null } & (Range | { minimum_fee_sats?: never; maximum_fee_sats?: never })
type Funding = {
  confirmed_input: { txid: string; vout: number; value_sats: number } | null
  input_sats: number
  total_input_sats: number
  allow_confirmed_input: boolean
}
type Quote = Funding & {
  quote_id: string
  txid: string
  vout: number
  fee_sats: number
  expires_at: number
  address: string
  return_sats: number
  parent_fee_sats: number
  estimated_package_sat_per_byte: number
  warning: string
}
export type Receipt = Funding & { child_txid: string; package_sat_per_byte: number; relay_queued: boolean; fee_sats: number; return_sats: number }
export type Confirmation = Pick<Quote, 'txid' | 'vout' | 'fee_sats' | 'quote_id' | 'allow_confirmed_input'> & {
  confirm: true; passphrase: FormDataEntryValue | null; otp_code: FormDataEntryValue | null
}
type Props = { txid: string; onConfirm: (request: Confirmation) => void }

export function FundingDetails({ funding }: { funding: Funding }) {
  const coin = funding.confirmed_input
  if (!coin) return null
  return <div className="space-y-1 text-sm">
    <p>Pending output: {funding.input_sats} sats</p>
    <p className="break-all">Confirmed input: {coin.value_sats} sats · <span className="font-mono text-xs">{coin.txid}:{coin.vout}</span></p>
    <p>Total inputs: {funding.total_input_sats} sats</p>
  </div>
}
type Step = { kind: 'idle' | 'editing' | 'previewing' } | { kind: 'review'; quote: Quote }

export function Acceleration(props: Props) {
  const { isUnlocked, has2FA, defaultAddress } = useWallet()
  return isUnlocked ? <Editor key={defaultAddress} {...props} has2FA={has2FA} /> : null
}

function Editor({ txid, onConfirm, has2FA }: Props & { has2FA: boolean }) {
  const [outputs, setOutputs] = useState<Output[]>([])
  const [index, setIndex] = useState('')
  const [fee, setFee] = useState('')
  const [allow, setAllow] = useState(false)
  const [step, setStep] = useState<Step>({ kind: 'idle' })
  const [message, setMessage] = useState('')
  const [lookupFailed, setLookupFailed] = useState(false)
  const busy = useRef(false)
  const request = useRef(0)
  const selected = outputs.find(o => String(o.vout) === index)
  const sats = Number(fee)
  const mixed = selected && sats > selected.value_sats - 546
  const range = mixed ? allow && selected.mixed : selected
  const valid = range && range.minimum_fee_sats !== undefined && /^\d+$/.test(fee) && Number.isSafeInteger(sats) &&
    sats >= range.minimum_fee_sats && sats <= range.maximum_fee_sats

  useEffect(() => {
    let active = true
    let checking = false
    let previous = ''
    async function lookup() {
      if (checking || busy.current) return
      checking = true
      try {
        const result = await tauriInvoke<Output[]>('cpfp_outputs', { txid })
        if (!active || busy.current) return
        setLookupFailed(false)
        const signature = JSON.stringify(result)
        if (signature === previous) return
        previous = signature
        request.current++
        setOutputs(result)
        setAllow(false)
        setIndex(result.length === 1 ? String(result[0].vout) : '')
        setStep({ kind: 'idle' })
      } catch {
        if (!active || busy.current) return
        previous = ''
        request.current++
        setOutputs([])
        setStep({ kind: 'idle' })
        setLookupFailed(true)
      } finally {
        checking = false
      }
    }
    void lookup()
    const timer = setInterval(lookup, 15000)
    return () => { active = false; clearInterval(timer) }
  }, [txid])

  useEffect(() => {
    if (step.kind !== 'review') return
    const timer = setTimeout(() => {
      setStep({ kind: 'editing' })
      setMessage('Quote expired. Preview again.')
    }, Math.max(0, step.quote.expires_at * 1000 - Date.now()))
    return () => clearTimeout(timer)
  }, [step])

  function edit() {
    request.current++
    setStep({ kind: 'editing' })
    setMessage('')
  }

  async function preview() {
    if (!valid || !selected || busy.current) return
    const id = ++request.current
    setStep({ kind: 'previewing' })
    setMessage('')
    const selection = { txid, vout: selected.vout, fee_sats: sats, allow_confirmed_input: allow }
    try {
      const quote = await tauriInvoke<Quote>('quote_cpfp', { selection })
      if (id !== request.current) return
      const coin = quote.confirmed_input
      const total = selected.value_sats + (coin?.value_sats ?? 0)
      if (quote.txid !== txid || quote.vout !== selected.vout || quote.address !== selected.address ||
          quote.allow_confirmed_input !== allow || Boolean(coin) !== mixed ||
          (coin && (!/^[a-f0-9]{64}$/.test(coin.txid) || !Number.isSafeInteger(coin.vout) || coin.vout < 0 || coin.vout > 0xffffffff || !Number.isSafeInteger(coin.value_sats) || coin.value_sats <= 0)) ||
          quote.input_sats !== selected.value_sats || !Number.isSafeInteger(total) || quote.total_input_sats !== total ||
          quote.fee_sats !== sats || quote.return_sats !== total - sats || quote.return_sats < 546) {
        throw new Error('Payment changed. Check the output again.')
      }
      setStep({ kind: 'review', quote })
    } catch (error) {
      if (id !== request.current) return
      setStep({ kind: 'editing' })
      setMessage(describeError(error, 'Could not preview payment.'))
    }
  }

  function submit(form: HTMLFormElement) {
    if (step.kind !== 'review' || busy.current || Date.now() >= step.quote.expires_at * 1000) return
    busy.current = true
    const { quote_id, vout, fee_sats } = step.quote
    const data = new FormData(form)
    form.reset()
    onConfirm({ txid, vout, fee_sats, quote_id, confirm: true, allow_confirmed_input: step.quote.allow_confirmed_input,
      passphrase: data.get('passphrase'), otp_code: data.get('otp_code') })
  }

  if (!outputs.length && !message && !lookupFailed) return null
  return <section aria-label="Payment acceleration" className="space-y-3 text-sm text-gray-300">
    {lookupFailed && <p role="alert">Cannot check payment eligibility. Retrying shortly.</p>}
    {message && <p role="alert" className="text-amber-300">{message}</p>}
    {outputs.length > 0 && (step.kind === 'idle' ? (
      <button className="btn-secondary w-full" onClick={edit}>Accelerate</button>
    ) : (
      <div className="rounded-lg bg-navy-800 p-4 space-y-3">
        <h3 className="font-semibold text-white">Accelerate payment</h3>
        <label className="block">Wallet output
          <select className="input-field w-full mt-1" value={index} onChange={event => { edit(); setAllow(false); setIndex(event.target.value) }}>
            <option value="" disabled>Choose an output</option>
            {outputs.map(o => <option key={o.vout} value={o.vout}>#{o.vout} · {o.value_sats} sats · {o.address}</option>)}
          </select>
        </label>
        {selected && <p className="break-all font-mono text-xs">{selected.address}</p>}
        <label className="block">Child fee (sats)
          <input className="input-field w-full mt-1" inputMode="numeric" value={fee} onChange={event => { edit(); setFee(event.target.value) }} />
        </label>
        {selected?.minimum_fee_sats !== undefined && <p className="text-xs">Fee range: {selected.minimum_fee_sats} to {selected.maximum_fee_sats} sats. Leave at least 546 sats.</p>}
        {selected?.mixed && <label className="block">
          <input type="checkbox" checked={allow} onChange={event => { edit(); setAllow(event.target.checked) }} /> Allow one confirmed coin from this address if needed
          <span className="block text-xs mt-1">Fee with extra coin: {selected.mixed.minimum_fee_sats} to {selected.mixed.maximum_fee_sats} sats.</span>
        </label>}
        {step.kind === 'review' ? (
          <form className="space-y-3" onSubmit={event => { event.preventDefault(); void submit(event.currentTarget) }}>
            <FundingDetails funding={step.quote} />
            <p>Parent fee: {step.quote.parent_fee_sats} sats. Child fee: {step.quote.fee_sats} sats.</p>
            <p className="break-all">Return {step.quote.return_sats} sats to {step.quote.address}</p>
            <p>Estimated combined rate: {step.quote.estimated_package_sat_per_byte.toFixed(2)} sat/byte</p>
            <p>Expires at {new Date(step.quote.expires_at * 1000).toLocaleTimeString()}</p>
            <p className="text-amber-300 text-xs">{step.quote.warning}</p>
            <label className="block">Passphrase<input className="input-field w-full" name="passphrase" autoComplete="current-password" type="password" required /></label>
            {has2FA && <label className="block">Authenticator code<input className="input-field w-full" name="otp_code" type="password" inputMode="numeric" autoComplete="one-time-code" required /></label>}
            <button className="btn-primary w-full" type="submit">Confirm {step.quote.fee_sats} sat fee</button>
          </form>
        ) : <button className="btn-primary w-full" disabled={!valid || step.kind === 'previewing'} onClick={preview}>Preview payment</button>}
      </div>
    ))}
  </section>
}
