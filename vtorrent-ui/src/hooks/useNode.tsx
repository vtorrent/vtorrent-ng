/**
 * useNode — React hook for live vTorrent node data.
 *
 * When running inside Tauri (desktop), data is fetched via the Tauri IPC
 * bridge (`invoke`).  When running in a plain browser (dev / web mode), it
 * falls back to direct HTTP calls against the local RPC server on port 22525.
 *
 * All fetches are polled on a configurable interval so the UI stays fresh
 * without a full page reload.
 */

import { camel, fetchWsToken, isTauri, rpcDelete, rpcGet, rpcGetText, rpcPost, tauriInvoke, RPC_BASE, RPC_VERIFY_TIMEOUT_MS, describeError } from '../api'
import { useState, useEffect, useCallback, useRef } from 'react'

// ─── Type declarations ────────────────────────────────────────────────────────

export interface NodeInfo {
  version: string
  network: string
  blockHeight: number
  bestBlockHash: string
  connections: number
  syncing: boolean
  /** Sync progress as a percentage (0.0–100.0). 100.0 means fully synced. */
  syncPercent: number
  /** Number of transactions currently in the mempool. */
  mempoolSize: number
  uptimeSecs: number
}

export interface TxRecord {
  txid: string
  blockHeight: number
  timestamp: number
  txType: string
  amountSatoshis: number
  display: string
}

export interface AppInfo {
  version: string
  network: string
  appDataDir: string | null
  nodeDataDir: string | null
  btcNetwork: string
  btcPeer: string | null
  walletAddress: string | null
}

export interface TransactionOutput {
  valueSatoshis: number
  scriptPubkey: string
}

export interface TransactionLookup {
  txid: string
  blockHeight: number | null
  blockHash: string | null
  outputs: TransactionOutput[]
}

export interface ActivityItem {
  txid: string
  status: 'confirmed' | 'pending' | 'broadcast' | 'reorged' | 'failed'
  txType: string
  amountSatoshis: number
  timestamp: number
  blockHeight: number
  confirmations: number
  feeSatoshis: number
  error?: string | null
}

export type TorrentFilePriority = 'skip' | 'low' | 'normal' | 'high'

export interface TorrentFileInfo {
  index: number
  path: string
  length: number
  priority: TorrentFilePriority
}

export interface TorrentSession {
  id: string
  name: string
  infoHash: string
  state: string
  progress: number
  sizeBytes: number
  downloadedBytes: number
  uploadedBytes: number
  downloadSpeed: number
  uploadSpeed: number
  peerCount: number
  error?: string | null
  files: TorrentFileInfo[]
  selectedBytesTotal: number
  selectedBytesDone: number
  etaSecs: number | null
  peers: { ip: string; port: number; peerId?: string | null }[]
  trackers: string[]
  catalogPreview?: { name: string; tracker: string | null } | null
  downloadLimitBytesPerSec: number
  uploadLimitBytesPerSec: number
  /** Request pieces in ascending order instead of rarest-first. */
  sequential: boolean
  vtrEarnedSatoshis: number
  vtrPaidSatoshis: number
  vtrPendingEarnedSatoshis: number
  vtrPendingOwedSatoshis: number
  vtrSettledEarnedSatoshis: number
  vtrSettledPaidSatoshis: number
  vtrFailedPaymentPeers: number
  vtrLastPaymentError: string | null
  vtrNextPaymentRetryAt: number
}

export type TorrentEncryption = 'off' | 'prefer' | 'require'

interface TorrentPreferences {
  downloadDir: string
  downloadLimitBytesPerSec: number
  uploadLimitBytesPerSec: number
  seedRatioTarget: number
  /** Peer encryption policy. Applies immediately. */
  torrentEncryption: TorrentEncryption
}

interface SettlementLimits {
  incentiveBudgetSats: number
  incentivePaymentCapSats: number
}

export type TorrentSettingsUpdate = TorrentPreferences | (TorrentPreferences & SettlementLimits & {
  portMappingEnabled: boolean
})

export type TorrentSettings = TorrentPreferences & (SettlementLimits | {
  incentiveBudgetSats?: never
  incentivePaymentCapSats?: never
}) & {
  /** Whether this node accepts inbound torrent connections. */
  seeding: boolean
  /** Completed torrents currently served to inbound peers. */
  seededTorrents: number
  /** Confirmed VTR holding required for downloads and chat. Zero disables it. */
  vtrMinHoldingSats: number
  /** Minimum age in seconds for a confirmed output to count. Zero disables it. */
  vtrMinHoldingAgeSecs: number
  /** Only daemons that report their startup policy supply this flag. */
  incentivePaymentsEnabled?: boolean
  settlementLastError?: string | null
  settlementNextAttemptAt?: number
  settlementFailedDebts?: number
  settlementReviewRequired?: number
  settlementLedgerUnavailable?: boolean
  /** Persisted automatic port-mapping preference. */
  portMappingEnabled?: boolean
  /** Automatic UPnP state for the inbound seeder. */
  portMapping?: {
    enabled: boolean
    mapped: boolean
    internalPort: number
    externalPort: number
    externalAddress: string | null
    error: string | null
  }
}

export interface CreateTorrentRequest {
  source: string
  announce: string
  announceList: string[]
  output: string
  pieceLength?: number | null
  private?: boolean
}

export interface CreateTorrentResult {
  infoHash: string
  name: string
  pieceCount: number
  pieceLength: number
  totalSize: number
  fileCount: number
  outputPath: string
}

export interface AdoptTorrentResult {
  infoHash: string
  output: string
  torrentBase64: string
  downloadDir: string
}

export interface MigrateTorrentResult {
  infoHash: string
  copiedPieces: number
  missingPieces: number
  output: string
  torrentBase64: string
  downloadDir: string
}

export interface LocalTrackerStatus {
  running: boolean
  bindAddress: string
  boundAddress: string | null
  announceUrl: string | null
  scrapeUrl: string | null
}

export interface DexOrder {
  matchDetails?: MatchOrderResult | null
  btcClaimRecorded?: boolean
  id: string
  makerAddress: string
  makerPqAddress?: string
  offerAmountSatoshis: number
  offerAsset: string
  requestAmountSatoshis: number
  requestAsset: string
  rate: number
  status: string
  createdAt: number
  expiresAt: number
}

export interface StakingStatus {
  enabled: boolean
  stakingAddress: string | null
  eligibleUtxos: number
  totalStakingSatoshis: number
  eligibleStakingSatoshis: number
  immatureUtxos: number
  immatureStakingSatoshis: number
  expiredUtxos: number
  expiredStakingSatoshis: number
  nextMaturityAt: number | null
  nextMaturityInSeconds: number | null
  minStakeAgeSeconds: number
  maxStakeAgeSeconds: number
  expectedRewardPerDay: number
  lastStakeTime: number | null
  blocksStaked: number
  owned?: boolean
  walletUnlocked?: boolean
  warning?: string | null
}

export interface StakeHealthUtxo {
  txid: string
  vout: number
  valueSats: number
  blockHeight: number
  blockTimestamp: number
  coinAgeSeconds: number
  status: 'eligible' | 'immature' | 'expired' | 'dust' | string
  nextEligibleAt: number | null
  secondsUntilEligible: number | null
}

export interface StakeConsolidationGuidance {
  recommended: boolean
  dustUtxos: number
  dustSats: number
  minOutputSats: number
  dustCanFormStakeable: boolean
  reason: string
  timingGuidance: string
  feeGuidance: string
  privacyGuidance: string
}

