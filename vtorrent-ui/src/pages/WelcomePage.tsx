import { useNavigate } from 'react-router-dom'
import { useState } from 'react'
import { Download, PlusCircle, Shield, ArrowRight, Lock } from 'lucide-react'
import { useWallet } from '../hooks/useWallet'
import { btcRecoveryKind, formatInvokeError, type BtcRecoveryKind } from '../api'
import { useNodeInfo } from '../hooks/useNode'
import { useNetwork, parseSeeds } from '../hooks/useNetwork'
import AppIcon from '../components/AppIcon'
import BtcRepairCard from '../components/BtcRepairCard'
import NetworkPicker from '../components/NetworkPicker'

export default function WelcomePage() {
  const navigate = useNavigate()
  const { unlock, startNode } = useWallet()
  const { network, setNetwork, seeds, setSeeds } = useNetwork()
  const { data: node } = useNodeInfo(8_000)
  const [passphrase, setPassphrase] = useState('')
  const [otpCode, setOtpCode] = useState('')
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState('')
  const [recoveryKind, setRecoveryKind] = useState<BtcRecoveryKind | null>(null)
  const [showUnlock, setShowUnlock] = useState(false)
  const [goal, setGoal] = useState<string | null>(null)

  const goals = [
    {
      id: 'recover',
      label: 'Recover old VTR',
      hint: 'Import a legacy wallet.dat or restore an encrypted backup.',
      cards: ['import', 'restore'],
      actions: [
        { label: 'Import legacy wallet', to: '/import' },
        { label: 'Restore backup', to: '/restore' },
      ],
    },
    {
      id: 'payments',
      cards: ['create', 'open'],
      label: 'Send or receive VTR',
      hint: 'Create a new wallet or open an existing one.',
      actions: [
        { label: 'Create wallet', to: '/create' },
        { label: 'Open wallet', unlock: true },
      ],
    },
    {
      id: 'stake',
      cards: ['create', 'open'],
      label: 'Stake VTR',
      hint: 'Create or open a wallet, then start staking from the Staking page.',
      actions: [
        { label: 'Create wallet', to: '/create' },
        { label: 'Open wallet', unlock: true },
      ],
    },
    {
      id: 'trade',
      cards: ['create', 'open'],
      label: 'Trade for BTC',
      hint: 'Create or open a wallet, then open P2P Trade.',
      actions: [
        { label: 'Create wallet', to: '/create' },
        { label: 'Open wallet', unlock: true },
      ],
    },
    {
      id: 'seed',
      cards: ['create', 'open'],
      label: 'Seed torrents',
      hint: 'Create or open a wallet, then add a torrent.',
      actions: [
        { label: 'Create wallet', to: '/create' },
        { label: 'Open wallet', unlock: true },
      ],
    },
  ]
  const selectedGoal = goals.find(item => item.id === goal)
  // Highlight the cards the selected goal leads to, so the chips visibly map
  // to the actions below instead of being decorative.
  const goalCardRing = (card: string) =>
    selectedGoal?.cards?.includes(card)
      ? ' ring-2 ring-vtorrent-400/70 border-vtorrent-400/60'
      : ''

  const handleUnlock = async (e: React.FormEvent) => {
    e.preventDefault()
    setLoading(true)
    setError('')
    setRecoveryKind(null)
    try {
      await unlock(passphrase, otpCode || undefined, { network, seeds: parseSeeds(seeds) })
      navigate('/dashboard')
    } catch (err) {
      setRecoveryKind(btcRecoveryKind(err))
      setError(formatInvokeError(err, 'Incorrect passphrase or OTP code'))
    } finally {
      setLoading(false)
    }
  }

  const handleRepaired = () => {
    setError('')
    setRecoveryKind(null)
    void (async () => {
      try {
        await startNode({ network, seeds: parseSeeds(seeds) })
        navigate('/dashboard')
      } catch (err) {
        setRecoveryKind(btcRecoveryKind(err))
        setError(formatInvokeError(err, 'The node still could not start after repair'))
      }
    })()
  }

  const recoveryDescription =
    recoveryKind === 'assisted_recovery'
      ? 'The BTC state conflicts with an existing recovery record. Authorize the repair to get the authoritative conflict result; preserve all wallet files.'
      : recoveryKind === 'missing_state'
        ? 'The BTC state is missing. If this wallet has no prior BTC history, authorize a fresh repair before starting the node.'
        : 'A BTC repair is pending or incomplete. Authorize it to resume; if it reports a conflict, preserve the files and use assisted recovery.'

  return (
    <div className="min-h-screen gradient-bg flex flex-col p-6">
      <div className="flex-1 flex flex-col items-center justify-center overflow-y-auto">
      {/* Header */}
      <div className="text-center mb-7 relative">
        <div
          aria-hidden
          className="absolute left-1/2 top-8 -translate-x-1/2 -translate-y-1/2 w-72 h-72 rounded-full bg-vtorrent-500/10 blur-3xl pointer-events-none"
        />
        <div className="mb-5 flex justify-center relative">
          <AppIcon size={80} />
        </div>
        <h1 className="text-4xl font-bold text-transparent bg-clip-text bg-gradient-to-r from-white via-white to-vtorrent-300 mb-3">
          vTorrent 2.0
        </h1>
        <p className="text-gray-400 text-sm max-w-xs mx-auto">
          The decentralized torrent economy. Earn VTR for seeding. Trade peer-to-peer. No exchanges needed.
        </p>
        {node && (
          <div className="mt-4 inline-flex items-center gap-2 px-3 py-1.5 rounded-full border border-vtorrent-900/50 bg-navy-900/60">
            <span className={`w-1.5 h-1.5 rounded-full ${node.connections > 0 ? 'bg-emerald-400 animate-pulse-slow' : 'bg-gray-600'}`} />
            <span className="text-xs font-mono text-gray-300">
              Block {node.blockHeight.toLocaleString()} · {node.connections} peer{node.connections !== 1 ? 's' : ''}
            </span>
            <span className="text-xs text-gray-400">
              {node.connections === 0
                ? node.blockHeight === 0
                  ? 'node starting'
                  : 'connecting'
                : node.syncing
                  ? `syncing ${node.syncPercent.toFixed(0)}%`
                  : 'synced'}
            </span>
          </div>
        )}
      </div>

      {!showUnlock ? (
        /* Action cards */
        <div className="w-full max-w-md space-y-3">
          <div>
            <p className="text-xs text-gray-400 mb-2" id="goal-prompt">What do you want to do first?</p>
            <div className="flex flex-wrap gap-2" role="group" aria-labelledby="goal-prompt">
              {goals.map(item => (
                <button
                  key={item.id}
                  type="button"
                  aria-pressed={goal === item.id}
                  aria-label={`Goal: ${item.label}`}
                  onClick={() => setGoal(item.id)}
                  className={`px-3 py-1.5 rounded-full text-xs font-medium border transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-vtorrent-400 ${
                    goal === item.id
                      ? 'bg-vtorrent-500/15 text-vtorrent-300 border-vtorrent-500/40'
                      : 'bg-navy-900/40 text-gray-400 border-navy-700/60 hover:text-gray-200'
                  }`}
                >
                  {item.label}
                </button>
              ))}
            </div>
            {selectedGoal && (
              <div className="mt-3 rounded-xl border border-vtorrent-900/40 bg-navy-900/50 p-3">
                <p className="text-xs text-gray-400">{selectedGoal.hint}</p>
                <div className="flex flex-wrap gap-2 mt-2">
                  {selectedGoal.actions.map(action => (
                    <button
                      key={action.label}
                      type="button"
                      onClick={() => {
                        if ('unlock' in action && action.unlock) setShowUnlock(true)
                        else if ('to' in action && action.to) navigate(action.to)
                      }}
                      className="btn-secondary text-xs"
                    >
                      {action.label}
                    </button>
                  ))}
                </div>
              </div>
            )}
          </div>

          <NetworkPicker network={network} onChange={setNetwork} seeds={seeds} onSeedsChange={setSeeds} />
          {/* Create new wallet */}
          <button
            id="card-create"
            onClick={() => navigate('/create')}
            className={`w-full card hover:border-vtorrent-700/60 transition-all duration-200 text-left group focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-vtorrent-400 focus-visible:ring-offset-2 focus-visible:ring-offset-navy-950${goalCardRing('create')}`}
          >
            <div className="flex items-center gap-4">
              <div className="w-10 h-10 rounded-lg bg-vtorrent-500/10 border border-vtorrent-500/20 flex items-center justify-center flex-shrink-0">
                <PlusCircle size={18} className="text-vtorrent-400" />
              </div>
              <div className="flex-1">
                <p className="font-semibold text-white text-sm">Create New Wallet</p>
                <p className="text-gray-400 text-xs mt-0.5">Start fresh with a new VTR wallet</p>
              </div>
              <ArrowRight size={16} className="text-gray-400 group-hover:text-vtorrent-400 transition-colors" />
            </div>
          </button>

          {/* Open existing wallet */}
          <button
            id="card-open"
            onClick={() => setShowUnlock(true)}
            className={`w-full group flex items-center gap-4 p-4 rounded-xl bg-navy-900/40 border border-vtorrent-500/50 hover:border-vtorrent-400 hover:bg-navy-900/60 transition-all duration-150 text-left shadow-[0_0_28px_-10px_rgb(var(--vt-500)/0.5)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-vtorrent-400 focus-visible:ring-offset-2 focus-visible:ring-offset-navy-950${goalCardRing('open')}`}
          >
            <div className="flex items-center gap-4">
              <div className="w-10 h-10 rounded-lg bg-vtorrent-500/15 border border-vtorrent-500/30 flex items-center justify-center flex-shrink-0">
                <Lock size={18} className="text-vtorrent-400" />
              </div>
              <div className="flex-1">
                <p className="font-semibold text-white text-sm">Open Wallet</p>
                <p className="text-gray-400 text-xs mt-0.5">Unlock your existing vTorrent 2.0 wallet</p>
              </div>
              <ArrowRight size={16} className="text-gray-400 group-hover:text-vtorrent-400 transition-colors" />
            </div>
          </button>

{/* Import legacy wallet */}
          <button
            id="card-import"
            onClick={() => navigate('/import')}
            className={`w-full card hover:border-vtorrent-700/60 transition-all duration-200 text-left group focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-vtorrent-400 focus-visible:ring-offset-2 focus-visible:ring-offset-navy-950${goalCardRing('import')}`}
          >
            <div className="flex items-center gap-4">
              <div className="w-10 h-10 rounded-lg bg-vtorrent-500/10 border border-vtorrent-500/20 flex items-center justify-center flex-shrink-0">
                <Download size={18} className="text-vtorrent-400" />
              </div>
              <div className="flex-1">
                <p className="font-semibold text-white text-sm">Import Legacy Wallet</p>
                <p className="text-gray-400 text-xs mt-0.5">Claim your old VTR from a wallet.dat file</p>
              </div>
              <ArrowRight size={16} className="text-gray-400 group-hover:text-vtorrent-400 transition-colors" />
            </div>
          </button>

{/* Restore from backup */}
          <button
            id="card-restore"
            onClick={() => navigate('/restore')}
            className={`w-full card hover:border-vtorrent-700/60 transition-all duration-200 text-left group focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-vtorrent-400 focus-visible:ring-offset-2 focus-visible:ring-offset-navy-950${goalCardRing('restore')}`}
          >
            <div className="flex items-center gap-4">
              <div className="w-10 h-10 rounded-lg bg-vtorrent-500/10 border border-vtorrent-500/20 flex items-center justify-center flex-shrink-0">
                <Shield size={18} className="text-vtorrent-400" />
              </div>
              <div className="flex-1">
                <p className="font-semibold text-white text-sm">Restore from Backup</p>
                <p className="text-gray-400 text-xs mt-0.5">Restore your encrypted wallet file</p>
              </div>
              <ArrowRight size={16} className="text-gray-400 group-hover:text-vtorrent-400 transition-colors" />
            </div>
          </button>

        </div>
      ) : (
        /* Unlock form */
        <div className="w-full max-w-sm">
          <div className="card">
            <h2 className="text-lg font-semibold text-white mb-5 flex items-center gap-2">
              <Lock size={18} className="text-vtorrent-400" />
              Unlock Wallet
            </h2>

            <form onSubmit={handleUnlock} className="space-y-4">
              <div>
                <label className="label" htmlFor="unlock-passphrase">Passphrase</label>
                <input
                  id="unlock-passphrase"
                  type="password"
                  className={`input-field${error ? ' input-invalid' : ''}`}
                  placeholder="Enter your wallet passphrase"
                  value={passphrase}
                  onChange={e => setPassphrase(e.target.value)}
                  autoFocus
                  required
                />
              </div>

              <div>
                <label className="label" htmlFor="unlock-otp">
                  2FA Code
                  <span className="text-gray-400 font-normal ml-1">(if enabled)</span>
                </label>
                <input
                  id="unlock-otp"
                  type="text"
                  className="input-field font-mono tracking-widest"
                  placeholder="000000"
                  maxLength={6}
                  value={otpCode}
                  onChange={e => setOtpCode(e.target.value.replace(/\D/g, ''))}
                />
              </div>

              {error && (
                <p className="text-red-400 text-sm bg-red-900/20 border border-red-800/40 rounded-lg px-3 py-2">
                  {error}
                </p>
              )}

              <div className="flex gap-3 pt-1">
                <button
                  type="button"
                  onClick={() => setShowUnlock(false)}
                  className="btn-secondary flex-1"
                >
                  Back
                </button>
                <button
                  type="submit"
                  disabled={loading || !passphrase}
                  className="btn-primary flex-1"
                >
                  {loading ? 'Unlocking...' : 'Unlock'}
                </button>
              </div>
            </form>
          </div>

          {recoveryKind && (
            <div className="mt-4">
              <BtcRepairCard
                title="Repair BTC state"
                description={recoveryDescription}
                onRepaired={handleRepaired}
              />
            </div>
          )}
        </div>
      )}
      </div>

      {/* Footer: in normal flow so it can never overlap the cards. */}
      <footer className="relative mt-6 flex flex-col items-center gap-3 text-xs text-gray-400 select-none">
        <div className="grid grid-cols-3 gap-6 text-center">
          {[
            { icon: Shield, label: 'Built-in 2FA' },
            { icon: Download, label: 'Earn by Seeding' },
            { icon: ArrowRight, label: 'P2P Trading' },
          ].map(({ icon: Icon, label }) => (
            <div key={label} className="flex flex-col items-center gap-1.5">
              <Icon size={14} className="text-vtorrent-500" />
              <span className="text-gray-400">{label}</span>
            </div>
          ))}
        </div>
        <span className="font-mono text-gray-400">v2.0.0</span>
      </footer>
    </div>
  )
}
