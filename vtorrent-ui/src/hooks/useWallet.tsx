import React, { createContext, useContext, useState, useCallback, useEffect, useRef } from 'react'
import { flushSync } from 'react-dom'
import { loadTestnetConfig } from './useTestnetConfig'
import {
  btcRecoveryKind,
  formatInvokeError,
  isTauri,
  tauriInvoke as invokeTauri,
  type BtcRecoveryKind,
} from '../api'

// ─── Tauri IPC bridge ─────────────────────────────────────────────────────────
// In the Tauri desktop app, `invoke` calls the Rust backend directly.
// In browser dev mode (Vite), we fall back to mock implementations.

type InvokeFn = (cmd: string, args?: Record<string, unknown>) => Promise<unknown>

const tauriInvoke: InvokeFn | null = isTauri()
  ? (cmd, args) => invokeTauri(cmd, args)
  : null

class NodeStartError extends Error {
  readonly btcRecovery: BtcRecoveryKind | null
  readonly cause?: unknown

  constructor(message: string, cause: unknown) {
    super(message)
    this.name = 'NodeStartError'
    this.cause = cause
    this.btcRecovery = btcRecoveryKind(cause)
  }
}

function nodeStartError(message: string, cause: unknown): Error {
  return new NodeStartError(message, cause)
}

async function invokeBackend<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (tauriInvoke) {
    return tauriInvoke(cmd, args) as Promise<T>
  }
  // Browser dev mode: use mock
  return mockInvoke<T>(cmd, args)
}

// ─── Types ────────────────────────────────────────────────────────────────────

export interface WalletKey {
  address: string
  label?: string
  isLegacyImport: boolean
  isPq: boolean
  watchOnly?: boolean
  legacyAddress?: string
  balance: number  // in VTR satoshis
  createdAt: number
}

export interface WalletHdScanResult {
  receiveUsed: number[]
  changeUsed: number[]
  receiveNext: number
  changeNext: number
}

export interface WalletHdStatus {
  enabled: boolean
  receiveNext: number
  changeNext: number
}

export interface WalletHdEnableResult {
  mnemonic: string
  address: string
}

export interface WalletWatchOnlyXpub {
  xpub: string
  label?: string
  receiveNext: number
  changeNext: number
  createdAt: number
}

export interface BackupInfo {
  path: string
  size: number
  fileCount: number
  createdAt: number
}

export interface BackupPreview {
  walletAddress: string
  has2FA: boolean
  fileCount: number
  createdAt: number
  files: string[]
}

export interface VtrQuote {
  quoteId: string
  fromAddress: string
  toAddress: string
  amountSatoshis: number
  feeSatoshis: number
  totalDebitSatoshis: number
  changeSatoshis: number
  inputCount: number
  feeRate: number
  network: string
}

export interface WalletState {
  isUnlocked: boolean
  has2FA: boolean
  keys: WalletKey[]
  defaultAddress: string | null
  defaultPqAddress: string | null
  walletVersion: number | null
}