export interface StakeHealth {
  address: string | null
  asOfTimestamp: number
  minStakeAmountSats: number
  minStakeAgeSeconds: number
  maxStakeAgeSeconds: number
  totalStakingSats: number
  eligibleStakingSats: number
  effectiveStakeWeightSats: number
  eligibleFraction: number
  eligibleUtxos: number
  immatureUtxos: number
  immatureSats: number
  expiredUtxos: number
  expiredSats: number
  dustUtxos: number
  dustSats: number
  nextMaturityAt: number | null
  nextMaturityInSeconds: number | null
  expectedRewardPerDay: number
  consolidation: StakeConsolidationGuidance
  utxos: StakeHealthUtxo[]
}

export interface ConsolidationInput {
  txid: string
  vout: number
  valueSats: number
}

export interface ConsolidationQuote {
  destination: string
  inputs: ConsolidationInput[]
  inputCount: number
  inputSats: number
  feeSats: number
  feeRate: number
  outputSats: number
  minStakeAmountSats: number
  meetsMinimum: boolean
  warning: string | null
  quoteId: string
  expiresAt: number
}

export interface ConsolidationResult {
  txid: string
  destination: string
  inputCount: number
  inputSats: number
  feeSats: number
  outputSats: number
}

export interface ConsolidationPolicy {
  enabled: boolean
  minDustUtxos: number
  maxFeeRate: number
  freshAddress: boolean
}

export interface ClaimCheckResult {
  address: string
  claimableSatoshis: number
  display: string
  alreadyClaimed: boolean
}

export interface ClaimSubmitResult {
  txid: string
  claimedSatoshis: number
  recipientAddress: string
}

// ─── RPC base URL ─────────────────────────────────────────────────────────────

// ─── Fetch functions ──────────────────────────────────────────────────────────

async function fetchNodeInfo(): Promise<NodeInfo> {
  if (isTauri()) {
    return camel(await tauriInvoke<unknown>('get_node_info')) as NodeInfo
  }
  return camel(await rpcGet<unknown>('/api/v1/info')) as NodeInfo
}

async function fetchTransactions(limit = 20): Promise<TxRecord[]> {
  if (isTauri()) {
    return camel(await tauriInvoke<TxRecord[]>('get_transactions', { limit })) as TxRecord[]
  }
  return camel(await rpcGet<unknown[]>(`/api/v1/wallet/transactions?limit=${limit}`)) as TxRecord[]
}

export async function getAppInfo(): Promise<AppInfo> {
  if (!isTauri()) throw new Error('Settings are available in the desktop app')
  return camel(await tauriInvoke<AppInfo>('get_app_info')) as AppInfo
}

export async function setBtcPeer(peer: string | null): Promise<void> {
  if (!isTauri()) throw new Error('Settings are available in the desktop app')
  await tauriInvoke('set_btc_peer', { peer })
}

export async function getDiagnostics(): Promise<string> {
  if (!isTauri()) throw new Error('Diagnostics are available in the desktop app')
  return tauriInvoke<string>('get_diagnostics')
}

export async function restartApp(): Promise<void> {
  if (!isTauri()) throw new Error('Restart is available in the desktop app')
  await tauriInvoke('restart_app')
}

export function useAppInfo(intervalMs = 15_000) {
  const fetcher = useCallback(() => getAppInfo(), [])
  return usePoll<AppInfo | null>(fetcher, null, intervalMs)
}

export async function getTransaction(txid: string): Promise<TransactionLookup> {
  if (isTauri()) {
    return camel(await tauriInvoke<TransactionLookup>('get_transaction', { txid })) as TransactionLookup
  }
  return camel(await rpcGet<unknown>(`/api/v1/blockchain/tx/${encodeURIComponent(txid)}`)) as TransactionLookup
}

async function fetchActivity(limit = 100): Promise<ActivityItem[]> {
  if (isTauri()) {
    return camel(await tauriInvoke<ActivityItem[]>('get_activity', { limit })) as ActivityItem[]
  }
  return camel(await rpcGet<unknown[]>(`/api/v1/wallet/activity?limit=${limit}`)) as ActivityItem[]
}

function isCount(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isPortMapping(value: unknown): value is NonNullable<TorrentSettings['portMapping']> {
  return isRecord(value) && typeof value.enabled === 'boolean' && typeof value.mapped === 'boolean'
    && isCount(value.internalPort) && value.internalPort <= 65535
    && isCount(value.externalPort) && value.externalPort <= 65535
    && (value.externalAddress === null || typeof value.externalAddress === 'string')
    && (value.error === null || typeof value.error === 'string')
}

type DaemonSettings = Omit<TorrentSettings, keyof SettlementLimits | 'incentivePaymentsEnabled'>

function isDaemonSettings(value: Record<string, unknown>): value is Record<string, unknown> & DaemonSettings {
  return typeof value.downloadDir === 'string' && value.downloadDir.trim() !== ''
    && isCount(value.downloadLimitBytesPerSec) && isCount(value.uploadLimitBytesPerSec)
    && typeof value.seedRatioTarget === 'number' && value.seedRatioTarget >= 0 && value.seedRatioTarget <= 100
    && (value.torrentEncryption === 'off' || value.torrentEncryption === 'prefer' || value.torrentEncryption === 'require')
    && typeof value.seeding === 'boolean' && isCount(value.seededTorrents)
    && isCount(value.vtrMinHoldingSats) && isCount(value.vtrMinHoldingAgeSecs)
    && (value.settlementLastError == null || typeof value.settlementLastError === 'string')
    && (value.settlementNextAttemptAt === undefined || isCount(value.settlementNextAttemptAt))
    && (value.settlementFailedDebts === undefined || isCount(value.settlementFailedDebts))
    && (value.settlementReviewRequired === undefined || isCount(value.settlementReviewRequired))
    && (value.settlementLedgerUnavailable === undefined || typeof value.settlementLedgerUnavailable === 'boolean')
    && (value.portMappingEnabled === undefined || typeof value.portMappingEnabled === 'boolean')
    && (value.portMapping === undefined || isPortMapping(value.portMapping))
}

function daemonSettings(response: unknown): TorrentSettings {
  const data: unknown = camel(response)
  if (!isRecord(data) || !isDaemonSettings(data)) throw new Error('Invalid torrent settings response from the daemon.')
  const { incentivePaymentsEnabled, incentiveBudgetSats, incentivePaymentCapSats, ...other } = data
  if (typeof incentivePaymentsEnabled !== 'boolean') return other
  if (!isCount(incentiveBudgetSats) || !isCount(incentivePaymentCapSats)) {
    return { ...other, incentivePaymentsEnabled }
  }
  return { ...other, incentivePaymentsEnabled, incentiveBudgetSats, incentivePaymentCapSats }
}

export async function getTorrentSettings(): Promise<TorrentSettings> {
  if (isTauri()) {
    return camel(await tauriInvoke<TorrentSettings>('get_torrent_settings'))
  }
  return daemonSettings(await rpcGet<unknown>('/api/v1/torrent/settings'))
}

export async function setTorrentSettings(settings: TorrentSettingsUpdate): Promise<TorrentSettings> {
  if (isTauri()) {
    return camel(await tauriInvoke<TorrentSettings>('set_torrent_settings', { ...settings }))
  }
  return daemonSettings(await rpcPost<unknown>('/api/v1/torrent/settings', {
    download_dir: settings.downloadDir,
    download_limit_bytes_per_sec: settings.downloadLimitBytesPerSec,
    upload_limit_bytes_per_sec: settings.uploadLimitBytesPerSec,
    seed_ratio_target: settings.seedRatioTarget,
    torrent_encryption: settings.torrentEncryption,
  }))
}

export function useTorrentSettings(intervalMs = 30_000) {
  const fetcher = useCallback(() => getTorrentSettings(), [])
  return usePoll<TorrentSettings | null>(fetcher, null, intervalMs)
}

async function fetchTorrentSessions(): Promise<TorrentSession[]> {
  if (isTauri()) {
    return camel(await tauriInvoke<TorrentSession[]>('get_torrent_sessions')) as TorrentSession[]
  }
  return camel(await rpcGet<unknown[]>('/api/v1/torrent/sessions')) as TorrentSession[]
}

async function fetchDexOrders(): Promise<DexOrder[]> {
  const rows: DexOrder[] = camel(isTauri() ? await tauriInvoke('get_dex_orders') : await rpcGet('/api/v1/dex/orders'))
  return rows.map(order => ({ ...order, status: order.status.toLowerCase() }))
}

async function fetchStakingStatus(): Promise<StakingStatus> {
  if (isTauri()) {
    return camel(await tauriInvoke<StakingStatus>('get_staking_status')) as StakingStatus
  }
  return camel(await rpcGet<unknown>('/api/v1/staking/status')) as StakingStatus
}

export async function getStakeHealth(address?: string): Promise<StakeHealth> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<StakeHealth>('get_stake_health', { address: address ?? null })
    ) as StakeHealth
  }
  const query = address ? `?address=${encodeURIComponent(address)}` : ''
  return camel(await rpcGet<unknown>(`/api/v1/staking/health${query}`)) as StakeHealth
}

