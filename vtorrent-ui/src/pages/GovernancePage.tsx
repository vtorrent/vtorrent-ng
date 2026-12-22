import { useEffect, useState } from 'react'
import { describeError, isTauri } from '../api'
import { Landmark, RefreshCw } from 'lucide-react'
import SelectField from '../components/SelectField'
import { formatVTR } from '../hooks/useWallet'
import {
  getGovernanceParams,
  getGovernanceProposals,
  submitGovernanceProposal,
  submitGovernanceVote,
  submitPqcsGovernanceVote,
  type GovernanceParams,
  type GovernanceProposal,
} from '../hooks/useNode'

export default function GovernancePage() {
  const [params, setParams] = useState<GovernanceParams | null>(null)
  const [proposals, setProposals] = useState<GovernanceProposal[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const [passphrase, setPassphrase] = useState('')
  const [otpCode, setOtpCode] = useState('')
  const [paramName, setParamName] = useState('TargetBlockTime')
  const [newValue, setNewValue] = useState('60')
  const [votingBlocks, setVotingBlocks] = useState('2880')
  const [activationDelay, setActivationDelay] = useState('2016')
  const [actionError, setActionError] = useState<string | null>(null)
  const [actionMessage, setActionMessage] = useState<string | null>(null)
  const [coldProposalId, setColdProposalId] = useState('')
  const [coldChoice, setColdChoice] = useState<'yes' | 'no' | 'abstain'>('yes')
  const [spendingKeyPath, setSpendingKeyPath] = useState('')
  const [spendingKeyPassphrase, setSpendingKeyPassphrase] = useState('')
  const [coldPassphrase, setColdPassphrase] = useState('')
  const [coldOtp, setColdOtp] = useState('')
  const [coldBusy, setColdBusy] = useState(false)
  const [coldError, setColdError] = useState<string | null>(null)
  const [coldMessage, setColdMessage] = useState<string | null>(null)
  const [reloadNonce, setReloadNonce] = useState(0)
  const load = () => setReloadNonce(n => n + 1)

  useEffect(() => {
    let cancelled = false
    const run = async () => {
      setLoading(true)
      setError(null)
      try {
        const [p, pr] = await Promise.all([getGovernanceParams(), getGovernanceProposals()])
        if (!cancelled) {
          setParams(p)
          setProposals(pr.proposals)
        }
      } catch (e) {
        if (!cancelled) setError(describeError(e, 'Request failed'))
      } finally {
        if (!cancelled) setLoading(false)
      }
    }
    void run()
    return () => {
      cancelled = true
    }
  }, [reloadNonce])

  const handlePropose = async () => {
    setActionError(null)
    setActionMessage(null)
    try {
      const result = await submitGovernanceProposal({
        param: paramName,
        newValue: Number(newValue),
        votingBlocks: Number(votingBlocks),
        activationDelayBlocks: Number(activationDelay),
        passphrase,
        otpCode: otpCode || undefined,
      })
      setActionMessage(`Proposal ${result.proposalId} submitted; voting ends at ${result.votingEnd}.`)
      load()
    } catch (e) {
      setActionError(describeError(e, 'Request failed'))
    }
  }

  const handleVote = async (proposalId: string, choice: 'yes' | 'no' | 'abstain') => {
    setActionError(null)
    setActionMessage(null)
    try {
      await submitGovernanceVote({ proposalId, choice, passphrase, otpCode: otpCode || undefined })
      setActionMessage(`Vote recorded for ${proposalId}.`)
      load()
    } catch (e) {
      setActionError(describeError(e, 'Request failed'))
    }
  }

  const handleColdVote = async () => {
    setColdError(null)
    setColdMessage(null)
    setColdBusy(true)
    try {
      const result = await submitPqcsGovernanceVote({
        proposalId: coldProposalId,
        choice: coldChoice,
        passphrase: coldPassphrase,
        otpCode: coldOtp || undefined,
        spendingKeyPath,
        spendingKeyPassphrase,
      })
      setColdMessage(`Cold-stake vote recorded: ${result.txid}`)
      load()
    } catch (e) {
      setColdError(describeError(e, 'Request failed'))
    } finally {
      setColdBusy(false)
    }
  }

  return (
    <div className="p-6 space-y-6">
      <div className="flex items-center justify-between">
        <h1 className="text-2xl font-semibold flex items-center gap-2">
          <Landmark size={22} className="text-amber-400" /> Governance
        </h1>
        <button onClick={load} className="btn-secondary text-xs" aria-label="Refresh">
          <RefreshCw size={14} className={loading ? 'animate-spin' : ''} />
        </button>
      </div>

      {error && <div className="card border-red-500/40 text-red-300 text-sm">{error}</div>}

      <div className="card">
        <h2 className="font-semibold text-white text-sm mb-3">Consensus parameters</h2>
        {params ? (
          <div className="grid grid-cols-2 md:grid-cols-3 gap-3 text-sm">
            <Field label="Annual rate" value={`${(params.posAnnualRateBps / 100).toFixed(2)}%`} />
            <Field label="Target block time" value={`${params.targetBlockTime}s`} />
            <Field label="Min stake" value={formatVTR(params.minStakeAmount)} />
            <Field label="Min stake age" value={`${Math.round(params.minStakeAge / 3600)}h`} />
            <Field label="Max stake age" value={`${Math.round(params.maxStakeAge / 86400)}d`} />
            <Field label="Reward age cap" value={`${Math.round(params.rewardAgeCap / 86400)}d`} />
          </div>
        ) : (
          <p className="text-sm text-slate-400">Loading…</p>
        )}
      </div>

      <div className="card space-y-3">
        <h2 className="font-semibold text-white text-sm">Wallet approval</h2>
        <p className="text-xs text-slate-400">
          Proposals burn a 100 VTR deposit and votes lock the voting output until voting ends.
        </p>
        <div className="grid gap-2 md:grid-cols-2">
          <input
            aria-label="Wallet passphrase"
            type="password"
            className="input-field"
            placeholder="Wallet passphrase"
            value={passphrase}
            onChange={event => setPassphrase(event.target.value)}
          />
          <input
            aria-label="2FA code"
            type="text"
            className="input-field"
            placeholder="2FA code (if enabled)"
            maxLength={6}
            value={otpCode}
            onChange={event => setOtpCode(event.target.value.replace(/\D/g, ''))}
          />
        </div>
      </div>

      <div className="card space-y-3">
        <h2 className="font-semibold text-white text-sm">Cold-stake vote</h2>
        <p className="text-xs text-slate-400">
          Vote a P2PQCS contract with its cold spending-key file. The hot staking
          key cannot vote for the contract. The spending seed is decrypted only
          for this vote and is not stored.
        </p>
        {!isTauri() && (
          <p data-testid="cold-vote-web-warning" className="text-xs text-amber-400">
            PQ cold-stake voting requires the desktop app.
          </p>
        )}
        <div className="grid gap-2 md:grid-cols-2">
          <input
            aria-label="Cold proposal ID"
            className="input-field"
            placeholder="Proposal ID (16 hex characters)"
            value={coldProposalId}
            onChange={event => setColdProposalId(event.target.value)}
          />
          <SelectField
            aria-label="Cold vote choice"
            className="input-field"
            value={coldChoice}
            onChange={value => setColdChoice(value as 'yes' | 'no' | 'abstain')}
            options={[
              { value: 'yes', label: 'Yes' },
              { value: 'no', label: 'No' },
              { value: 'abstain', label: 'Abstain' },
            ]}
          />
          <input
            aria-label="Spending-key file"
            className="input-field"
            placeholder="/path/to/wallet.pq-spending-key"
            value={spendingKeyPath}
            onChange={event => setSpendingKeyPath(event.target.value)}
          />
          <input
            aria-label="File passphrase"
            type="password"
            className="input-field"
            placeholder="Spending-key file passphrase"
            value={spendingKeyPassphrase}
            onChange={event => setSpendingKeyPassphrase(event.target.value)}
          />
          <input
            aria-label="Cold wallet passphrase"
            type="password"
            className="input-field"
            placeholder="Wallet passphrase"
            value={coldPassphrase}
            onChange={event => setColdPassphrase(event.target.value)}
          />
          <input
            aria-label="Cold 2FA code"
            type="text"
            inputMode="numeric"
            className="input-field"
            placeholder="2FA code (if enabled)"
            maxLength={6}
            value={coldOtp}
            onChange={event => setColdOtp(event.target.value.replace(/\D/g, ''))}
          />
        </div>
        <button
          className="btn-primary text-sm"
          onClick={handleColdVote}
          disabled={
            !isTauri()
            || coldBusy
            || !coldProposalId
            || !spendingKeyPath
            || spendingKeyPassphrase.length < 8
            || !coldPassphrase
          }
        >
          {coldBusy ? 'Submitting…' : 'Submit cold-stake vote'}
        </button>
        {coldError && <p className="text-red-400 text-sm">{coldError}</p>}
        {coldMessage && <p className="text-emerald-400 text-sm">{coldMessage}</p>}
      </div>

      <div className="card space-y-3">
        <h2 className="font-semibold text-white text-sm">New proposal</h2>
        <div className="grid gap-2 md:grid-cols-4">
          <SelectField
            aria-label="Parameter to change"
            className="input-field"
            value={paramName}
            onChange={setParamName}
            options={[
              'TargetBlockTime',
              'PosAnnualRateBps',
              'RewardAgeCap',
              'MinStakeAge',
              'MaxStakeAge',
              'MinStakeAmount',
              'StateRentExpiryBlocks',
            ].map(value => ({ value, label: value }))}
          />
          <input
            aria-label="New parameter value" className="input-field" value={newValue} onChange={event => setNewValue(event.target.value)} placeholder="New value" />
          <input
            aria-label="Voting period in blocks" className="input-field" value={votingBlocks} onChange={event => setVotingBlocks(event.target.value)} placeholder="Voting blocks" />
          <input
            aria-label="Activation delay in blocks" className="input-field" value={activationDelay} onChange={event => setActivationDelay(event.target.value)} placeholder="Activation delay" />
        </div>
        <button className="btn-primary text-sm" onClick={handlePropose} disabled={!passphrase}>
          Submit proposal
        </button>
        {actionError && <p className="text-red-400 text-sm">{actionError}</p>}
        {actionMessage && <p className="text-emerald-400 text-sm">{actionMessage}</p>}
      </div>

      <div className="card">
        <h2 className="font-semibold text-white text-sm mb-3">Proposals</h2>
        {proposals.length === 0 ? (
          <p className="text-sm text-slate-400">No proposals.</p>
        ) : (
          <div className="space-y-2">
            {proposals.map(p => (
              <div key={p.id} className="border border-slate-700 rounded-lg p-3 text-sm">
                <div className="flex items-center justify-between">
                  <span className="font-medium">
                    {p.param} → {p.newValue}
                  </span>
                  <span
                    className={
                      p.decided ? (p.passed ? 'text-emerald-400' : 'text-red-400') : 'text-amber-400'
                    }
                  >
                    {p.decided ? (p.passed ? 'Passed' : 'Failed') : 'Open'}
                  </span>
                </div>
                <div className="text-xs text-slate-400 mt-1">
                  yes {formatVTR(p.yes)} · no {formatVTR(p.no)} · abstain {formatVTR(p.abstain)}
                </div>
                <div className="text-xs text-slate-400 mt-1">
                  created {p.createdHeight} · voting ends {p.votingEnd} · activates {p.activationHeight}
                </div>
                {!p.decided && (
                  <div className="flex gap-2 mt-2">
                    {(['yes', 'no', 'abstain'] as const).map(choice => (
                      <button
                        key={choice}
                        className="btn-secondary text-xs capitalize"
                        disabled={!passphrase}
                        onClick={() => handleVote(p.id, choice)}
                      >
                        {choice}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  )
}

function Field({ label, value }: { label: string; value: string }) {
  return (
    <div>
      <div className="text-xs text-slate-400">{label}</div>
      <div className="font-mono">{value}</div>
    </div>
  )
}
