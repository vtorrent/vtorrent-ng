import { useEffect, useState } from 'react'
import {
  AlertCircle,
  CheckCircle,
  Copy,
  Cpu,
  RefreshCw,
  RotateCcw,
  Settings,
  ShieldAlert,
} from 'lucide-react'
import { formatInvokeError, isTauri } from '../api'
import BtcRepairCard from '../components/BtcRepairCard'
import NameServicePanel from '../components/NameServicePanel'
import {
  useWallet,
  type WalletHdStatus,
  type WalletWatchOnlyXpub,
} from '../hooks/useWallet'
import { useNetwork, parseSeeds } from '../hooks/useNetwork'
import {
  getDiagnostics,
  restartApp,
  setBtcPeer,
  useAppInfo,
  useNodeInfo,
} from '../hooks/useNode'

function uptime(seconds: number): string {
  if (seconds < 60) return `${seconds}s`
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`
  return `${Math.floor(seconds / 86400)}d`
}

export default function SettingsPage() {
  const { data: node, error: nodeError } = useNodeInfo(8_000)
  const { data: appInfo, loading: appLoading, error: appError, refresh: refreshAppInfo } = useAppInfo(15_000)
  const [peerDraft, setPeerDraft] = useState<string | null>(null)
  const [savingPeer, setSavingPeer] = useState(false)
  const [peerMessage, setPeerMessage] = useState('')
  const [peerError, setPeerError] = useState('')
  const [diagnostics, setDiagnostics] = useState('')
  const [diagBusy, setDiagBusy] = useState(false)
  const [diagError, setDiagError] = useState('')
  const [copied, setCopied] = useState<string | null>(null)
  const {
    keys,
    addWatchOnlyAddress,
    removeWatchOnlyAddress,
    getHdStatus,
    exportHdXpub,
    enableHdWallet,
    restoreHdWallet,
    generateHdAddress,
    scanHdWallet,
    getWatchOnlyXpubs,
    addWatchOnlyXpub,
    removeWatchOnlyXpub,
    scanWatchOnlyXpub,
    generateWatchOnlyXpubAddress,
    stopNode,
    startNode,
  } = useWallet()
  const { network, seeds } = useNetwork()
  const [watchAddress, setWatchAddress] = useState('')
  const [watchLabel, setWatchLabel] = useState('')
  const [watchBusy, setWatchBusy] = useState(false)
  const [watchError, setWatchError] = useState('')
  const [watchMessage, setWatchMessage] = useState('')
  const [hdStatus, setHdStatus] = useState<WalletHdStatus | null>(null)
  const [hdBusy, setHdBusy] = useState(false)
  const [hdError, setHdError] = useState('')
  const [hdMessage, setHdMessage] = useState('')
  const [hdPhrase, setHdPhrase] = useState('')
  const [restorePhrase, setRestorePhrase] = useState('')
  const [hdXpub, setHdXpub] = useState('')
  const [xpubAccounts, setXpubAccounts] = useState<WalletWatchOnlyXpub[]>([])
  const [xpubInput, setXpubInput] = useState('')
  const [xpubLabel, setXpubLabel] = useState('')
  const [xpubBusy, setXpubBusy] = useState(false)
  const [xpubError, setXpubError] = useState('')
  const [xpubMessage, setXpubMessage] = useState('')
  const watched = keys.filter(key => key.watchOnly)

  useEffect(() => {
    let cancelled = false
    getHdStatus()
      .then(status => {
        if (!cancelled) setHdStatus(status)
      })
      .catch(() => {
        /* Status is shown only when available; wallet may still be locked. */
      })
    return () => {
      cancelled = true
    }
  }, [getHdStatus])

  useEffect(() => {
    let cancelled = false
    getWatchOnlyXpubs()
      .then(accounts => {
        if (!cancelled) setXpubAccounts(accounts)
      })
      .catch(() => {
        /* Watch-only xpub accounts are optional until the wallet is unlocked. */
      })
    return () => {
      cancelled = true
    }
  }, [getWatchOnlyXpubs])

  const addWatch = async () => {
    if (!watchAddress.trim()) return
    setWatchBusy(true)
    setWatchError('')
    setWatchMessage('')
    try {
      await addWatchOnlyAddress(watchAddress.trim(), watchLabel.trim() || undefined)
      setWatchAddress('')
      setWatchLabel('')
      setWatchMessage('Watch-only address added.')
    } catch (error) {
      setWatchError(formatInvokeError(error, 'Could not add the watch-only address'))
    } finally {
      setWatchBusy(false)
    }
  }

  const removeWatch = async (address: string) => {
    setWatchError('')
    setWatchMessage('')
    try {
      await removeWatchOnlyAddress(address)
      setWatchMessage('Watch-only address removed.')
    } catch (error) {
      setWatchError(formatInvokeError(error, 'Could not remove the watch-only address'))
    }
  }

  const refreshXpubs = async () => {
    try {
      setXpubAccounts(await getWatchOnlyXpubs())
    } catch {
      /* Keep the last visible list if refresh fails. */
    }
  }

  const addXpub = async () => {
    const xpub = xpubInput.trim()
    if (!xpub) return
    setXpubBusy(true)
    setXpubError('')
    setXpubMessage('')
    let added = false
    try {
      await addWatchOnlyXpub(xpub, xpubLabel.trim() || undefined)
      added = true
      setXpubInput('')
      setXpubLabel('')
      await refreshXpubs()
    } catch (error) {
      setXpubError(formatInvokeError(error, 'Could not add the watch-only xpub'))
    }
    if (added) {
      try {
        const result = await scanWatchOnlyXpub(xpub)
        await refreshXpubs()
        setXpubMessage(
          `Watch-only xpub added. Scan found ${result.receiveUsed.length} receive and ${result.changeUsed.length} change address(es); next receive index ${result.receiveNext}, change index ${result.changeNext}.`
        )
      } catch (error) {
        setXpubError(
          formatInvokeError(error, 'Watch-only xpub added, but the scan failed')
        )
      }
    }
    setXpubBusy(false)
  }

  const removeXpub = async (xpub: string) => {
    setXpubBusy(true)
    setXpubError('')
    setXpubMessage('')
    try {
      await removeWatchOnlyXpub(xpub)
      await refreshXpubs()
      setXpubMessage('Watch-only xpub removed.')
    } catch (error) {
      setXpubError(formatInvokeError(error, 'Could not remove the watch-only xpub'))
    } finally {
      setXpubBusy(false)
    }
  }

  const scanXpub = async (xpub: string) => {
    setXpubBusy(true)
    setXpubError('')
    setXpubMessage('')
    try {
      const result = await scanWatchOnlyXpub(xpub)
      await refreshXpubs()
      setXpubMessage(
        `Watch-only scan found ${result.receiveUsed.length} receive and ${result.changeUsed.length} change address(es); next receive index ${result.receiveNext}, change index ${result.changeNext}.`
      )
    } catch (error) {
      setXpubError(formatInvokeError(error, 'Could not scan the watch-only xpub'))
    } finally {
      setXpubBusy(false)
    }
  }

  const generateXpubAddress = async (xpub: string, change: boolean) => {
    setXpubBusy(true)
    setXpubError('')
    setXpubMessage('')
    try {
      const address = await generateWatchOnlyXpubAddress(xpub, change)
      await refreshXpubs()
      setXpubMessage(
        `Generated watched ${change ? 'change' : 'receive'} address ${address}.`
      )
    } catch (error) {
      setXpubError(
        formatInvokeError(error, 'Could not generate a watched address')
      )
    } finally {
      setXpubBusy(false)
    }
  }

  const exportXpub = async () => {
    setHdBusy(true)
    setHdError('')
    try {
      setHdXpub(await exportHdXpub())
    } catch (error) {
      setHdError(formatInvokeError(error, 'Could not export the account xpub'))
    } finally {
      setHdBusy(false)
    }
  }

  const scanHd = async () => {
    setHdBusy(true)
    setHdError('')
    setHdMessage('')
    try {
      const result = await scanHdWallet()
      setHdStatus({
        enabled: true,
        receiveNext: result.receiveNext,
        changeNext: result.changeNext,
      })
      setHdMessage(
        `HD scan found ${result.receiveUsed.length} receive and ${result.changeUsed.length} change address(es); next receive index ${result.receiveNext}, change index ${result.changeNext}.`
      )
    } catch (error) {
      setHdError(formatInvokeError(error, 'Could not scan HD addresses'))
    } finally {
      setHdBusy(false)
    }
  }

  const nodeOptions = () => {
    const options: { network: string; seeds: string[]; btcPeer?: string } = {
      network,
      seeds: parseSeeds(seeds),
    }
    if (appInfo?.btcPeer) options.btcPeer = appInfo.btcPeer
    return options
  }

  const enableHd = async () => {
    setHdBusy(true)
    setHdError('')
    setHdMessage('')
    setHdPhrase('')
    setHdXpub('')
    let stopped = false
    let enabled = false
    try {
      await stopNode()
      stopped = true
      const result = await enableHdWallet()
      enabled = true
      setHdPhrase(result.mnemonic)
      setHdMessage(
        `HD wallet enabled. Back up the recovery phrase shown below and verify your first receive address: ${result.address}`
      )
    } catch (error) {
      setHdError(formatInvokeError(error, 'Could not enable HD wallet'))
    } finally {
      if (stopped) {
        try {
          await startNode(nodeOptions())
        } catch (error) {
          const message = formatInvokeError(error, 'Could not restart the node')
          setHdError(previous => (previous ? `${previous}; ${message}` : message))
        }
      }
    }
    if (enabled) {
      try {
        setHdStatus(await getHdStatus())
      } catch {
        /* The backup phrase is already displayed; status can refresh later. */
      }
    }
    setHdBusy(false)
  }

  const restoreHd = async () => {
    const phrase = restorePhrase.trim()
    if (!phrase) return
    setHdBusy(true)
    setHdError('')
    setHdMessage('')
    setHdPhrase('')
    setHdXpub('')
    let stopped = false
    let restored = false
    let restartFailed = false
    try {
      await stopNode()
      stopped = true
      const status = await restoreHdWallet(phrase)
      restored = true
      setRestorePhrase('')
      setHdStatus(status)
    } catch (error) {
      setHdError(formatInvokeError(error, 'Could not restore HD wallet'))
    } finally {
      if (stopped) {
        try {
          await startNode(nodeOptions())
        } catch (error) {
          restartFailed = true
          const message = formatInvokeError(error, 'Could not restart the node')
          setHdError(previous => (previous ? `${previous}; ${message}` : message))
        }
      }
    }
    if (restored && !restartFailed) {
      try {
        const result = await scanHdWallet()
        setHdStatus({
          enabled: true,
          receiveNext: result.receiveNext,
          changeNext: result.changeNext,
        })
        setHdMessage(
          `HD wallet restored. Scan found ${result.receiveUsed.length} receive and ${result.changeUsed.length} change address(es); next receive index ${result.receiveNext}, change index ${result.changeNext}.`
        )
      } catch (error) {
        setHdError(
          previous =>
            previous
              ? `${previous}; ${formatInvokeError(error, 'Could not scan HD addresses')}`
              : formatInvokeError(error, 'Could not scan HD addresses')
        )
      }
    }
    setHdBusy(false)
  }

  const generateHd = async (change: boolean) => {
    setHdBusy(true)
    setHdError('')
    setHdMessage('')
    try {
      const address = await generateHdAddress(change)
      setHdStatus(await getHdStatus())
      setHdMessage(
        `Generated ${change ? 'change' : 'receive'} address ${address}.`
      )
    } catch (error) {
      setHdError(formatInvokeError(error, 'Could not generate an HD address'))
    } finally {
      setHdBusy(false)
    }
  }

  const peerValue = peerDraft ?? appInfo?.btcPeer ?? ''

  const copy = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text)
      setCopied(label)
      window.setTimeout(() => setCopied(null), 1500)
    } catch {
      /* clipboard unavailable */
    }
  }

  const savePeer = async () => {
    setSavingPeer(true)
    setPeerError('')
    setPeerMessage('')
    try {
      await setBtcPeer(peerValue.trim() || null)
      setPeerMessage('BTC peer saved. The next sync cycle uses it.')
      setPeerDraft(null)
      refreshAppInfo()
    } catch (error) {
      setPeerError(formatInvokeError(error, 'Could not save the BTC peer'))
    } finally {
      setSavingPeer(false)
    }
  }

  const previewDiagnostics = async () => {
    setDiagBusy(true)
    setDiagError('')
    setDiagnostics('')
    try {
      setDiagnostics(await getDiagnostics())
    } catch (error) {
      setDiagError(formatInvokeError(error, 'Could not build diagnostics'))
    } finally {
      setDiagBusy(false)
    }
  }

  const handleRestart = async () => {
    if (!window.confirm('Restart the app? The node will stop and reconnect.')) return
    try {
      await restartApp()
    } catch (error) {
      setPeerError(formatInvokeError(error, 'Could not restart the app'))
    }
  }

  return (
    <div className="p-6 max-w-3xl mx-auto space-y-6">
      <div className="flex items-center justify-between">
        <div>
          <h1 className="text-xl font-semibold text-white flex items-center gap-2">
            <Settings size={20} className="text-vtorrent-400" />
            Settings
          </h1>
          <p className="text-sm text-gray-400 mt-0.5">
            Node information, BTC peer, diagnostics, and restart controls.
          </p>
        </div>
        <button
          onClick={refreshAppInfo}
          disabled={appLoading}
          className="p-2 rounded-lg text-gray-400 hover:text-gray-200 hover:bg-navy-800/60 transition-all"
          title="Refresh settings"
          aria-label="Refresh settings"
        >
          <RefreshCw size={16} className={appLoading ? 'animate-spin' : ''} />
        </button>
      </div>

      {!isTauri() && (
        <div className="card text-sm text-gray-400">
          These settings are available in the desktop app. The browser preview can
          still show node information.
        </div>
      )}

      {appError && isTauri() && (
        <div className="flex items-center gap-2 card text-xs text-red-400">
          <AlertCircle size={14} /> {appError}
        </div>
      )}

      <div className="card space-y-4">
        <h2 className="text-sm font-medium text-gray-300 flex items-center gap-2">
          <Cpu size={15} className="text-vtorrent-400" /> Node
        </h2>
        <div className="grid grid-cols-2 gap-x-8 gap-y-3 text-sm">
          <Row label="Network" value={node?.network ?? appInfo?.network ?? '—'} />
          <Row label="Version" value={node?.version ?? appInfo?.version ?? '—'} />
          <Row label="Block height" value={node ? node.blockHeight.toLocaleString() : '—'} />
          <Row label="Peers" value={node ? String(node.connections) : '—'} />
          <Row
            label="Sync"
            value={node ? (node.syncing ? `${node.syncPercent.toFixed(0)}%` : 'Synced') : '—'}
          />
          <Row label="Mempool" value={node ? String(node.mempoolSize) : '—'} />
          <Row label="Uptime" value={node ? uptime(node.uptimeSecs) : '—'} />
          <Row label="Wallet" value={appInfo?.walletAddress ?? '—'} mono />
        </div>
        <div className="space-y-2 text-xs">
          <PathRow
            label="App data directory"
            value={appInfo?.appDataDir ?? null}
            copied={copied === 'app'}
            onCopy={() => appInfo?.appDataDir && copy(appInfo.appDataDir, 'app')}
          />
          <PathRow
            label="Node data directory"
            value={appInfo?.nodeDataDir ?? null}
            copied={copied === 'node'}
            onCopy={() => appInfo?.nodeDataDir && copy(appInfo.nodeDataDir, 'node')}
          />
        </div>
        {nodeError && <p className="text-xs text-red-400">{nodeError}</p>}
      </div>

      <div className="card space-y-4">
        <h2 className="text-sm font-medium text-gray-300">Bitcoin SPV</h2>
        <div className="grid grid-cols-2 gap-x-8 gap-y-3 text-sm">
          <Row label="Network" value={appInfo?.btcNetwork ?? '—'} />
          <Row label="Peer" value={appInfo?.btcPeer ?? 'DNS seeds'} mono />
        </div>
        <div>
          <label className="label" htmlFor="btc-peer">BTC peer (host:port)</label>
          <div className="flex gap-2">
            <input
              id="btc-peer"
              className="input-field font-mono"
              value={peerValue}
              onChange={event => setPeerDraft(event.target.value)}
              placeholder="127.0.0.1:18448"
              disabled={!isTauri() || savingPeer}
            />
            <button
              onClick={savePeer}
              disabled={!isTauri() || savingPeer}
              className="btn-secondary text-xs"
            >
              {savingPeer ? 'Saving…' : 'Save'}
            </button>
          </div>
          <p className="text-xs text-gray-400 mt-1">
            Leave empty to use DNS seeds on mainnet. Testnet and regtest require a peer.
          </p>
          {peerMessage && <p className="text-xs text-emerald-400 mt-1">{peerMessage}</p>}
          {peerError && <p className="text-xs text-red-400 mt-1">{peerError}</p>}
        </div>
      </div>

      <div className="card space-y-4">
        <div className="flex items-center justify-between gap-3">
          <h2 className="text-sm font-medium text-gray-300">Diagnostics</h2>
          <button
            onClick={previewDiagnostics}
            disabled={!isTauri() || diagBusy}
            className="btn-secondary text-xs"
          >
            {diagBusy ? 'Building…' : 'Preview diagnostics'}
          </button>
        </div>
        <p className="text-xs text-gray-400">
          The preview redacts the wallet address and home directory. It never includes
          keys, passphrases, or swap secrets.
        </p>
        {diagError && <p className="text-xs text-red-400">{diagError}</p>}
        {diagnostics && (
          <div className="space-y-2">
            <pre className="text-[11px] text-gray-400 bg-navy-950/60 border border-navy-800 rounded-lg p-3 overflow-x-auto">
              {diagnostics}
            </pre>
            <button
              onClick={() => copy(diagnostics, 'diagnostics')}
              className="btn-secondary text-xs flex items-center gap-1.5"
            >
              {copied === 'diagnostics' ? <CheckCircle size={13} /> : <Copy size={13} />}
              {copied === 'diagnostics' ? 'Copied' : 'Copy diagnostics'}
            </button>
          </div>
        )}
      </div>

      {isTauri() && (
        <div className="card space-y-4">
          <h2 className="text-sm font-medium text-gray-300">Watch-only addresses</h2>
          <p className="text-xs text-gray-400">
            Watched addresses are encrypted in the wallet as public entries. They are never
            spendable and are shown separately from the spendable balance.
          </p>
          <div className="flex flex-wrap gap-2">
            <input
              aria-label="Watch-only address"
              className="input-field font-mono text-xs flex-1 min-w-[16rem]"
              placeholder="V… address"
              value={watchAddress}
              onChange={event => setWatchAddress(event.target.value)}
              disabled={watchBusy}
            />
            <input
              aria-label="Watch-only label"
              className="input-field text-xs w-40"
              placeholder="Label (optional)"
              value={watchLabel}
              onChange={event => setWatchLabel(event.target.value)}
              disabled={watchBusy}
            />
            <button
              type="button"
              className="btn-secondary text-xs"
              onClick={() => void addWatch()}
              disabled={watchBusy || !watchAddress.trim()}
            >
              {watchBusy ? 'Adding…' : 'Add watch-only'}
            </button>
          </div>
          {watchError && <p className="text-xs text-red-400">{watchError}</p>}
          {watchMessage && <p className="text-xs text-emerald-400">{watchMessage}</p>}
          {watched.length > 0 && (
            <div className="space-y-2">
              {watched.map(key => (
                <div
                  key={key.address}
                  className="flex items-center justify-between gap-3 rounded-lg border border-navy-700/40 bg-navy-800/40 p-2.5"
                >
                  <div className="min-w-0">
                    <p className="text-xs text-gray-300">{key.label ?? 'Watch-only'}</p>
                    <p className="font-mono text-xs text-sky-300 break-all">{key.address}</p>
                  </div>
                  <button
                    type="button"
                    className="btn-secondary text-xs"
                    onClick={() => void removeWatch(key.address)}
                  >
                    Remove
                  </button>
                </div>
              ))}
            </div>
          )}
          <div className="border-t border-navy-800 pt-3 space-y-3">
            <div>
              <p className="text-xs text-gray-300">Watch-only account (xpub)</p>
              <p className="text-[11px] text-gray-400">
                Import an account-level xpub at m/44'/198'/0'. Derivation is public-only
                and can never sign or spend.
              </p>
            </div>
            <div className="flex flex-wrap gap-2">
              <input
                aria-label="Watch-only xpub"
                className="input-field font-mono text-xs flex-1 min-w-[16rem]"
                placeholder="xpub…"
                value={xpubInput}
                onChange={event => setXpubInput(event.target.value)}
                disabled={xpubBusy}
              />
              <input
                aria-label="Watch-only xpub label"
                className="input-field text-xs w-40"
                placeholder="Label (optional)"
                value={xpubLabel}
                onChange={event => setXpubLabel(event.target.value)}
                disabled={xpubBusy}
              />
              <button
                type="button"
                className="btn-secondary text-xs"
                onClick={() => void addXpub()}
                disabled={xpubBusy || !xpubInput.trim()}
              >
                {xpubBusy ? 'Working…' : 'Add xpub'}
              </button>
            </div>
            {xpubError && <p className="text-xs text-red-400">{xpubError}</p>}
            {xpubMessage && <p className="text-xs text-emerald-400">{xpubMessage}</p>}
            {xpubAccounts.length > 0 && (
              <div className="space-y-2">
                {xpubAccounts.map(account => (
                  <div
                    key={account.xpub}
                    className="rounded-lg border border-navy-700/40 bg-navy-800/40 p-2.5 space-y-2"
                  >
                    <div className="flex items-start justify-between gap-3">
                      <div className="min-w-0">
                        <p className="text-xs text-gray-300">
                          {account.label ?? 'Watch-only account'}
                        </p>
                        <p className="font-mono text-[11px] text-sky-300 break-all">
                          {account.xpub}
                        </p>
                        <p className="text-[11px] text-gray-400">
                          Next receive index {account.receiveNext}, change index{' '}
                          {account.changeNext}.
                        </p>
                      </div>
                      <button
                        type="button"
                        className="btn-secondary text-xs"
                        onClick={() => void removeXpub(account.xpub)}
                        disabled={xpubBusy}
                      >
                        Remove xpub
                      </button>
                    </div>
                    <div className="flex flex-wrap gap-2">
                      <button
                        type="button"
                        className="btn-secondary text-xs"
                        onClick={() => void scanXpub(account.xpub)}
                        disabled={xpubBusy}
                      >
                        Scan xpub
                      </button>
                      <button
                        type="button"
                        className="btn-secondary text-xs"
                        onClick={() => void generateXpubAddress(account.xpub, false)}
                        disabled={xpubBusy}
                      >
                        New watched receive
                      </button>
                      <button
                        type="button"
                        className="btn-secondary text-xs"
                        onClick={() => void generateXpubAddress(account.xpub, true)}
                        disabled={xpubBusy}
                      >
                        New watched change
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      )}

      {isTauri() && (
        <div className="card space-y-4">
          <h2 className="text-sm font-medium text-gray-300">HD wallet</h2>
          <p className="text-xs text-gray-400">
            HD accounts derive VTR receive and change addresses at
            {" m/44'/198'/0'/{0,1}/i "}with a 20-address gap limit. Enabling or restoring
            HD changes the BTC wallet seed, so the node is stopped and restarted, and
            wallets with existing BTC history are refused.
          </p>
          {hdStatus?.enabled ? (
            <div className="space-y-3">
              <p className="text-xs text-gray-300">
                HD account enabled. Next receive index {hdStatus.receiveNext}, change
                index {hdStatus.changeNext}.
              </p>
              <div className="flex flex-wrap gap-2">
                <button
                  type="button"
                  className="btn-secondary text-xs"
                  onClick={() => void generateHd(false)}
                  disabled={hdBusy}
                >
                  New receive address
                </button>
                <button
                  type="button"
                  className="btn-secondary text-xs"
                  onClick={() => void generateHd(true)}
                  disabled={hdBusy}
                >
                  New change address
                </button>
                <button
                  type="button"
                  className="btn-secondary text-xs"
                  onClick={() => void scanHd()}
                  disabled={hdBusy}
                >
                  {hdBusy ? 'Scanning…' : 'Scan HD addresses'}
                </button>
                <button
                  type="button"
                  className="btn-secondary text-xs"
                  onClick={() => void exportXpub()}
                  disabled={hdBusy}
                >
                  Export account xpub
                </button>
              </div>
              {hdXpub && (
                <div className="rounded-lg border border-navy-700/40 bg-navy-800/40 p-3 space-y-2">
                  <p className="text-xs text-amber-300">
                    Account xpub (public). Share it only with watch-only wallets; it
                    can watch balances but cannot spend.
                  </p>
                  <textarea
                    aria-label="HD account xpub"
                    readOnly
                    className="input-field font-mono text-xs w-full"
                    rows={2}
                    value={hdXpub}
                  />
                  <div className="flex flex-wrap gap-2">
                    <button
                      type="button"
                      className="btn-secondary text-xs"
                      onClick={() => void copy(hdXpub, 'HD account xpub')}
                    >
                      {copied === 'HD account xpub' ? 'Copied' : 'Copy xpub'}
                    </button>
                    <button
                      type="button"
                      className="btn-secondary text-xs"
                      onClick={() => setHdXpub('')}
                    >
                      Hide
                    </button>
                  </div>
                </div>
              )}
            </div>
          ) : (
            <div className="space-y-3">
              <div className="space-y-2">
                <label htmlFor="hd-restore-phrase" className="text-xs text-gray-300">
                  Restore from recovery phrase
                </label>
                <textarea
                  id="hd-restore-phrase"
                  aria-label="HD recovery phrase"
                  className="input-field font-mono text-xs w-full"
                  rows={2}
                  placeholder="12 or 24 words"
                  value={restorePhrase}
                  onChange={event => setRestorePhrase(event.target.value)}
                  disabled={hdBusy}
                />
                <button
                  type="button"
                  className="btn-secondary text-xs"
                  onClick={() => void restoreHd()}
                  disabled={hdBusy || !restorePhrase.trim()}
                >
                  {hdBusy ? 'Working…' : 'Restore HD wallet'}
                </button>
              </div>
              <div className="border-t border-navy-800 pt-3">
                <button
                  type="button"
                  className="btn-secondary text-xs"
                  onClick={() => void enableHd()}
                  disabled={hdBusy}
                >
                  {hdBusy ? 'Working…' : 'Enable HD wallet'}
                </button>
              </div>
            </div>
          )}
          {hdPhrase && (
            <div className="rounded-lg border border-amber-700/40 bg-amber-900/10 p-3 space-y-2">
              <p className="text-xs text-amber-300">
                Back up this recovery phrase now. It is shown only once and is never
                logged.
              </p>
              <textarea
                aria-label="HD recovery phrase backup"
                readOnly
                className="input-field font-mono text-xs w-full"
                rows={3}
                value={hdPhrase}
              />
              <div className="flex flex-wrap gap-2">
                <button
                  type="button"
                  className="btn-secondary text-xs"
                  onClick={() => void copy(hdPhrase, 'HD recovery phrase')}
                >
                  {copied === 'HD recovery phrase' ? 'Copied' : 'Copy recovery phrase'}
                </button>
                <button
                  type="button"
                  className="btn-secondary text-xs"
                  onClick={() => setHdPhrase('')}
                >
                  Hide
                </button>
              </div>
            </div>
          )}
          {hdError && <p className="text-xs text-red-400">{hdError}</p>}
          {hdMessage && <p className="text-xs text-emerald-400">{hdMessage}</p>}
        </div>
      )}

      <BtcRepairCard />

      <NameServicePanel />

      <div className="card space-y-3">
        <h2 className="text-sm font-medium text-gray-300 flex items-center gap-2">
          <ShieldAlert size={15} className="text-amber-400" /> Restart
        </h2>
        <p className="text-xs text-gray-400">
          Restarting stops the node and reloads the app. Use it after changing network
          or BTC peer settings.
        </p>
        <button
          onClick={handleRestart}
          disabled={!isTauri()}
          className="btn-secondary text-xs flex items-center gap-1.5"
        >
          <RotateCcw size={13} /> Restart app
        </button>
      </div>
    </div>
  )
}

function Row({ label, value, mono }: { label: string; value: string; mono?: boolean }) {
  return (
    <div className="flex justify-between gap-4">
      <span className="text-gray-400">{label}</span>
      <span className={`text-gray-300 text-right break-all ${mono ? 'font-mono text-xs' : ''}`}>
        {value}
      </span>
    </div>
  )
}

function PathRow({
  label,
  value,
  copied,
  onCopy,
}: {
  label: string
  value: string | null
  copied: boolean
  onCopy: () => void
}) {
  return (
    <div className="flex items-start justify-between gap-3">
      <span className="text-gray-400">{label}</span>
      <div className="flex items-start gap-2 min-w-0">
        <span className="font-mono text-gray-400 break-all text-right">{value ?? '—'}</span>
        {value && (
          <button
            onClick={onCopy}
            className="p-1 rounded text-gray-400 hover:text-vtorrent-300"
            title={`Copy ${label}`}
            aria-label={`Copy ${label}`}
          >
            {copied ? <CheckCircle size={12} className="text-emerald-400" /> : <Copy size={12} />}
          </button>
        )}
      </div>
    </div>
  )
}