export function useStakeHealth(address?: string, intervalMs = 15_000) {
  const fetcher = useCallback(() => getStakeHealth(address), [address])
  return usePoll<StakeHealth | null>(fetcher, null, intervalMs)
}

export async function quoteConsolidation(input?: {
  freshAddress?: boolean
  passphrase?: string
  otpCode?: string
}): Promise<ConsolidationQuote> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<ConsolidationQuote>('quote_consolidation', {
        freshAddress: input?.freshAddress ?? false,
      })
    ) as ConsolidationQuote
  }
  return camel(
    await rpcPost<unknown>('/api/v1/wallet/consolidation/quote', {
      fresh_address: input?.freshAddress ?? false,
      passphrase: input?.passphrase ?? null,
      otp_code: input?.otpCode ?? null,
    })
  ) as ConsolidationQuote
}

export async function getConsolidationPolicy(): Promise<ConsolidationPolicy> {
  if (isTauri()) {
    return camel(await tauriInvoke<ConsolidationPolicy>('get_consolidation_policy')) as ConsolidationPolicy
  }
  return camel(await rpcGet<unknown>('/api/v1/wallet/consolidation/policy')) as ConsolidationPolicy
}

export async function setConsolidationPolicy(policy: ConsolidationPolicy): Promise<ConsolidationPolicy> {
  const wire = {
    enabled: policy.enabled,
    min_dust_utxos: policy.minDustUtxos,
    max_fee_rate: policy.maxFeeRate,
    fresh_address: policy.freshAddress,
  }
  if (isTauri()) {
    return camel(
      await tauriInvoke<ConsolidationPolicy>('set_consolidation_policy', { policy: wire })
    ) as ConsolidationPolicy
  }
  return camel(await rpcPost<unknown>('/api/v1/wallet/consolidation/policy', wire)) as ConsolidationPolicy
}

export interface NameRecord {
  name: string
  address: string
  owner: string
  registeredHeight: number
  updatedHeight: number
  registrationTxid: string
  fresh: boolean
}

export interface NameSubmissionResponse {
  txid: string
  accepted: boolean
  relayed: boolean
  name: string
  address: string
}

export async function listNames(): Promise<NameRecord[]> {
  if (isTauri()) {
    return camel(await tauriInvoke<NameRecord[]>('list_names')) as NameRecord[]
  }
  return camel(await rpcGet<unknown[]>('/api/v1/names')) as NameRecord[]
}

export async function resolveName(name: string): Promise<NameRecord> {
  if (isTauri()) {
    return camel(await tauriInvoke<NameRecord>('resolve_name', { name })) as NameRecord
  }
  return camel(
    await rpcGet<unknown>(`/api/v1/names/resolve/${encodeURIComponent(name)}`)
  ) as NameRecord
}

export async function registerName(input: {
  name: string
  address?: string
  passphrase: string
  otpCode?: string
}): Promise<NameSubmissionResponse> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<NameSubmissionResponse>('register_name', {
        name: input.name,
        address: input.address ?? null,
        passphrase: input.passphrase,
        otpCode: input.otpCode ?? null,
      })
    ) as NameSubmissionResponse
  }
  return camel(
    await rpcPost<unknown>('/api/v1/names/register', {
      name: input.name,
      address: input.address ?? null,
      passphrase: input.passphrase,
      otp_code: input.otpCode ?? null,
    })
  ) as NameSubmissionResponse
}

export async function updateName(input: {
  name: string
  address?: string
  passphrase: string
  otpCode?: string
}): Promise<NameSubmissionResponse> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<NameSubmissionResponse>('update_name', {
        name: input.name,
        address: input.address ?? null,
        passphrase: input.passphrase,
        otpCode: input.otpCode ?? null,
      })
    ) as NameSubmissionResponse
  }
  return camel(
    await rpcPost<unknown>('/api/v1/names/update', {
      name: input.name,
      address: input.address ?? null,
      passphrase: input.passphrase,
      otp_code: input.otpCode ?? null,
    })
  ) as NameSubmissionResponse
}

export async function consolidateDust(input: {
  quoteId: string
  passphrase: string
  otpCode?: string
  confirm: boolean
}): Promise<ConsolidationResult> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<ConsolidationResult>('consolidate_dust', {
        quoteId: input.quoteId,
        passphrase: input.passphrase,
        otpCode: input.otpCode ?? null,
        confirm: input.confirm,
      })
    ) as ConsolidationResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/wallet/consolidation', {
      quote_id: input.quoteId,
      passphrase: input.passphrase,
      otp_code: input.otpCode ?? null,
      confirm: input.confirm,
    })
  ) as ConsolidationResult
}

// ─── Generic polling hook ─────────────────────────────────────────────────────

function usePoll<T>(
  fetcher: () => Promise<T>,
  initial: T,
  intervalMs = 5000,
): { data: T; loading: boolean; error: string | null; refresh: () => void } {
  const [data, setData] = useState<T>(initial)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const timerRef = useRef<ReturnType<typeof setInterval> | null>(null)
  const inFlightRef = useRef(false)

  const run = useCallback(async () => {
    if (inFlightRef.current) return
    inFlightRef.current = true
    try {
      const result = await fetcher()
      setData(result)
      setError(null)
    } catch (e) {
      setError(describeError(e, 'Could not reach the node'))
    } finally {
      inFlightRef.current = false
      setLoading(false)
    }
  }, [fetcher])

  useEffect(() => {
    const initial = async () => {
      await run()
    }
    void initial()
    timerRef.current = setInterval(run, intervalMs)
    return () => {
      if (timerRef.current) clearInterval(timerRef.current)
    }
  }, [run, intervalMs])

  return { data, loading, error, refresh: run }
}

// ─── Public hooks ─────────────────────────────────────────────────────────────

/** Poll node info every 10 s. */
export function useNodeInfo(intervalMs = 10_000) {
  return usePoll<NodeInfo | null>(fetchNodeInfo, null, intervalMs)
}

/** Poll recent transactions every 15 s. */
export function useTransactions(limit = 20, intervalMs = 15_000) {
  const fetcher = useCallback(() => fetchTransactions(limit), [limit])
  return usePoll<TxRecord[]>(fetcher, [], intervalMs)
}

export function useActivity(limit = 100, intervalMs = 15_000) {
  const fetcher = useCallback(() => fetchActivity(limit), [limit])
  return usePoll<ActivityItem[]>(fetcher, [], intervalMs)
}

/** Poll torrent sessions every 5 s. */
export function useTorrentSessions(intervalMs = 5_000) {
  return usePoll<TorrentSession[]>(fetchTorrentSessions, [], intervalMs)
}

/** Poll DEX order book every 10 s. */
export function useDexOrders(intervalMs = 10_000) {
  return usePoll<DexOrder[]>(fetchDexOrders, [], intervalMs)
}

