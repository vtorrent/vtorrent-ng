import { useEffect, useState } from 'react'
import { AlertCircle, CheckCircle, RefreshCw, Tag } from 'lucide-react'
import { describeError } from '../api'
import {
  listNames,
  registerName,
  resolveName,
  updateName,
  type NameRecord,
} from '../hooks/useNode'

export default function NameServicePanel() {
  const [names, setNames] = useState<NameRecord[]>([])
  const [loading, setLoading] = useState(false)
  const [name, setName] = useState('')
  const [address, setAddress] = useState('')
  const [passphrase, setPassphrase] = useState('')
  const [otpCode, setOtpCode] = useState('')
  const [resolved, setResolved] = useState<NameRecord | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [message, setMessage] = useState('')

  const refresh = async () => {
    setLoading(true)
    try {
      setNames(await listNames())
    } catch {
      /* Names are optional until the node/wallet is available. */
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    let cancelled = false
    listNames()
      .then(records => {
        if (!cancelled) setNames(records)
      })
      .catch(() => {
        /* Names are optional until the node/wallet is available. */
      })
    return () => {
      cancelled = true
    }
  }, [])

  const resolve = async () => {
    if (!name.trim()) return
    setError('')
    setResolved(null)
    try {
      setResolved(await resolveName(name.trim()))
    } catch (reason) {
      setError(describeError(reason, 'Could not resolve the name'))
    }
  }

  const submit = async (update: boolean) => {
    if (!name.trim() || !passphrase.trim()) return
    setBusy(true)
    setError('')
    setMessage('')
    try {
      const result = update
        ? await updateName({
            name: name.trim(),
            address: address.trim() || undefined,
            passphrase,
            otpCode: otpCode.trim() || undefined,
          })
        : await registerName({
            name: name.trim(),
            address: address.trim() || undefined,
            passphrase,
            otpCode: otpCode.trim() || undefined,
          })
      setMessage(`${update ? 'Updated' : 'Registered'} ${result.name}.vtr → ${result.address}`)
      setPassphrase('')
      setOtpCode('')
      await refresh()
    } catch (reason) {
      setError(describeError(reason, 'Could not submit the name transaction'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="card space-y-4" data-testid="name-service-panel">
      <div className="flex items-center justify-between">
        <h2 className="text-sm font-medium text-gray-300 flex items-center gap-2">
          <Tag size={15} className="text-vtorrent-400" /> VTR names (.vtr)
        </h2>
        <button
          type="button"
          className="btn-secondary text-xs flex items-center gap-1"
          onClick={() => void refresh()}
          disabled={loading}
        >
          <RefreshCw size={12} className={loading ? 'animate-spin' : ''} /> Refresh
        </button>
      </div>
      <p className="text-xs text-amber-300" data-testid="name-privacy-warning">
        Registering or updating a name broadcasts a public on-chain transaction that links
        the name to the funding/owner address. This is visible to anyone; nothing is sent
        until you submit.
      </p>
      <div className="grid gap-2 sm:grid-cols-2">
        <label className="text-xs text-gray-400">
          Name
          <input
            className="input-field w-full text-xs mt-1"
            placeholder="alice.vtr"
            value={name}
            onChange={event => setName(event.target.value)}
          />
        </label>
        <label className="text-xs text-gray-400">
          Target address (optional)
          <input
            className="input-field w-full text-xs mt-1 font-mono"
            placeholder="V… (defaults to primary)"
            value={address}
            onChange={event => setAddress(event.target.value)}
          />
        </label>
        <label className="text-xs text-gray-400">
          Wallet passphrase
          <input
            type="password"
            className="input-field w-full text-xs mt-1"
            value={passphrase}
            onChange={event => setPassphrase(event.target.value)}
          />
        </label>
        <label className="text-xs text-gray-400">
          OTP code (if 2FA)
          <input
            className="input-field w-full text-xs mt-1"
            inputMode="numeric"
            value={otpCode}
            onChange={event => setOtpCode(event.target.value)}
          />
        </label>
      </div>
      <div className="flex flex-wrap gap-2">
        <button type="button" className="btn-secondary text-xs" onClick={() => void resolve()}>
          Resolve name
        </button>
        <button
          type="button"
          className="btn-secondary text-xs"
          disabled={busy}
          onClick={() => void submit(false)}
        >
          Register name
        </button>
        <button
          type="button"
          className="btn-secondary text-xs"
          disabled={busy}
          onClick={() => void submit(true)}
        >
          Update name
        </button>
      </div>
      {resolved && (
        <div className="rounded border border-vtorrent-900/30 bg-navy-900/30 px-3 py-2 text-xs text-gray-300">
          <span className="font-mono break-all">{resolved.name}.vtr → {resolved.address}</span>
          {resolved.fresh && (
            <p className="text-amber-300 mt-1">
              Recently updated; verify the resolved address before sending.
            </p>
          )}
        </div>
      )}
      {error && (
        <div className="flex items-center gap-2 text-xs text-red-400">
          <AlertCircle size={13} /> {error}
        </div>
      )}
      {message && (
        <div className="flex items-center gap-2 text-xs text-emerald-400">
          <CheckCircle size={13} /> {message}
        </div>
      )}
      {names.length > 0 && (
        <div className="overflow-x-auto rounded-lg border border-vtorrent-900/20">
          <table className="w-full text-left text-xs">
            <thead className="bg-navy-900/60 text-gray-400">
              <tr>
                <th className="px-3 py-2 font-medium">Name</th>
                <th className="px-3 py-2 font-medium">Address</th>
                <th className="px-3 py-2 font-medium">Updated block</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-vtorrent-900/20">
              {names.map(record => (
                <tr key={record.name}>
                  <td className="px-3 py-2 text-gray-200">
                    {record.name}.vtr {record.fresh && <span className="text-amber-300">fresh</span>}
                  </td>
                  <td className="px-3 py-2 font-mono text-gray-300 break-all">{record.address}</td>
                  <td className="px-3 py-2 text-gray-400">{record.updatedHeight}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  )
}