interface WalletContextType extends WalletState {
  unlock: (passphrase: string, otpCode?: string, net?: { network?: string, seeds?: string[], chainEpoch?: string, btcPeer?: string }) => Promise<void>
  startNode: (net?: { network?: string, seeds?: string[], chainEpoch?: string, btcPeer?: string }) => Promise<void>
  lock: () => Promise<void>
  stopNode: () => Promise<void>
  createWallet: (passphrase: string, net?: { network?: string, seeds?: string[], chainEpoch?: string, btcPeer?: string }) => Promise<void>
  importLegacyWallet: (walletDatBase64: string, legacyPassphrase: string | undefined, newPassphrase: string, net?: { network?: string, seeds?: string[], chainEpoch?: string, btcPeer?: string }) => Promise<ImportResult>
  enable2FA: (passphrase: string) => Promise<{ uri: string; secret: string }>
  verify2FA: (code: string, passphrase: string) => Promise<boolean>
  disable2FA: (otpCode: string, passphrase: string) => Promise<void>
  changePassphrase: (currentPassphrase: string, newPassphrase: string, otpCode?: string) => Promise<void>
  generateAddress: (label?: string) => Promise<string>
  addWatchOnlyAddress: (address: string, label?: string) => Promise<void>
  removeWatchOnlyAddress: (address: string) => Promise<void>
  getHdStatus: () => Promise<WalletHdStatus>
  exportHdXpub: () => Promise<string>
  enableHdWallet: () => Promise<WalletHdEnableResult>
  restoreHdWallet: (phrase: string) => Promise<WalletHdStatus>
  generateHdAddress: (change?: boolean) => Promise<string>
  scanHdWallet: (gapLimit?: number) => Promise<WalletHdScanResult>
  getWatchOnlyXpubs: () => Promise<WalletWatchOnlyXpub[]>
  addWatchOnlyXpub: (xpub: string, label?: string) => Promise<WalletWatchOnlyXpub>
  removeWatchOnlyXpub: (xpub: string) => Promise<boolean>
  scanWatchOnlyXpub: (xpub: string, gapLimit?: number) => Promise<WalletHdScanResult>
  generateWatchOnlyXpubAddress: (xpub: string, change?: boolean) => Promise<string>
  quoteVtr: (toAddress: string, amountSatoshis: number) => Promise<VtrQuote>
  sendVtr: (
    toAddress: string,
    amountSatoshis: number,
    quoteId: string | undefined,
    passphrase: string,
    otpCode?: string
  ) => Promise<string>
  createBackup: (passphrase: string, otpCode?: string) => Promise<BackupInfo>
  verifyBackup: (backupBase64: string, passphrase: string, otpCode?: string) => Promise<BackupPreview>
  restoreBackup: (
    backupBase64: string,
    passphrase: string,
    otpCode: string | undefined,
    confirmOverwrite: boolean,
    currentPassphrase?: string,
    currentOtpCode?: string
  ) => Promise<BackupPreview>
  repairBtcState: (
    passphrase: string,
    otpCode: string | undefined,
    attestNoPriorBtcHistory: boolean
  ) => Promise<string>
  totalBalance: number
  legacyImportCount: number
}

export interface ImportResult {
  keysFound: number
  addresses: string[]
  defaultAddress: string
  hadEncryption: boolean
  had2FA: boolean
  claimableBalance: number
  nodeError?: string
}

// ─── Tauri response types (snake_case from Rust) ──────────────────────────────

interface TauriWalletInfo {
  is_unlocked: boolean
  has_2fa: boolean
  address_count: number
  default_address: string | null
  default_pq_address?: string | null
  wallet_version: number
}

interface TauriImportResult {
  keys_found: number
  addresses: string[]
  default_address: string
  default_pq_address?: string | null
  had_encryption: boolean
  had_2fa: boolean
  claimable_balance: number
}

interface TauriAddressInfo {
  address: string
  label: string
  balance: number
  is_legacy_import: boolean
  kind?: string
  watch_only?: boolean
}

interface TauriEnable2FAResult {
  uri: string
  secret: string
  qr_data: string
}

// ─── Mock implementations (browser dev mode only) ────────────────────────────

function mockAddress(): string {
  return 'V' + Array.from({ length: 33 }, () =>
    '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz'[
      Math.floor(Math.random() * 58)
    ]
  ).join('')
}

let mockHdEnabled = false
let mockHdReceiveNext = 0
let mockHdChangeNext = 0
let mockWatchOnlyXpubs: Array<{
  xpub: string
  label: string | null
  receive_next: number
  change_next: number
  created_at: number
}> = []