/**
 * Live staking status via WebSocket — replaces 5 s polling with instant push.
 * Subscribes to `staking_reward` events on `ws://RPC_BASE/ws`; falls back to
 * polling when WS is unavailable (Tauri or connection failure).
 */
export function useStakingStatus(_intervalMs = 8_000): {
  data: StakingStatus | null
  loading: boolean
  error: string | null
  refresh: () => void
} {
  const [data, setData] = useState<StakingStatus | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const wsRef = useRef<WebSocket | null>(null)
  const reconnectTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const pollTimerRef = useRef<ReturnType<typeof setInterval> | null>(null)
  const mountedRef = useRef(true)

  const refresh = useCallback(async () => {
    try {
      const result = await fetchStakingStatus()
      if (!mountedRef.current) return
      setData(result)
      setError(null)
    } catch (e) {
      if (!mountedRef.current) return
      setError(describeError(e, 'Could not reach the node'))
    } finally {
      if (mountedRef.current) setLoading(false)
    }
  }, [])

  const applyRewardEvent = useCallback(
    (_evData: Record<string, unknown>) => {
      void _evData
      setData(prev => {
        if (!prev) return prev
        return { ...prev, blocksStaked: prev.blocksStaked + 1, lastStakeTime: Math.floor(Date.now() / 1000) }
      })
      refresh()
    },
    [refresh],
  )

  useEffect(() => {
    mountedRef.current = true
    const initial = async () => {
      await refresh()
    }
    void initial()
    if (isTauri()) {
      pollTimerRef.current = setInterval(refresh, _intervalMs)
      return () => {
        mountedRef.current = false
        if (pollTimerRef.current) clearInterval(pollTimerRef.current)
      }
    }
    let closedIntentionally = false
    const getWsUrl = () => `${RPC_BASE.replace(/^http/, 'ws')}/ws`
    const connect = async () => {
      if (closedIntentionally || !mountedRef.current) return
      try {
        const token = await fetchWsToken()
        if (closedIntentionally || !mountedRef.current) return
        const url = token ? `${getWsUrl()}?token=${encodeURIComponent(token)}` : getWsUrl()
        const ws = new WebSocket(url)
        wsRef.current = ws
        ws.onopen = () => {
          try {
            ws.send(JSON.stringify({ subscribe: ['staking_reward'] }))
          } catch {
            /* ignore */
          }
        }
        ws.onmessage = e => {
          try {
            const ev = JSON.parse((e as MessageEvent).data as string)
            const eventType: string | undefined = ev.event ?? ev.type ?? ev.Event
            const payload = ev.data ?? ev.payload ?? ev.Data ?? ev
            const normalized = (eventType ?? '').toLowerCase()
            if (normalized === 'staking_reward' || normalized === 'stakingreward') {
              if (payload && typeof payload === 'object') applyRewardEvent(payload as Record<string, unknown>)
              else refresh()
            }
          } catch {
            /* ignore */
          }
        }
        ws.onclose = () => {
          wsRef.current = null
          if (!closedIntentionally && mountedRef.current) {
            if (!pollTimerRef.current) pollTimerRef.current = setInterval(refresh, _intervalMs)
            reconnectTimerRef.current = setTimeout(() => {
              if (pollTimerRef.current) {
                clearInterval(pollTimerRef.current)
                pollTimerRef.current = null
              }
              connect()
            }, 3000)
          }
        }
      } catch {
        if (!pollTimerRef.current) pollTimerRef.current = setInterval(refresh, _intervalMs)
        reconnectTimerRef.current = setTimeout(connect, 3000)
      }
    }
    connect()
    return () => {
      mountedRef.current = false
      closedIntentionally = true
      if (wsRef.current) {
        try {
          wsRef.current.close()
        } catch {
          /* ignore */
        }
        wsRef.current = null
      }
      if (pollTimerRef.current) clearInterval(pollTimerRef.current)
      if (reconnectTimerRef.current) clearTimeout(reconnectTimerRef.current)
    }
  }, [refresh, _intervalMs, applyRewardEvent])

  return { data, loading, error, refresh }
}

// ─── Torrent actions ──────────────────────────────────────────────────────────

export async function addTorrent(
  source: string,
  sourceType: 'magnet' | 'file',
  walletAddress: string,
  downloadDir?: string | null,
): Promise<{ sessionId: string; infoHash: string; name: string }> {
  if (isTauri()) {
    return camel(
      await tauriInvoke('add_torrent', {
        source,
        sourceType,
        walletAddress,
        downloadDir: downloadDir?.trim() ? downloadDir.trim() : null,
      })
    ) as { sessionId: string; infoHash: string; name: string }
  }
  return camel(
    await rpcPost<unknown>('/api/v1/torrent/add', {
      source,
      source_type: sourceType,
      wallet_address: walletAddress,
    })
  ) as { sessionId: string; infoHash: string; name: string }
}

export async function removeTorrent(id: string): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('remove_torrent', { id })
  }
  await rpcDelete(`/api/v1/torrent/${id}`)
}

export async function retryTorrentIncentivePayment(
  torrentId: string,
): Promise<{ success: boolean; message: string }> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<unknown>('retry_torrent_incentive_payment', { torrentId }),
    ) as { success: boolean; message: string }
  }
  return camel(
    await rpcPost<unknown>(
      `/api/v1/torrent/${encodeURIComponent(torrentId)}/retry-payment`,
      {},
    ),
  ) as { success: boolean; message: string }
}

export async function pauseTorrent(id: string): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('pause_torrent', { id })
  }
  await rpcPost(`/api/v1/torrent/${id}/pause`, {})
}

export async function resumeTorrent(id: string): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('resume_torrent', { id })
  }
  await rpcPost(`/api/v1/torrent/${id}/resume`, {})
}

export async function recheckTorrent(id: string): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('recheck_torrent', { id })
  }
  await rpcPost(`/api/v1/torrent/${id}/recheck`, {})
}

export async function setTorrentFilePriorities(
  id: string,
  priorities: TorrentFilePriority[],
): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('set_torrent_file_priorities', { id, priorities })
  }
  await rpcPost(`/api/v1/torrent/${id}/files`, { priorities })
}

export async function moveTorrent(id: string, downloadDir: string): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('move_torrent', { id, downloadDir })
  }
  await rpcPost(`/api/v1/torrent/${id}/move`, { download_dir: downloadDir })
}

export async function setTorrentSequential(id: string, sequential: boolean): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('set_torrent_sequential', { id, sequential })
  }
  await rpcPost(`/api/v1/torrent/${id}/sequential`, { sequential })
}

export async function setTorrentLimits(
  id: string,
  downloadBytesPerSec: number,
  uploadBytesPerSec: number,
): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('set_torrent_limits', {
      id,
      downloadBytesPerSec,
      uploadBytesPerSec,
    })
  }
  await rpcPost(`/api/v1/torrent/${id}/limits`, {
    download_bytes_per_sec: downloadBytesPerSec,
    upload_bytes_per_sec: uploadBytesPerSec,
  })
}

export async function forceRemoveTorrent(
  id: string,
  passphrase: string,
  otpCode?: string,
): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('force_remove_torrent', {
      id,
      passphrase,
      otpCode: otpCode ?? null,
    })
  }
  await rpcDelete(`/api/v1/torrent/${id}/force`)
}

export async function setTorrentSeeding(enabled: boolean): Promise<TorrentSettings> {
  if (!isTauri()) {
    throw new Error('Inbound seeding is controlled by the daemon command line')
  }
  return camel(await tauriInvoke<TorrentSettings>('set_torrent_seeding', { enabled })) as TorrentSettings
}

// ─── Standalone torrent tools ────────────────────────────────────────────────

