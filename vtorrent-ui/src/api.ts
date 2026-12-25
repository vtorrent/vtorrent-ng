// Shared RPC client for browser (non-Tauri) mode.
//
// Every hook previously re-implemented RPC_BASE, Tauri detection, auth
// headers, and snake→camel normalization — with drift (useBtc bypassed the
// auth headers entirely). This module is the single source of truth.

/** Optional RPC API key for browser (non-Tauri) mode. */
export function getRpcApiKey(): string | null {
  if (isTauri()) return null
  try {
    return window.localStorage.getItem('vtorrent.rpc_api_key')
  } catch {
    return null
  }
}

export function authHeaders(): Record<string, string> {
  const key = getRpcApiKey()
  return key ? { 'X-API-Key': key } : {}
}

// ─── Tauri detection ──────────────────────────────────────────────────────────

export function isTauri(): boolean {
  return typeof (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ !== 'undefined'
}

export async function tauriInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import('@tauri-apps/api/core')
  return invoke<T>(cmd, args)
}

/** Read a user-selected file as base64 without overflowing the call stack. */
export async function fileToBase64(file: File): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer())
  let binary = ''
  const chunk = 0x8000
  for (let offset = 0; offset < bytes.length; offset += chunk) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + chunk))
  }
  return btoa(binary)
}

/** Render a Tauri command rejection without hiding the backend message. */
export function formatInvokeError(error: unknown, fallback: string): string {
  if (typeof error === 'string' && error.trim()) return error
  if (error && typeof error === 'object') {
    const record = error as Record<string, unknown>
    if (typeof record.message === 'string' && record.message.trim()) return record.message
    if (typeof record.type === 'string' && record.type.trim()) return record.type
  }
  if (error instanceof Error && error.message.trim()) return error.message
  return fallback
}

/**
 * Transport failures the browser throws when the node is unreachable. These
 * are not actionable for a user, and "Failed to fetch" says nothing about what
 * to do, so they are replaced with guidance.
 */
const TRANSPORT_ERROR = /failed to fetch|networkerror|load failed|fetch failed|econnrefused|econnreset|network request failed/i

/**
 * Render a fetch rejection for display. Keeps messages that explain the actual
 * failure and replaces transport noise with something the user can act on.
 */
export function describeError(error: unknown, fallback: string): string {
  const message = formatInvokeError(error, '')
  if (!message.trim()) return fallback
  if (TRANSPORT_ERROR.test(message)) {
    return 'Cannot reach the node. Check that it is running, then try again.'
  }
  return message
}

export type BtcRecoveryKind = 'pending_repair' | 'assisted_recovery' | 'missing_state'

const BTC_RECOVERY_TYPES: Record<string, BtcRecoveryKind> = {
  BtcRepairPending: 'pending_repair',
  BtcAssistedRecovery: 'assisted_recovery',
  BtcStateMissing: 'missing_state',
}

/**
 * Classify a rejected start_node/unlock call so the UI can offer BTC repair
 * instead of treating the node failure as a passphrase problem.
 */
export function btcRecoveryKind(error: unknown): BtcRecoveryKind | null {
  const seen = new Set<unknown>()
  let current = error
  while (current && typeof current === 'object' && !seen.has(current)) {
    seen.add(current)
    const record = current as Record<string, unknown>
    const type = record.type
    if (
      typeof type === 'string' &&
      Object.prototype.hasOwnProperty.call(BTC_RECOVERY_TYPES, type)
    ) {
      return BTC_RECOVERY_TYPES[type]
    }
    current = (current as { cause?: unknown }).cause
  }
  return null
}

// ─── Generic fetch helpers ─────────────────────────────────────────────────────

/**
 * How long a single RPC request may take before it is abandoned.
 *
 * Without a bound, a hung or wedged daemon leaves every poll pending forever:
 * the UI shows a spinner and no error, and nothing recovers until the browser
 * gives up minutes later. Local RPC answers in milliseconds, so 15 s is already
 * generous.
 */
export const RPC_TIMEOUT_MS = 15_000
/**
 * BTC verification and swap reconciliation can take up to 120 s, plus peer
 * resolution (up to 10 s) and response overhead before the node replies.
 */
export const RPC_VERIFY_TIMEOUT_MS = 150_000

export function isRpcTimeout(error: unknown): boolean {
  return error instanceof Error && error.name === 'RpcTimeoutError'
}

async function fetchWithTimeout(
  input: string,
  init: RequestInit = {},
  timeoutMs = RPC_TIMEOUT_MS,
): Promise<Response> {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), timeoutMs)
  try {
    return await fetch(input, { ...init, signal: controller.signal })
  } catch (error) {
    if (controller.signal.aborted) {
      const seconds = Math.round(timeoutMs / 1000)
      // Attach the cause manually: the TS lib target here predates
      // `new Error(msg, { cause })`, but the lint rule wants the chain kept.
      const timeout = new Error(
        `The node did not answer within ${seconds}s. Check that it is running, then try again.`
      )
      timeout.name = 'RpcTimeoutError'
      ;(timeout as Error & { cause?: unknown }).cause = error
      throw timeout
    }
    throw error
  } finally {
    clearTimeout(timer)
  }
}

export async function rpcGet<T>(path: string, timeoutMs = RPC_TIMEOUT_MS): Promise<T> {
  const res = await fetchWithTimeout(`${RPC_BASE}${path}`, { headers: authHeaders() }, timeoutMs)
  if (!res.ok) throw new Error(`RPC ${path} → ${res.status}`)
  return res.json() as Promise<T>
}

export async function rpcGetText(path: string, timeoutMs = RPC_TIMEOUT_MS): Promise<string> {
  const res = await fetchWithTimeout(`${RPC_BASE}${path}`, { headers: authHeaders() }, timeoutMs)
  if (!res.ok) throw new Error(`RPC ${path} → ${res.status}`)
  return res.text()
}

export async function rpcPost<T>(
  path: string,
  body: unknown,
  timeoutMs = RPC_TIMEOUT_MS,
): Promise<T> {
  const res = await fetchWithTimeout(`${RPC_BASE}${path}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
  }, timeoutMs)
  if (!res.ok) {
    let msg = `RPC POST ${path} → ${res.status}`
    try {
      const err = await res.json()
      if (typeof err.message === 'string') msg = err.message
      else if (typeof err.error === 'string') msg = err.error
    } catch { /* ignore */ }
    throw new Error(msg)
  }
  return res.json() as Promise<T>
}

export async function rpcDelete<T>(path: string): Promise<T> {
  const res = await fetchWithTimeout(`${RPC_BASE}${path}`, {
    method: 'DELETE',
    headers: authHeaders(),
  })
  if (!res.ok) throw new Error(`RPC DELETE ${path} → ${res.status}`)
  return res.json() as Promise<T>
}

// ─── Snake → camel key normaliser (deep) ─────────────────────────────────────

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function camel(obj: any): any {
  if (Array.isArray(obj)) return obj.map(camel)
  if (obj && typeof obj === 'object') {
    return Object.fromEntries(
      Object.entries(obj).map(([k, v]) => [
        k.replace(/_([a-z])/g, (_, c) => c.toUpperCase()),
        camel(v),
      ])
    )
  }
  return obj
}

/** Obtain a single-use WebSocket token (60 s) using the REST API key. */
export async function fetchWsToken(): Promise<string | null> {
  if (!getRpcApiKey()) return null
  const response = await rpcPost<{ token: string }>('/api/v1/ws-token', {})
  return response.token
}

export const RPC_BASE = 'http://127.0.0.1:22525'