async function mockInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  await new Promise(r => setTimeout(r, 400 + Math.random() * 400))

  switch (cmd) {
    case 'create_wallet': {
      const addr = mockAddress()
      return {
        is_unlocked: true, has_2fa: false, address_count: 1,
        default_address: addr, wallet_version: 3, default_pq_address: null,
      } as T
    }
    case 'open_wallet': {
      const addr = mockAddress()
      return {
        is_unlocked: true, has_2fa: false, address_count: 1,
        default_address: addr, wallet_version: 3, default_pq_address: null,
      } as T
    }
    case 'lock_wallet':
      return { recoveryWarning: false } as T
    case 'get_wallet_info':
      return {
        is_unlocked: false, has_2fa: false, address_count: 0,
        default_address: null, wallet_version: 0,
      } as T
    case 'import_legacy_wallet': {
      const addrs = Array.from({ length: 3 }, mockAddress)
      return {
        keys_found: addrs.length,
        addresses: addrs,
        default_address: addrs[0],
        had_encryption: !!(args?.passphrase),
        had_2fa: false,
        claimable_balance: Math.floor(Math.random() * 10_000_000_000),
      } as T
    }
    case 'generate_address': {
      const addr = mockAddress()
      return {
        address: addr,
        label: (args?.label as string) || 'New Address',
        balance: 0,
        is_legacy_import: false,
        kind: 'p2pkh',
        watch_only: false,
      } as T
    }
    case 'get_addresses': {
      return [] as T
    }
    case 'add_watch_only_address':
      return { address: mockAddress(), label: (args?.label as string) || 'Watch-only', balance: 0, is_legacy_import: false, kind: 'watch-only', watch_only: true } as T
    case 'remove_watch_only_address':
      return true as T
    case 'get_hd_status':
      return {
        enabled: mockHdEnabled,
        receive_next: mockHdReceiveNext,
        change_next: mockHdChangeNext,
      } as T
    case 'export_hd_xpub':
      return 'xpub6CtjAbob73tijYg9GjXukXKoUeF4ciuS1Adr7YucbJGKJUrGr3EjaZTrMfnRRBjGQ2DzaLpURxWuSf3YWhNoWPEHvwtewFfDdYDvazkSBpf' as T
    case 'get_watch_only_xpubs':
      return mockWatchOnlyXpubs.map(entry => ({ ...entry })) as T
    case 'add_watch_only_xpub': {
      const xpub = String(args?.xpub ?? '')
      const label = (args?.label as string | null | undefined) ?? null
      let account = mockWatchOnlyXpubs.find(entry => entry.xpub === xpub)
      if (!account) {
        account = { xpub, label, receive_next: 0, change_next: 0, created_at: 1 }
        mockWatchOnlyXpubs.push(account)
      } else if (label) {
        account.label = label
      }
      return { ...account } as T
    }
    case 'remove_watch_only_xpub': {
      const xpub = String(args?.xpub ?? '')
      const before = mockWatchOnlyXpubs.length
      mockWatchOnlyXpubs = mockWatchOnlyXpubs.filter(entry => entry.xpub !== xpub)
      return (mockWatchOnlyXpubs.length !== before) as T
    }
    case 'scan_watch_only_xpub': {
      const xpub = String(args?.xpub ?? '')
      const account = mockWatchOnlyXpubs.find(entry => entry.xpub === xpub)
      return {
        receive_used: [],
        change_used: [],
        receive_next: account?.receive_next ?? 0,
        change_next: account?.change_next ?? 0,
      } as T
    }
    case 'generate_watch_only_xpub_address': {
      const xpub = String(args?.xpub ?? '')
      const change = args?.change === true
      const account = mockWatchOnlyXpubs.find(entry => entry.xpub === xpub)
      const index = change ? (account?.change_next ?? 0) : (account?.receive_next ?? 0)
      if (account) {
        if (change) account.change_next = index + 1
        else account.receive_next = index + 1
      }
      return {
        address: mockAddress(),
        label: `${change ? 'Watch Change' : 'Watch Receive'} #${index}`,
        balance: 0,
        is_legacy_import: false,
        kind: 'watch-only',
        watch_only: true,
      } as T
    }
    case 'enable_hd_wallet':
      mockHdEnabled = true
      mockHdReceiveNext = 1
      mockHdChangeNext = 0
      return {
        mnemonic: 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about',
        address: {
          address: mockAddress(),
          label: 'HD Receive #0',
          balance: 0,
          is_legacy_import: false,
          kind: 'p2pkh',
          watch_only: false,
        },
      } as T
    case 'restore_hd_wallet':
      mockHdEnabled = true
      mockHdReceiveNext = 0
      mockHdChangeNext = 0
      return {
        enabled: mockHdEnabled,
        receive_next: mockHdReceiveNext,
        change_next: mockHdChangeNext,
      } as T
    case 'generate_hd_address': {
      const change = args?.change === true
      const index = change ? mockHdChangeNext++ : mockHdReceiveNext++
      return {
        address: mockAddress(),
        label: `${change ? 'HD Change' : 'HD Receive'} #${index}`,
        balance: 0,
        is_legacy_import: false,
        kind: 'p2pkh',
        watch_only: false,
      } as T
    }
    case 'scan_hd_wallet':
      return {
        receive_used: [],
        change_used: [],
        receive_next: mockHdReceiveNext,
        change_next: mockHdChangeNext,
      } as T
    case 'enable_2fa': {
      const secret = 'JBSWY3DPEHPK3PXP'
      const uri = `otpauth://totp/vTorrent-Wallet?secret=${secret}&issuer=vTorrent`
      return { uri, secret, qr_data: uri } as T
    }
    case 'verify_2fa':
      return true as T
    case 'disable_2fa':
      return undefined as T
    case 'change_passphrase':
      return undefined as T
    case 'quote_vtr': {
      const amount = Number(args?.amountSatoshis ?? 0)
      const fee = 1_000
      return {
        fromAddress: mockAddress(),
        toAddress: String(args?.toAddress ?? ''),
        amountSatoshis: amount,
        feeSatoshis: fee,
        totalDebitSatoshis: amount + fee,
        changeSatoshis: 0,
        inputCount: 1,
        feeRate: 10,
        network: 'vtorrent-mainnet',
      } as T
    }
    case 'send_vtr': {
      // Mock: return a fake txid
      const fakeTxid = Array.from({ length: 64 }, () =>
        '0123456789abcdef'[Math.floor(Math.random() * 16)]
      ).join('')
      return fakeTxid as T
    }
    case 'create_backup':
      return {
        path: '/tmp/vtorrent-backup.vtrbackup',
        size: 4096,
        fileCount: 3,
        createdAt: Math.floor(Date.now() / 1000),
      } as T
    case 'verify_backup':
    case 'restore_backup':
      return {
        walletAddress: mockAddress(),
        has2FA: false,
        fileCount: 3,
        createdAt: Math.floor(Date.now() / 1000),
        files: ['wallet.vtr', 'wallet.cold_stake.json', 'wallet.swaps/order.json'],
      } as T
    case 'start_node':
    case 'stop_node':
      // Mock: no-op in browser dev mode
      return undefined as T
    case 'probe_seed_peers':
      // Mock: no local peers in browser dev mode
      return [] as T
    default:
      throw new Error(`Unknown mock command: ${cmd}`)
  }
}