export async function createTorrent(input: CreateTorrentRequest): Promise<CreateTorrentResult> {
  if (!isTauri()) {
    throw new Error('Torrent creation is available in the desktop app')
  }
  return camel(
    await tauriInvoke<CreateTorrentResult>('create_torrent', {
      source: input.source,
      announce: input.announce,
      announceList: input.announceList,
      output: input.output,
      pieceLength: input.pieceLength ?? null,
      private: input.private ?? false,
    })
  ) as CreateTorrentResult
}

export async function adoptTorrent(
  torrentPath: string,
  downloadDir?: string | null
): Promise<AdoptTorrentResult> {
  if (!isTauri()) {
    throw new Error('Torrent adoption is available in the desktop app')
  }
  return camel(
    await tauriInvoke<AdoptTorrentResult>('adopt_torrent', {
      torrentPath,
      downloadDir: downloadDir?.trim() ? downloadDir.trim() : null,
    })
  ) as AdoptTorrentResult
}

export async function migrateTorrent(
  torrentPath: string,
  sourceDir: string,
  downloadDir?: string | null
): Promise<MigrateTorrentResult> {
  if (!isTauri()) {
    throw new Error('Torrent migration is available in the desktop app')
  }
  return camel(
    await tauriInvoke<MigrateTorrentResult>('migrate_partial_torrent', {
      torrentPath,
      sourceDir,
      downloadDir: downloadDir?.trim() ? downloadDir.trim() : null,
    })
  ) as MigrateTorrentResult
}

export async function getLocalTrackerStatus(): Promise<LocalTrackerStatus> {
  if (!isTauri()) {
    throw new Error('The local tracker is available in the desktop app')
  }
  return camel(await tauriInvoke<LocalTrackerStatus>('get_tracker_status')) as LocalTrackerStatus
}

export async function startLocalTracker(bindAddress: string): Promise<LocalTrackerStatus> {
  if (!isTauri()) {
    throw new Error('The local tracker is available in the desktop app')
  }
  return camel(
    await tauriInvoke<LocalTrackerStatus>('start_tracker', { bindAddress })
  ) as LocalTrackerStatus
}

export async function stopLocalTracker(): Promise<LocalTrackerStatus> {
  if (!isTauri()) {
    throw new Error('The local tracker is available in the desktop app')
  }
  return camel(await tauriInvoke<LocalTrackerStatus>('stop_tracker')) as LocalTrackerStatus
}

export function useLocalTracker(intervalMs = 5_000) {
  const fetcher = useCallback(() => getLocalTrackerStatus(), [])
  return usePoll<LocalTrackerStatus | null>(fetcher, null, intervalMs)
}

// ─── DEX actions ─────────────────────────────────────────────────────────────

export async function placeDexOrder(req: {
  makerAddress: string
  makerBtcAddress?: string
  offerAmountSatoshis: number
  offerAsset: string
  requestAmountSatoshis: number
  requestAsset: string
  expirySecs: number
  passphrase: string
  otpCode?: string
}): Promise<{ orderId: string; htlcAddress: string | null; hashLock: string }> {
  const args = {
      maker_address: req.makerAddress,
      maker_btc_address: req.makerBtcAddress ?? null,
      offer_amount_satoshis: req.offerAmountSatoshis,
      offer_asset: req.offerAsset,
      request_amount_satoshis: req.requestAmountSatoshis,
      request_asset: req.requestAsset,
      expiry_secs: req.expirySecs,
      passphrase: req.passphrase,
      otp_code: req.otpCode ?? null,
  }
  return camel(isTauri() ? await tauriInvoke('place_dex_order', { args }) : await rpcPost('/api/v1/dex/order', args))
}

export async function cancelDexOrder(id: string): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('cancel_dex_order', { orderId: id })
  }
  await rpcDelete(`/api/v1/dex/order/${id}`)
}

// ─── Swap lifecycle actions ───────────────────────────────────────────────────

export interface MatchOrderResult {
  orderId: string
  makerAddress: string
  makerPqAddress?: string
  takerPqAddress?: string
  vtrAmount: number
  targetAsset: string
  targetAmount: number
  hashLock: string
  expiry: number
  fundingTxid: string
  makerBtcAddress?: string
  takerAddress?: string
}

export interface SwapActionResult {
  orderId: string
  txid: string
  status: string
}

/** The maker locks VTR for the taker's recipient keys. */
export async function matchDexOrder(req: {
  orderId: string
  takerAddress: string
  takerPqAddress: string
  passphrase: string
  otpCode?: string
}): Promise<MatchOrderResult> {
  if (isTauri()) {
    return camel(await tauriInvoke<MatchOrderResult>('match_dex_order', req)) as MatchOrderResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/dex/match', {
      order_id: req.orderId,
      taker_address: req.takerAddress,
      taker_pq_address: req.takerPqAddress,
      passphrase: req.passphrase,
      otp_code: req.otpCode ?? null,
    })
  ) as MatchOrderResult
}

export interface ImportSwapMatchRequest {
  orderId: string
  makerAddress: string
  takerAddress: string
  makerPqAddress: string
  takerPqAddress: string
  vtrAmount: number
  targetAsset: string
  targetAmount: number
  hashLock: string
  expiry: number
  fundingTxid: string
  makerBtcAddress?: string
  passphrase: string
  otpCode?: string
}

/** Import the maker's match response on the taker's own node. */
export async function importSwapMatch(req: ImportSwapMatchRequest): Promise<MatchOrderResult> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<MatchOrderResult>('import_swap_match', { args: req })
    ) as MatchOrderResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/swap/import-match', {
      order_id: req.orderId,
      maker_address: req.makerAddress,
      taker_address: req.takerAddress,
      maker_pq_address: req.makerPqAddress,
      taker_pq_address: req.takerPqAddress,
      vtr_amount: req.vtrAmount,
      target_asset: req.targetAsset,
      target_amount: req.targetAmount,
      hash_lock: req.hashLock,
      expiry: req.expiry,
      funding_txid: req.fundingTxid,
      maker_btc_address: req.makerBtcAddress ?? null,
      passphrase: req.passphrase,
      otp_code: req.otpCode ?? null,
    })
  ) as MatchOrderResult
}

export interface BtcFundingInfo {
  txid: string
  refundAddress: string
  amountSatoshis: number
  expiry: number
}

export interface ImportSwapBtcFundingRequest {
  orderId: string
  btcFundingTxid: string
  btcRefundAddress: string
  btcExpiry: number
  passphrase: string
  otpCode?: string
}

export interface ImportSwapBtcFundingResult {
  orderId: string
  btcFunding: BtcFundingInfo
  status: string
}

/** Import the taker's confirmed BTC funding terms on the maker's own node. */
export async function importSwapBtcFunding(
  req: ImportSwapBtcFundingRequest,
): Promise<ImportSwapBtcFundingResult> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<ImportSwapBtcFundingResult>('import_swap_btc_funding', { args: req })
    ) as ImportSwapBtcFundingResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/swap/import-btc-funding', {
      order_id: req.orderId,
      btc_funding_txid: req.btcFundingTxid,
      btc_refund_address: req.btcRefundAddress,
      btc_expiry: req.btcExpiry,
      passphrase: req.passphrase,
      otp_code: req.otpCode ?? null,
    }, RPC_VERIFY_TIMEOUT_MS)
  ) as ImportSwapBtcFundingResult
}

/** Fund the BTC side of the HTLC as the taker. */
export async function btcFund(req: {
  orderId: string
  btcRefundAddress: string
  passphrase: string
  otpCode?: string
}): Promise<SwapActionResult> {
  if (isTauri()) {
    return camel(await tauriInvoke<SwapActionResult>('btc_fund', req)) as SwapActionResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/swap/btc-fund', {
      order_id: req.orderId,
      btc_refund_address: req.btcRefundAddress,
      passphrase: req.passphrase,
      otp_code: req.otpCode ?? null,
    })
  ) as SwapActionResult
}

