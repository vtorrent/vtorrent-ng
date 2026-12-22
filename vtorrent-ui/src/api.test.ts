// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest'
import {
  btcRecoveryKind, camel, describeError, formatInvokeError, isRpcTimeout, rpcGet, rpcPost,
  RPC_TIMEOUT_MS, RPC_VERIFY_TIMEOUT_MS,
} from './api'

describe('camel', () => {
  it('normalizes Tauri snake_case node info to camelCase', () => {
    const raw = {
      version: '2.0.0-beta.3',
      network: 'vtorrent-regtest',
      block_height: 42,
      best_block_hash: 'ab',
      connections: 3,
      syncing: false,
      sync_percent: 100.0,
      mempool_size: 0,
      uptime_secs: 99,
    }
    const info = camel(raw) as { blockHeight: number, syncPercent: number, mempoolSize: number, uptimeSecs: number }
    expect(info.blockHeight).toBe(42)
    expect(info.blockHeight.toLocaleString()).toBe('42')
    expect(info.syncPercent).toBe(100.0)
    expect(info.mempoolSize).toBe(0)
    expect(info.uptimeSecs).toBe(99)
  })
})


describe('formatInvokeError', () => {
  it('uses the Tauri error message', () => {
    expect(formatInvokeError({ type: 'InvalidInput', message: 'A wallet already exists' }, 'fallback'))
      .toBe('A wallet already exists')
  })

  it('falls back for unknown values', () => {
    expect(formatInvokeError(null, 'fallback')).toBe('fallback')
  })

  it('renders a classified BTC recovery message', () => {
    expect(
      formatInvokeError(
        { type: 'BtcRepairPending', message: 'A repair is pending' },
        'fallback'
      )
    ).toBe('A repair is pending')
  })
})

describe('btcRecoveryKind', () => {
  it('classifies each typed backend recovery error, including a wrapped cause', () => {
    expect(btcRecoveryKind({ type: 'BtcRepairPending', message: 'pending' }))
      .toBe('pending_repair')
    expect(btcRecoveryKind({ type: 'BtcAssistedRecovery', message: 'conflict' }))
      .toBe('assisted_recovery')
    expect(btcRecoveryKind({ type: 'BtcStateMissing', message: 'missing' }))
      .toBe('missing_state')

    const wrapped = new Error('Wallet unlocked, but the node failed to start')
    ;(wrapped as Error & { cause?: unknown }).cause = {
      type: 'BtcRepairPending',
      message: 'pending',
    }
    expect(btcRecoveryKind(wrapped)).toBe('pending_repair')
  })

  it('does not classify generic wallet or passphrase errors', () => {
    expect(btcRecoveryKind({ type: 'Wallet', message: 'in use' })).toBeNull()
    expect(btcRecoveryKind(new Error('Incorrect passphrase'))).toBeNull()
    expect(btcRecoveryKind(null)).toBeNull()
  })
})

describe('describeError', () => {
  it('replaces browser transport noise with an actionable message', () => {
    // These are the exact strings the browser throws when the node is not
    // reachable; the pages used to show them verbatim.
    for (const message of [
      'Failed to fetch',
      'TypeError: Failed to fetch',
      'NetworkError when attempting to fetch resource.',
      'Load failed',
      'fetch failed',
      'connect ECONNREFUSED 127.0.0.1:22525',
    ]) {
      expect(describeError(new TypeError(message), 'fallback')).toBe(
        'Cannot reach the node. Check that it is running, then try again.'
      )
    }
  })

  it('keeps messages that explain the actual failure', () => {
    expect(describeError(new Error('Cannot attest 00ff:0 — not enough confirmations'), 'fallback'))
      .toBe('Cannot attest 00ff:0 — not enough confirmations')
  })

  it('falls back for values that carry no message', () => {
    expect(describeError(null, 'Could not load governance')).toBe('Could not load governance')
    expect(describeError({}, 'Could not load governance')).toBe('Could not load governance')
  })
})

describe('rpc timeouts', () => {
  it('gives up on a request that never answers', async () => {
    // A hung daemon used to leave every poll pending forever, so the UI showed
    // a spinner and no error until the browser itself gave up.
    const originalFetch = globalThis.fetch
    let seen: AbortSignal | undefined
    globalThis.fetch = vi.fn((_url: string, init?: RequestInit) => {
      seen = init?.signal ?? undefined
      return new Promise((_resolve, reject) => {
        seen?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
      })
    }) as unknown as typeof fetch

    vi.useFakeTimers()
    try {
      const pending = rpcGet('/api/v1/info')
      const assertion = expect(pending).rejects.toThrow(/did not answer/i)
      await vi.advanceTimersByTimeAsync(RPC_TIMEOUT_MS + 1)
      await assertion
      expect(seen).toBeDefined()
    } finally {
      vi.useRealTimers()
      globalThis.fetch = originalFetch
    }
  })

  it('still returns a normal response', async () => {
    const originalFetch = globalThis.fetch
    globalThis.fetch = vi.fn(async () => new Response(JSON.stringify({ ok: true }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })) as unknown as typeof fetch
    try {
      await expect(rpcGet('/api/v1/info')).resolves.toEqual({ ok: true })
    } finally {
      globalThis.fetch = originalFetch
    }
  })

  it('waits longer than 15s for BTC verification and classifies its timeout', async () => {
    const originalFetch = globalThis.fetch
    let seen: AbortSignal | undefined
    globalThis.fetch = vi.fn((_url: string, init?: RequestInit) => {
      seen = init?.signal ?? undefined
      return new Promise((_resolve, reject) => {
        seen?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
      })
    }) as unknown as typeof fetch
    vi.useFakeTimers()
    try {
      let settled = false
      const pending = rpcPost('/api/v1/swap/btc-claim', {}, RPC_VERIFY_TIMEOUT_MS)
      const outcome = pending.then(
        () => { settled = true; return null },
        (error: unknown) => { settled = true; return error },
      )
      await vi.advanceTimersByTimeAsync(RPC_TIMEOUT_MS + 1)
      expect(settled).toBe(false)
      await vi.advanceTimersByTimeAsync(120_000 + 10_000 + 1_000)
      expect(settled).toBe(false)
      await vi.advanceTimersByTimeAsync(RPC_VERIFY_TIMEOUT_MS - 146_001)
      const error = await outcome
      expect(settled).toBe(true)
      expect(isRpcTimeout(error)).toBe(true)
      expect(String((error as Error).message)).toMatch(/150s/)
    } finally {
      vi.useRealTimers()
      globalThis.fetch = originalFetch
    }
  })
})