// ─── Wallet data directory helper ─────────────────────────────────────────────

async function getWalletPath(): Promise<string> {
  if (isTauri()) {
    const { appDataDir, join } = await import('@tauri-apps/api/path')
    return join(await appDataDir(), 'wallet.vtr')
  }
  return 'wallet.vtr'
}

function mapAddress(a: TauriAddressInfo): WalletKey {
  return {
    address: a.address,
    label: a.label,
    isLegacyImport: a.is_legacy_import,
    isPq: a.kind === 'p2pqh',
    watchOnly: a.watch_only === true || a.kind === 'watch-only',
    legacyAddress: a.is_legacy_import ? a.address : undefined,
    balance: a.balance,
    createdAt: Date.now(),
  }
}

// ─── Context & Provider ───────────────────────────────────────────────────────

const WalletContext = createContext<WalletContextType | null>(null)

interface WalletProviderProps {
  children: React.ReactNode
  onLocked?: () => void
}

export function WalletProvider({ children, onLocked }: WalletProviderProps) {
  const [phase, setPhase] = useState<'ready' | 'locking' | 'failed' | 'warning'>('ready')
  const busy = useRef(false)
  const lock = useCallback(async () => {
    if (busy.current) return
    busy.current = true
    // A fast post-restore reply can otherwise batch both transitions into one render.
    flushSync(() => setPhase('locking'))
    try {
      const result = await invokeBackend<unknown>('lock_wallet')
      if (!result || typeof result !== 'object' || !('recoveryWarning' in result)
        || typeof result.recoveryWarning !== 'boolean') {
        throw new Error('Missing lock confirmation')
      }
      onLocked?.()
      setPhase(result.recoveryWarning ? 'warning' : 'ready')
    } catch {
      setPhase('failed')
    } finally {
      busy.current = false
    }
  }, [onLocked])

  if (phase === 'locking' || phase === 'failed') {
    return (
      <main className="min-h-screen gradient-bg flex flex-col items-center justify-center gap-4 p-6">
        {phase === 'locking' ? <p role="status">Locking wallet…</p> : <>
          <p role="alert">Could not confirm that the wallet locked and the node stopped.</p>
          <button type="button" className="btn-primary" onClick={lock}>Retry lock</button>
        </>}
      </main>
    )
  }

  return (
    <WalletSession lock={lock}>
      {phase === 'warning' && (
        <div role="alert" className="bg-amber-950 text-amber-100 p-3 text-center">
          Wallet locked. Some payments may need recovery when the node restarts.
          <button type="button" className="ml-3 underline" onClick={() => setPhase('ready')}>Dismiss</button>
        </div>
      )}
      {children}
    </WalletSession>
  )
}