/** Claim VTR by revealing the preimage (taker). Signs with the wallet key. */
export async function vtrClaim(req: {
  orderId: string
  preimage: string
  passphrase: string
  otpCode?: string
}): Promise<SwapActionResult> {
  if (isTauri()) {
    return camel(await tauriInvoke<SwapActionResult>('vtr_claim', req)) as SwapActionResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/swap/vtr-claim', {
      order_id: req.orderId,
      preimage: req.preimage,
      passphrase: req.passphrase,
      otp_code: req.otpCode,
    })
  ) as SwapActionResult
}

/** Claim BTC using the revealed preimage (maker). */
export async function btcClaim(
  orderId: string,
  passphrase: string,
  otpCode?: string
): Promise<SwapActionResult> {
  if (isTauri()) {
    return camel(await tauriInvoke<SwapActionResult>('btc_claim', { orderId, passphrase, otpCode })) as SwapActionResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/swap/btc-claim', {
      order_id: orderId,
      passphrase,
      otp_code: otpCode ?? null,
    }, RPC_VERIFY_TIMEOUT_MS)
  ) as SwapActionResult
}

/** Refund either side after expiry. */
export async function swapRefund(
  orderId: string,
  leg: 'vtr' | 'btc',
  passphrase: string,
  otpCode?: string
): Promise<SwapActionResult> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<SwapActionResult>('swap_refund', {
        orderId,
        leg,
        passphrase,
        otpCode: otpCode ?? null,
      })
    ) as SwapActionResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/swap/refund', {
      order_id: orderId,
      leg,
      passphrase,
      otp_code: otpCode ?? null,
    })
  ) as SwapActionResult
}

export interface SwapChainStatus {
  orderId: string
  btcReconciled: boolean
  btcClaimRecorded?: boolean
  btc: BtcChainStatus | null
  btcFunding?: BtcFundingInfo | null
  vtr: {
    tipHash: string
    tipHeight: number
    state: string
    funding: { txid: string; blockHash: string; height: number; confirmations: number } | null
    spend: { txid: string; blockHash: string; height: number; confirmations: number } | null
    pendingSpendTxid: string | null
    reorgCount: number
  }
}

export interface VtrRefundHistory {
  orderId: string
  versions: { txid: string; replacesTxid: string | null; totalFeeSatoshis: number; approvedAt: number | null }[]
}

export async function getVtrRefundHistory(orderId: string): Promise<VtrRefundHistory> {
  return camel(isTauri()
    ? await tauriInvoke<unknown>('get_vtr_refund_history', { orderId })
    : await rpcGet<unknown>(`/api/v1/swap/${encodeURIComponent(orderId)}/vtr-refund-history`)) as VtrRefundHistory
}

export async function bumpVtrRefund(
  orderId: string,
  replacesTxid: string,
  totalFeeSatoshis: number,
  passphrase: string,
  otpCode?: string,
): Promise<SwapActionResult> {
  const req = {
    order_id: orderId,
    replaces_txid: replacesTxid,
    total_fee_satoshis: totalFeeSatoshis,
    approve: true,
    passphrase,
    otp_code: otpCode || null,
  }
  return camel(isTauri()
    ? await tauriInvoke<unknown>('bump_vtr_refund', { req })
    : await rpcPost<unknown>('/api/v1/swap/vtr-refund-bump', req)) as SwapActionResult
}

export interface BtcChainStatus {
  network: string
  observedAt: number
  tipHash: string
  tipHeight: number
  scanStart: number
  state: string
  funding: { txid: string; blockHash: string; height: number; confirmations: number } | null
  spend: { txid: string; blockHash: string; height: number; confirmations: number } | null
  reorgCount: number
}

export async function reconcileBtcSwap(orderId: string): Promise<BtcChainStatus> {
  const result = isTauri()
    ? await tauriInvoke<unknown>('reconcile_btc_swap', { orderId })
    : await rpcPost<unknown>('/api/v1/swap/btc-reconcile', { order_id: orderId }, RPC_VERIFY_TIMEOUT_MS)
  return camel(result) as BtcChainStatus
}

export async function getSwapStatus(orderId: string): Promise<SwapChainStatus> {
  const result = isTauri()
    ? await tauriInvoke<unknown>('get_swap_status', { orderId })
    : await rpcGet<unknown>(`/api/v1/swap/${encodeURIComponent(orderId)}/status`)
  return camel(result) as SwapChainStatus
}

// ─── Staking actions ──────────────────────────────────────────────────────────

/** Start staking on the given address. */
export async function startStaking(
  address: string,
  stakingWif?: string,
  stakingPqSeed?: string,
): Promise<{ owned?: boolean; warning?: string | null } | void> {
  if (isTauri()) {
    return camel(await tauriInvoke<unknown>('start_staking', {
      address,
      stakingWif: stakingWif ?? null,
      stakingPqSeed: stakingPqSeed ?? null,
    })) as {
      owned?: boolean
      warning?: string | null
    }
  }
  if (stakingPqSeed) throw new Error('PQ cold staking requires the desktop app')
  return rpcPost<{ owned?: boolean; warning?: string | null }>('/api/v1/staking/start', {
    address,
    passphrase: '',
    staking_wif: stakingWif ?? null,
  })
}

/** Stop staking. */
export async function stopStaking(): Promise<void> {
  if (isTauri()) {
    return tauriInvoke('stop_staking')
  }
  await rpcPost('/api/v1/staking/stop', {})
}

// ─── Legacy Claim actions ─────────────────────────────────────────────────────

/** Check the claimable balance for a legacy address. */
export async function checkLegacyClaim(legacyAddress: string): Promise<ClaimCheckResult> {
  if (isTauri()) {
    return camel(await tauriInvoke<ClaimCheckResult>('check_legacy_claim', { legacyAddress })) as ClaimCheckResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/claim/check', { legacy_address: legacyAddress })
  ) as ClaimCheckResult
}

/** Submit a legacy claim transaction. */
export async function submitLegacyClaim(
  wifPrivateKey: string,
  recipientAddress: string,
): Promise<ClaimSubmitResult> {
  if (isTauri()) {
    return camel(await tauriInvoke<ClaimSubmitResult>('submit_legacy_claim', {
      wifPrivateKey,
      recipientAddress,
    })) as ClaimSubmitResult
  }
  return camel(
    await rpcPost<unknown>('/api/v1/claim/submit', {
      wif_private_key: wifPrivateKey,
      recipient_address: recipientAddress,
    })
  ) as ClaimSubmitResult
}

// ─── Earnings summary ────────────────────────────────────────────────────────

export interface EarningsSummary {
  window: string
  staking: { rewardsSats: number; blocks: number }
  torrents: {
    earnedSats: number
    paidSats: number
    sessions: number
    uploadedBytes: number
    downloadedBytes: number
    failedSessions: number
  }
  swaps: { completed: number; open: number }
  totalEarnedSats: number
  asOfHeight: number
}

/** Unified earnings: staking rewards + torrent incentives + swap activity. */
export async function getEarningsSummary(window = '30d'): Promise<EarningsSummary> {
  if (isTauri()) {
    return camel(await tauriInvoke<EarningsSummary>('get_earnings_summary', { window })) as EarningsSummary
  }
  return camel(
    await rpcGet<unknown>(`/api/v1/earnings/summary?window=${encodeURIComponent(window)}`)
  ) as EarningsSummary
}

export interface WalletStatementTransaction {
  txid: string
  blockHeight: number
  timestamp: number
  date: string
  confirmations: number
  direction: 'in' | 'out' | string
  category: string
  amountSats: number
  amountVtr: string
  feeSats: number
  feeVtr: string
  netSats: number
  counterparty?: string | null
  note?: string | null
}

