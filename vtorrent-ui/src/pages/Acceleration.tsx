import { useEffect, useRef, useState } from 'react'
import { describeError, tauriInvoke } from '../api'
import { useWallet } from '../hooks/useWallet'

type Output = { vout: number; address: string; value_sats: number; minimum_fee_sats: number }
type Quote = {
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
export type Receipt = { child_txid: string; package_sat_per_byte: number; relay_queued: boolean }
type Props = { txid: string; onReceipt: (result: Receipt) => void }
type Step = { kind: 'idle' | 'editing' | 'previewing' | 'submitting' } | { kind: 'review'; quote: Quote }

export function Acceleration(props: Props) {
  const { isUnlocked, has2FA, defaultAddress } = useWallet()
  return isUnlocked ? <Editor key={defaultAddress} {...props} has2FA={has2FA} /> : null
}

function Editor({ txid, onReceipt, has2FA }: Props & { has2FA: boolean }) {
  const [outputs, setOutputs] = useState<Output[]>([])
  const [index, setIndex] = useState('')
  const [fee, setFee] = useState('')
  const [step, setStep] = useState<Step>({ kind: 'idle' })
  const [message, setMessage] = useState('')
  const [lookupFailed, setLookupFailed] = useState(false)
  const [revision, setRevision] = useState(0)
  const busy = useRef(false)
  const request = useRef(0)
  const selected = outputs.find(o => String(o.vout) === index)
  const sats = Number(fee)
  const valid = selected && /^\d+$/.test(fee) && Number.isSafeInteger(sats) &&
    sats >= selected.minimum_fee_sats && sats <= selected.value_sats - 546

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
  }, [txid, revision])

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
    const selection = { txid, vout: selected.vout, fee_sats: sats }
    try {
      const quote = await tauriInvoke<Quote>('quote_cpfp', { selection })
      if (id !== request.current) return
      if (quote.txid !== txid || quote.vout !== selected.vout || quote.address !== selected.address ||
          quote.fee_sats !== sats || quote.return_sats !== selected.value_sats - sats) {
        throw new Error('Payment changed. Check the output again.')
      }
      setStep({ kind: 'review', quote })
    } catch (error) {
      if (id !== request.current) return
      setStep({ kind: 'editing' })
      setMessage(describeError(error, 'Could not preview payment.'))
    }
  }

  async function submit(form: HTMLFormElement) {
    if (step.kind !== 'review' || busy.current || Date.now() >= step.quote.expires_at * 1000) return
    busy.current = true
    const { quote_id, vout, fee_sats } = step.quote
    const data = new FormData(form)
    form.reset()
    setStep({ kind: 'submitting' })
    try {
      const receipt = await tauriInvoke<Receipt>('confirm_cpfp', { request: {
        txid, vout, fee_sats, quote_id, confirm: true,
        passphrase: data.get('passphrase'), otp_code: data.get('otp_code'),
      } })
      onReceipt(receipt)
    } catch (error) {
      busy.current = false
      setOutputs([])
      setStep({ kind: 'idle' })
      setMessage(`${describeError(error, 'Could not confirm the result.')} Check Activity before retrying.`)
      setRevision(value => value + 1)
    }
  }

  if (!outputs.length && !message && !lookupFailed) return null
  return <section aria-label="Payment acceleration" className="space-y-3 text-sm text-gray-300">
    {lookupFailed && <p role="alert">Cannot check payment eligibility. Retrying shortly.</p>}
    {message && <p role="alert" className="text-amber-300">{message}</p>}
    {outputs.length > 0 && (step.kind === 'idle' ? (
      <button className="btn-secondary w-full" onClick={edit}>Accelerate</button>
    ) : step.kind === 'submitting' ? <p role="status">Submitting payment…</p> : (
      <div className="rounded-lg bg-navy-800 p-4 space-y-3">
        <h3 className="font-semibold text-white">Accelerate payment</h3>
        <label className="block">Wallet output
          <select className="input-field w-full mt-1" value={index} onChange={event => { edit(); setIndex(event.target.value) }}>
            <option value="" disabled>Choose an output</option>
            {outputs.map(o => <option key={o.vout} value={o.vout}>#{o.vout} · {o.value_sats} sats · {o.address}</option>)}
          </select>
        </label>
        {selected && <p className="break-all font-mono text-xs">{selected.address}</p>}
        <label className="block">Child fee (sats)
          <input className="input-field w-full mt-1" inputMode="numeric" value={fee} onChange={event => { edit(); setFee(event.target.value) }} />
        </label>
        {selected && <p className="text-xs">Minimum {selected.minimum_fee_sats} sats. Leave at least 546 sats.</p>}
        {step.kind === 'review' ? (
          <form className="space-y-3" onSubmit={event => { event.preventDefault(); void submit(event.currentTarget) }}>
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