function WalletSession({ children, lock }: { children: React.ReactNode, lock: () => Promise<void> }) {
  const active = useRef(true)
  useEffect(() => {
    active.current = true
    return () => { active.current = false }
  }, [])
  const invoke = useCallback(async <T,>(cmd: string, args?: Record<string, unknown>) => {
    if (!active.current) throw new Error('Wallet session ended')
    const result = await invokeBackend<T>(cmd, args)
    if (!active.current) throw new Error('Wallet session ended')
    return result
  }, [])
  const [state, setState] = useState<WalletState>({
    isUnlocked: false,
    has2FA: false,
    keys: [],
    defaultAddress: null,
    defaultPqAddress: null,
    walletVersion: null,
  })

  useEffect(() => {
    if (!state.isUnlocked || !isTauri()) return
    let cancelled = false
    const refresh = async () => {
      try {
        const keys = (await invoke<TauriAddressInfo[]>('get_addresses')).map(mapAddress)
        if (!cancelled) {
          setState(prev => ({
            ...prev,
            keys,
          }))
        }
      } catch {
        // The node may still be starting; the next refresh will retry.
      }
    }
    void refresh()
    const timer = window.setInterval(refresh, 10_000)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [invoke, state.isUnlocked])

  const startNode = useCallback(async (net?: { network?: string, seeds?: string[], chainEpoch?: string, btcPeer?: string }) => {
    const network = net?.network ?? 'mainnet'
    let seeds = net?.seeds ?? []
    let chainEpoch = net?.chainEpoch
    let btcPeer = net?.btcPeer
    if (network === 'testnet' && (!chainEpoch || seeds.length === 0 || !btcPeer)) {
      try {
        const config = await loadTestnetConfig()
        if (!chainEpoch) chainEpoch = config.chainEpoch || undefined
        if (seeds.length === 0) seeds = config.seeds
        if (!btcPeer) btcPeer = config.btcPeer || undefined
      } catch {
        // The bundled config is optional; custom seeds still work.
      }
    }
    await invoke('start_node', {
      network,
      seeds,
      chainEpoch: chainEpoch ?? null,
      btcPeer: btcPeer ?? null,
    })
  }, [invoke])

  const unlock = useCallback(async (passphrase: string, otpCode?: string, net?: { network?: string, seeds?: string[], chainEpoch?: string, btcPeer?: string }) => {
    const info = await invoke<TauriWalletInfo>('open_wallet', {
      walletPath: await getWalletPath(),
      passphrase,
      otpCode: otpCode ?? null,
    })
    const keys = (await invoke<TauriAddressInfo[]>('get_addresses')).map(mapAddress)
    setState(prev => ({
      ...prev,
      isUnlocked: info.is_unlocked,
      has2FA: info.has_2fa,
      defaultAddress: info.default_address,
      defaultPqAddress: info.default_pq_address ?? null,
      walletVersion: info.wallet_version,
      keys,
    }))
    // Start the P2P node after the wallet is unlocked. A failure is surfaced
    // with a typed BTC-recovery classification so the welcome page can offer
    // the authenticated repair flow instead of reporting a passphrase error.
    try {
      await startNode(net)
    } catch (e) {
      throw nodeStartError(
        `Wallet unlocked, but the node failed to start: ${formatInvokeError(e, 'start_node failed')}`,
        e
      )
    }
  }, [invoke, startNode])

  /// Stop the node so restore, wallet switching, or a network change can
  /// proceed without restarting the app. Stopping an already-stopped node is
  /// not an error for the caller.
  const stopNode = useCallback(async () => {
    try {
      await invoke('stop_node')
    } catch (e) {
      const message = formatInvokeError(e, '')
      if (!/not running/i.test(message)) throw e
    }
  }, [invoke])

  const createWallet = useCallback(async (passphrase: string, net?: { network?: string, seeds?: string[], chainEpoch?: string, btcPeer?: string }) => {
    const info = await invoke<TauriWalletInfo>('create_wallet', {
      passphrase,
      walletPath: await getWalletPath(),
    })
    const keys = (await invoke<TauriAddressInfo[]>('get_addresses')).map(mapAddress)
    setState({
      isUnlocked: info.is_unlocked,
      has2FA: info.has_2fa,
      keys,
      defaultAddress: info.default_address,
      defaultPqAddress: info.default_pq_address ?? null,
      walletVersion: info.wallet_version,
    })
    try {
      await startNode(net)
    } catch (e) {
      throw nodeStartError(
        `Wallet created, but the node failed to start: ${formatInvokeError(e, 'start_node failed')}`,
        e
      )
    }
  }, [invoke, startNode])

  const importLegacyWallet = useCallback(async (
    walletDatBase64: string,
    legacyPassphrase?: string,
    newPassphrase?: string,
    net?: { network?: string, seeds?: string[], chainEpoch?: string, btcPeer?: string },
  ): Promise<ImportResult> => {
    const result = await invoke<TauriImportResult>('import_legacy_wallet', {
      walletDatBase64,
      passphrase: legacyPassphrase ?? null,
      newWalletPassphrase: newPassphrase ?? legacyPassphrase ?? '',
      newWalletPath: await getWalletPath(),
    })

    // Fetch the full address list from the backend
    const addrInfos = await invoke<TauriAddressInfo[]>('get_addresses')
    const keys: WalletKey[] = addrInfos.map(mapAddress)

    const defaultAddr = result.default_address

    setState({
      isUnlocked: true,
      has2FA: false,
      keys,
      defaultAddress: defaultAddr,
      defaultPqAddress: result.default_pq_address ?? null,
      walletVersion: 3,
    })

    // Register the imported WIF with the RPC hot wallet so send_vtr works.
    // Also start the node so the UI gets live data immediately. A node start
    // failure is surfaced on the result screen instead of being swallowed.
    let nodeError: string | undefined
    try {
      await startNode(net)
    } catch (e) {
      nodeError = formatInvokeError(e, 'Node failed to start after import')
    }

    return {
      keysFound: result.keys_found,
      addresses: result.addresses,
      defaultAddress: defaultAddr,
      hadEncryption: result.had_encryption,
      had2FA: result.had_2fa,
      claimableBalance: result.claimable_balance,
      nodeError,
    }
  }, [invoke, startNode])

  const enable2FA = useCallback(async (passphrase: string) => {
    const result = await invoke<TauriEnable2FAResult>('enable_2fa', { passphrase })
    return { uri: result.uri, secret: result.secret }
  }, [invoke])

  const verify2FA = useCallback(async (code: string, passphrase: string) => {
    const valid = await invoke<boolean>('verify_2fa', { code, passphrase })
    if (valid) setState(prev => ({ ...prev, has2FA: true }))
    return valid
  }, [invoke])

  const disable2FA = useCallback(async (otpCode: string, passphrase: string) => {
    await invoke('disable_2fa', { code: otpCode, passphrase })
    setState(prev => ({ ...prev, has2FA: false }))
  }, [invoke])

  const changePassphrase = useCallback(async (currentPassphrase: string, newPassphrase: string, otpCode?: string) => {
    await invoke('change_passphrase', {
      currentPassphrase,
      newPassphrase,
      otpCode: otpCode ?? null,
    })
  }, [invoke])

  const generateAddress = useCallback(async (label?: string) => {
    const info = await invoke<TauriAddressInfo>('generate_address', {
      label: label ?? null,
    })
    setState(prev => ({
      ...prev,
      keys: [...prev.keys, {
        address: info.address,
        label: info.label,
        isLegacyImport: false,
        isPq: false,
        balance: 0,
        createdAt: Date.now(),
      }]
    }))
    return info.address
  }, [invoke])

  const quoteVtr = useCallback(async (toAddress: string, amountSatoshis: number): Promise<VtrQuote> => {
    return invoke<VtrQuote>('quote_vtr', { toAddress, amountSatoshis })
  }, [invoke])

  const sendVtr = useCallback(async (
    toAddress: string,
    amountSatoshis: number,
    quoteId: string | undefined,
    passphrase: string,
    otpCode?: string
  ): Promise<string> => {
    const txid = await invoke<string>('send_vtr', {
      toAddress,
      amountSatoshis,
      quoteId: quoteId ?? null,
      passphrase,
      otpCode: otpCode ?? null,
    })
    return txid
  }, [invoke])

  const createBackup = useCallback(async (passphrase: string, otpCode?: string): Promise<BackupInfo> => {
    return invoke<BackupInfo>('create_backup', {
      passphrase,
      otpCode: otpCode ?? null,
    })
  }, [invoke])

  const verifyBackup = useCallback(async (
    backupBase64: string,
    passphrase: string,
    otpCode?: string
  ): Promise<BackupPreview> => {
    return invoke<BackupPreview>('verify_backup', {
      backupBase64,
      passphrase,
      otpCode: otpCode ?? null,
    })
  }, [invoke])

  const restoreBackup = useCallback(async (
    backupBase64: string,
    passphrase: string,
    otpCode: string | undefined,
    confirmOverwrite: boolean,
    currentPassphrase?: string,
    currentOtpCode?: string
  ): Promise<BackupPreview> => {
    return invoke<BackupPreview>('restore_backup', {
      backupBase64,
      passphrase,
      otpCode: otpCode ?? null,
      confirmOverwrite,
      currentPassphrase: currentPassphrase ?? null,
      currentOtpCode: currentOtpCode ?? null,
    })
  }, [invoke])

  const repairBtcState = useCallback(async (
    passphrase: string,
    otpCode: string | undefined,
    attestNoPriorBtcHistory: boolean
  ) => {
    return invoke<string>('repair_btc_state', {
      passphrase,
      otpCode: otpCode ?? null,
      attestNoPriorBtcHistory,
    })
  }, [invoke])

  const refreshAddresses = useCallback(async () => {
    const keys = (await invoke<TauriAddressInfo[]>('get_addresses')).map(mapAddress)
    setState(prev => ({ ...prev, keys }))
  }, [invoke])

  const addWatchOnlyAddress = useCallback(async (address: string, label?: string) => {
    await invoke('add_watch_only_address', {
      address,
      label: label?.trim() ? label.trim() : null,
      xpub: null,
    })
    await refreshAddresses()
  }, [invoke, refreshAddresses])

  const removeWatchOnlyAddress = useCallback(async (address: string) => {
    await invoke('remove_watch_only_address', { address })
    await refreshAddresses()
  }, [invoke, refreshAddresses])

  const mapHdStatus = (raw: {
    enabled: boolean
    receive_next: number
    change_next: number
  }): WalletHdStatus => ({
    enabled: raw.enabled === true,
    receiveNext: raw.receive_next ?? 0,
    changeNext: raw.change_next ?? 0,
  })

  const getHdStatus = useCallback(async (): Promise<WalletHdStatus> => {
    return mapHdStatus(await invoke('get_hd_status'))
  }, [invoke])

  const exportHdXpub = useCallback(async (): Promise<string> => {
    return invoke<string>('export_hd_xpub')
  }, [invoke])

  const mapWatchOnlyXpub = (raw: {
    xpub: string
    label?: string | null
    receive_next?: number
    change_next?: number
    created_at?: number
  }): WalletWatchOnlyXpub => ({
    xpub: raw.xpub,
    label: raw.label ?? undefined,
    receiveNext: raw.receive_next ?? 0,
    changeNext: raw.change_next ?? 0,
    createdAt: raw.created_at ?? 0,
  })

  const getWatchOnlyXpubs = useCallback(async (): Promise<WalletWatchOnlyXpub[]> => {
    return (await invoke<Array<{
      xpub: string
      label?: string | null
      receive_next?: number
      change_next?: number
      created_at?: number
    }>>('get_watch_only_xpubs')).map(mapWatchOnlyXpub)
  }, [invoke])

  const addWatchOnlyXpub = useCallback(async (
    xpub: string,
    label?: string
  ): Promise<WalletWatchOnlyXpub> => {
    const raw = await invoke<{
      xpub: string
      label?: string | null
      receive_next?: number
      change_next?: number
      created_at?: number
    }>('add_watch_only_xpub', {
      xpub,
      label: label?.trim() ? label.trim() : null,
    })
    return mapWatchOnlyXpub(raw)
  }, [invoke])

  const removeWatchOnlyXpub = useCallback(async (xpub: string): Promise<boolean> => {
    const removed = await invoke<boolean>('remove_watch_only_xpub', { xpub })
    if (removed) await refreshAddresses()
    return removed
  }, [invoke, refreshAddresses])

  const scanWatchOnlyXpub = useCallback(async (
    xpub: string,
    gapLimit?: number
  ): Promise<WalletHdScanResult> => {
    const raw = await invoke<{
      receive_used: number[]
      change_used: number[]
      receive_next: number
      change_next: number
    }>('scan_watch_only_xpub', { xpub, gapLimit: gapLimit ?? null })
    await refreshAddresses()
    return {
      receiveUsed: raw.receive_used ?? [],
      changeUsed: raw.change_used ?? [],
      receiveNext: raw.receive_next ?? 0,
      changeNext: raw.change_next ?? 0,
    }
  }, [invoke, refreshAddresses])

  const generateWatchOnlyXpubAddress = useCallback(async (
    xpub: string,
    change?: boolean
  ): Promise<string> => {
    const info = await invoke<TauriAddressInfo>('generate_watch_only_xpub_address', {
      xpub,
      change: change ?? false,
    })
    await refreshAddresses()
    return info.address
  }, [invoke, refreshAddresses])

  const enableHdWallet = useCallback(async (): Promise<WalletHdEnableResult> => {
    const raw = await invoke<{
      mnemonic: string
      address: TauriAddressInfo
    }>('enable_hd_wallet')
    await refreshAddresses()
    return { mnemonic: raw.mnemonic, address: raw.address.address }
  }, [invoke, refreshAddresses])

  const restoreHdWallet = useCallback(async (phrase: string): Promise<WalletHdStatus> => {
    const status = mapHdStatus(await invoke('restore_hd_wallet', { phrase }))
    await refreshAddresses()
    return status
  }, [invoke, refreshAddresses])

  const generateHdAddress = useCallback(async (change?: boolean): Promise<string> => {
    const info = await invoke<TauriAddressInfo>('generate_hd_address', {
      change: change ?? false,
    })
    await refreshAddresses()
    return info.address
  }, [invoke, refreshAddresses])

  const scanHdWallet = useCallback(async (gapLimit?: number): Promise<WalletHdScanResult> => {
    const raw = await invoke<{
      receive_used: number[]
      change_used: number[]
      receive_next: number
      change_next: number
    }>('scan_hd_wallet', { gapLimit: gapLimit ?? null })
    await refreshAddresses()
    return {
      receiveUsed: raw.receive_used ?? [],
      changeUsed: raw.change_used ?? [],
      receiveNext: raw.receive_next ?? 0,
      changeNext: raw.change_next ?? 0,
    }
  }, [invoke, refreshAddresses])

  const totalBalance = state.keys
    .filter(k => !k.watchOnly)
    .reduce((sum, k) => sum + k.balance, 0)
  const legacyImportCount = state.keys.filter(k => k.isLegacyImport).length

  return (
    <WalletContext.Provider value={{
      ...state,
      unlock,
      startNode,
      lock,
      stopNode,
      createWallet,
      importLegacyWallet,
      enable2FA,
      verify2FA,
      disable2FA,
      changePassphrase,
      generateAddress,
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
      quoteVtr,
      sendVtr,
      createBackup,
      verifyBackup,
      restoreBackup,
      repairBtcState,
      totalBalance,
      legacyImportCount,
    }}>
      {children}
    </WalletContext.Provider>
  )
}

export function useWallet() {
  const ctx = useContext(WalletContext)
  if (!ctx) throw new Error('useWallet must be used within WalletProvider')
  return ctx
}

export function formatVTR(satoshis: number): string {
  return (satoshis / 100_000_000).toFixed(8).replace(/\.?0+$/, '') + ' VTR'
}