export interface WalletStatement {
  from: number | null
  to: number | null
  asOfHeight: number
  asOfTimestamp: number
  scanFromHeight: number
  historyTruncated: boolean
  openingBalanceSats: number
  closingBalanceSats: number
  totalInSats: number
  totalOutSats: number
  totalFeesSats: number
  earnings: EarningsSummary
  transactions: WalletStatementTransaction[]
}

/** Period statement summary and date-ranged transaction rows. */
export async function getWalletStatement(params: {
  from?: number
  to?: number
  includeNotes?: boolean
} = {}): Promise<WalletStatement> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<WalletStatement>('get_wallet_statement', {
        from: params.from ?? null,
        to: params.to ?? null,
        includeNotes: params.includeNotes ?? false,
      })
    ) as WalletStatement
  }
  const query = new URLSearchParams()
  if (params.from != null) query.set('from', String(params.from))
  if (params.to != null) query.set('to', String(params.to))
  if (params.includeNotes) query.set('include_notes', '1')
  const suffix = query.toString() ? `?${query.toString()}` : ''
  return camel(await rpcGet<unknown>(`/api/v1/wallet/statement${suffix}`)) as WalletStatement
}

/** Backend-rendered deterministic statement export (CSV or JSON). */
export async function exportWalletStatement(params: {
  from?: number
  to?: number
  includeNotes?: boolean
  format: 'csv' | 'json'
}): Promise<string> {
  if (isTauri()) {
    return tauriInvoke<string>('export_wallet_statement', {
      from: params.from ?? null,
      to: params.to ?? null,
      includeNotes: params.includeNotes ?? false,
      format: params.format,
    })
  }
  const query = new URLSearchParams()
  if (params.from != null) query.set('from', String(params.from))
  if (params.to != null) query.set('to', String(params.to))
  if (params.includeNotes) query.set('include_notes', '1')
  query.set('format', params.format)
  return rpcGetText(`/api/v1/wallet/statement?${query.toString()}`)
}

// ─── Payment requests ─────────────────────────────────────────────────────────

export interface PaymentRequest {
  address: string
  uri: string
}

/** Build a VTR payment URI (receive QR / invoice). */
export async function createPaymentRequest(req: {
  amountSats?: number
  label?: string
  message?: string
  address?: string
}): Promise<PaymentRequest> {
  if (isTauri()) {
    return camel(await tauriInvoke<PaymentRequest>('create_payment_request', req)) as PaymentRequest
  }
  return camel(
    await rpcPost<unknown>('/api/v1/wallet/payment-request', {
      amount_sats: req.amountSats,
      label: req.label,
      message: req.message,
      address: req.address,
    })
  ) as PaymentRequest
}

export interface StoredPaymentRequest {
  id: string
  address: string
  amountSats: number | null
  label: string | null
  message: string | null
  createdAt: number
  expiresAt: number
  status: 'pending' | 'paid' | 'underpaid' | 'overpaid' | 'expired'
  matchedTxid: string | null
  receivedSats: number
}

export interface ParsedPaymentUri {
  address: string
  amountSats: number | null
  label: string | null
  message: string | null
  req: string | null
}

export async function parsePaymentUri(uri: string): Promise<ParsedPaymentUri> {
  if (isTauri()) {
    return camel(await tauriInvoke<unknown>('parse_payment_uri', { uri })) as ParsedPaymentUri
  }
  return camel(await rpcPost<unknown>('/api/v1/wallet/payment-uri/parse', { uri })) as ParsedPaymentUri
}

export async function listPaymentRequests(): Promise<StoredPaymentRequest[]> {
  if (isTauri()) {
    return camel(await tauriInvoke<unknown>('list_payment_requests')) as StoredPaymentRequest[]
  }
  return camel(await rpcGet<unknown>('/api/v1/wallet/payment-requests')) as StoredPaymentRequest[]
}

// ─── Cold staking (P2CS) ──────────────────────────────────────────────────────

export interface ColdStakeKeys {
  scriptPubkey: string
  scriptHash: string
  stakingWif: string
  spendingKeyFile: string
  stakingAddress: string
  spendingAddress: string
  locktime: number
}

export interface PqColdStakeKeys {
  scriptPubkey: string
  scriptHash: string
  hasStakingKey: boolean
  stakingSeed?: string
  spendingKeyFile?: string
  stakingAddress: string
  spendingAddress: string
  locktime: number
  label?: string
  createdAt: number
}

/** Generate a P2CS cold-staking key pair (stateless; spending key not stored). */
export async function createColdStake(
  locktime = 0,
  spendingKeyPassphrase = '',
  exportPath?: string
): Promise<ColdStakeKeys> {
  if (isTauri()) {
    return camel(
      await tauriInvoke<ColdStakeKeys>('create_cold_stake', {
        locktime,
        spendingKeyPassphrase,
        exportPath: exportPath ?? null,
      })
    ) as ColdStakeKeys
  }
  return camel(
    await rpcPost<unknown>('/api/v1/wallet/cold-stake', {
      locktime,
      spending_key_passphrase: spendingKeyPassphrase,
      export_path: exportPath ?? null,
    })
  ) as ColdStakeKeys
}

/** Fund a P2CS script generated by this session. */
export async function fundColdStake(
  scriptPubkey: string,
  amountSatoshis: number,
  passphrase = '',
  otpCode?: string,
): Promise<string> {
  if (isTauri()) {
    return tauriInvoke<string>('fund_cold_stake', { scriptPubkey, amountSatoshis, passphrase, otpCode: otpCode || null })
  }
  const result = await rpcPost<{ txid: string }>('/api/v1/wallet/fund-cold-stake', {
    script_pubkey: scriptPubkey,
    amount_satoshis: amountSatoshis,
    passphrase,
    otp_code: otpCode || null,
  })
  return result.txid
}

// ─── PQ cold staking (P2PQCS) ────────────────────────────────────────────────

/** Generate a P2PQCS key pair. Tauri-only: the web RPC wallet is ECDSA. */
export async function createPqColdStake(
  locktime = 0,
  spendingKeyPassphrase = '',
  label?: string,
  exportPath?: string,
): Promise<PqColdStakeKeys> {
  if (!isTauri()) throw new Error('PQ cold staking requires the desktop app')
  return camel(
    await tauriInvoke<PqColdStakeKeys>('create_pq_cold_stake', {
      locktime,
      label: label ?? null,
      spendingKeyPassphrase,
      exportPath: exportPath ?? null,
    })
  ) as PqColdStakeKeys
}

/** Import a PQ spending-key file. Tauri-only. */
export async function importPqColdStake(
  spendingKeyPath: string,
  spendingKeyPassphrase: string,
  label?: string,
): Promise<PqColdStakeKeys> {
  if (!isTauri()) throw new Error('PQ cold staking requires the desktop app')
  return camel(
    await tauriInvoke<PqColdStakeKeys>('import_pq_cold_stake', {
      spendingKeyPath,
      spendingKeyPassphrase,
      label: label ?? null,
    })
  ) as PqColdStakeKeys
}

/** List the wallet's stored PQ cold-stake contracts. Tauri-only. */
export async function getPqColdStakeContracts(): Promise<PqColdStakeKeys[]> {
  if (!isTauri()) throw new Error('PQ cold staking requires the desktop app')
  return camel(
    await tauriInvoke<PqColdStakeKeys[]>('get_pq_cold_stake_contracts')
  ) as PqColdStakeKeys[]
}

/** Reveal the hot-key package for one stored PQ contract. Tauri-only. */
export async function revealPqColdStakePackage(
  scriptPubkey: string,
): Promise<PqColdStakeKeys> {
  if (!isTauri()) throw new Error('PQ cold staking requires the desktop app')
  return camel(
    await tauriInvoke<PqColdStakeKeys>('reveal_pq_cold_stake_package', {
      scriptPubkey,
    })
  ) as PqColdStakeKeys
}

/** Fund a P2PQCS script. Tauri-only. */
export async function fundPqColdStake(
  scriptPubkey: string,
  amountSatoshis: number,
  passphrase = '',
  otpCode?: string,
): Promise<string> {
  if (!isTauri()) throw new Error('PQ cold staking requires the desktop app')
  return tauriInvoke<string>('fund_pq_cold_stake', {
    scriptPubkey,
    amountSatoshis,
    passphrase,
    otpCode: otpCode || null,
  })
}

/** A reviewed P2PQCS withdrawal quote. Tauri-only. */
export interface PqColdStakeSpendQuote {
  quoteId: string
  utxoTxid: string
  utxoVout: number
  availableSatoshis: number
  amountSatoshis: number
  feeSatoshis: number
  changeSatoshis: number
  changeAddress: string | null
  lockTime: number
  network: string
}

/** Build a P2PQCS withdrawal quote from the contract's largest UTXO. Tauri-only. */
export async function quotePqColdStakeSpend(
  scriptPubkey: string,
  toAddress: string,
  amountSatoshis: number,
  feeSatoshis: number,
  changeAddress?: string,
): Promise<PqColdStakeSpendQuote> {
  if (!isTauri()) throw new Error('PQ cold-stake withdrawal requires the desktop app')
  return camel(
    await tauriInvoke<PqColdStakeSpendQuote>('quote_pq_cold_stake_spend', {
      scriptPubkey,
      toAddress,
      amountSatoshis,
      feeSatoshis,
      changeAddress: changeAddress || null,
    })
  ) as PqColdStakeSpendQuote
}

/** Sign and broadcast a reviewed P2PQCS withdrawal. Tauri-only. */
export async function spendPqColdStake(
  quoteId: string,
  spendingKeyPath: string,
  spendingKeyPassphrase: string,
): Promise<string> {
  if (!isTauri()) throw new Error('PQ cold-stake withdrawal requires the desktop app')
  return tauriInvoke<string>('spend_pq_cold_stake', {
    quoteId,
    spendingKeyPath,
    spendingKeyPassphrase,
  })
}

/** Last desktop testnet reset notice. Tauri-only. */
export interface TestnetResetNotice {
  archived_at: number
  backup: string
  epoch: string
}

export async function testnetResetNotice(): Promise<TestnetResetNotice | null> {
  if (!isTauri()) return null
  return tauriInvoke<TestnetResetNotice | null>('testnet_reset_notice')
}

/** Public-testnet faucet status. Tauri-only. */
export interface TestnetFaucetStatus {
  enabled: boolean
  drip_satoshis: number
  address_cooldown_secs: number
  ip_cooldown_secs: number
  global_limit: number
  global_remaining: number
}

/** Public-testnet faucet claim result. Tauri-only. */
export interface TestnetFaucetClaim {
  address: string
  amount_satoshis: number
  txid: string
  block_height: number
  cooldown_secs: number
}

export async function testnetFaucetStatus(faucetUrl: string): Promise<TestnetFaucetStatus> {
  if (!isTauri()) throw new Error('Testnet faucet requires the desktop app')
  return tauriInvoke<TestnetFaucetStatus>('testnet_faucet_status', { faucetUrl })
}

export async function requestTestnetFaucet(
  faucetUrl: string,
  address: string,
): Promise<TestnetFaucetClaim> {
  if (!isTauri()) throw new Error('Testnet faucet requires the desktop app')
  return tauriInvoke<TestnetFaucetClaim>('request_testnet_faucet', { faucetUrl, address })
}

// ─── Governance ──────────────────────────────────────────────────────────────

export interface GovernanceParams {
  posAnnualRateBps: number
  rewardAgeCap: number
  maxStakeAge: number
  minStakeAge: number
  minStakeAmount: number
  targetBlockTime: number
}

export interface GovernanceProposal {
  id: string
  param: string
  newValue: number
  activationHeight: number
  votingEnd: number
  createdHeight: number
  yes: number
  no: number
  abstain: number
  decided: boolean
  passed: boolean
}

export async function getGovernanceParams(): Promise<GovernanceParams> {
  if (isTauri()) return camel(await tauriInvoke<GovernanceParams>('get_governance_params')) as GovernanceParams
  return camel(await rpcGet<unknown>('/api/v1/governance/params')) as GovernanceParams
}

export async function getGovernanceProposals(): Promise<{ tipHeight: number; proposals: GovernanceProposal[] }> {
  if (isTauri()) return camel(await tauriInvoke('get_governance_proposals')) as { tipHeight: number; proposals: GovernanceProposal[] }
  return camel(await rpcGet<unknown>('/api/v1/governance/proposals')) as { tipHeight: number; proposals: GovernanceProposal[] }
}

export interface WalletUtxo {
  txid: string
  vout: number
  valueSatoshis: number
  blockHeight: number
  blockTimestamp: number
  expiryHeight?: number
  blocksUntilExpiry?: number
}

export async function getWalletUtxos(): Promise<WalletUtxo[]> {
  if (isTauri()) {
    const response = camel(await tauriInvoke('get_wallet_utxos', { address: null })) as {
      utxos?: WalletUtxo[]
    }
    return response.utxos ?? []
  }
  const response = camel(await rpcGet<unknown>('/api/v1/wallet/utxos')) as {
    utxos?: WalletUtxo[]
  }
  return response.utxos ?? []
}

export async function submitGovernanceProposal(input: {
  param: string
  newValue: number
  votingBlocks: number
  activationDelayBlocks: number
  passphrase: string
  otpCode?: string
}): Promise<{ txid: string; proposalId: string; votingEnd: number; activationHeight: number; depositSatoshis: number }> {
  if (isTauri()) {
    return camel(await tauriInvoke('submit_governance_proposal', {
      param: input.param,
      newValue: input.newValue,
      votingBlocks: input.votingBlocks,
      activationDelayBlocks: input.activationDelayBlocks,
      passphrase: input.passphrase,
      otpCode: input.otpCode ?? null,
    })) as { txid: string; proposalId: string; votingEnd: number; activationHeight: number; depositSatoshis: number }
  }
  return camel(await rpcPost<unknown>('/api/v1/governance/propose', input)) as { txid: string; proposalId: string; votingEnd: number; activationHeight: number; depositSatoshis: number }
}

export async function submitGovernanceVote(input: {
  proposalId: string
  choice: 'yes' | 'no' | 'abstain'
  passphrase: string
  otpCode?: string
}): Promise<{ txid: string; proposalId: string; choice: string }> {
  if (isTauri()) return camel(await tauriInvoke('submit_governance_vote', input)) as { txid: string; proposalId: string; choice: string }
  return camel(await rpcPost<unknown>('/api/v1/governance/vote', input)) as { txid: string; proposalId: string; choice: string }
}

/** Vote a P2PQCS contract from its cold spending-key file. Tauri-only. */
export async function submitPqcsGovernanceVote(input: {
  proposalId: string
  choice: 'yes' | 'no' | 'abstain'
  passphrase: string
  otpCode?: string
  spendingKeyPath: string
  spendingKeyPassphrase: string
}): Promise<{ txid: string; proposalId: string; choice: string }> {
  if (!isTauri()) throw new Error('PQ cold-stake voting requires the desktop app')
  return camel(
    await tauriInvoke('submit_pqcs_governance_vote', input)
  ) as { txid: string; proposalId: string; choice: string }
}

// ─── Swap deadlines ───────────────────────────────────────────────────────────

export interface SwapDeadline {
  orderId: string
  status: string
  btcExpiry: number
  secondsRemaining: number
  atRisk: boolean
}

export async function getSwapDeadlines(): Promise<SwapDeadline[]> {
  if (isTauri()) return camel(await tauriInvoke<SwapDeadline[]>('get_swap_deadlines')) as SwapDeadline[]
  return camel(
    await rpcGet<unknown>('/api/v1/swap/deadlines'),
  ).deadlines as SwapDeadline[]
}
