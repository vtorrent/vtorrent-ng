// @vitest-environment jsdom
import { act, renderHook, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useChatEvents } from './useChat'

const listenMock = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/api/event', () => ({
  listen: listenMock,
}))

describe('useChatEvents', () => {
  beforeEach(() => {
    listenMock.mockReset()
    delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__
  })

  afterEach(() => {
    delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__
  })

  it('does not subscribe outside Tauri', () => {
    const onUnread = vi.fn()
    renderHook(() => useChatEvents({ onUnread }))
    expect(listenMock).not.toHaveBeenCalled()
  })

  it('ignores events while chat is not enabled', async () => {
    ;(window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {}
    const callbacks: Record<string, (event: { payload: unknown }) => void> = {}
    listenMock.mockImplementation(async (name: string, callback: (event: { payload: unknown }) => void) => {
      callbacks[name] = callback
      return vi.fn()
    })
    const onUnread = vi.fn()
    const onAddressProof = vi.fn()
    const { rerender, unmount } = renderHook(
      ({ enabled }) => useChatEvents({ onUnread, onAddressProof }, enabled),
      { initialProps: { enabled: false } },
    )
    await Promise.resolve()
    expect(listenMock).not.toHaveBeenCalled()
    rerender({ enabled: true })
    await waitFor(() => expect(callbacks['chat-unread']).toBeTypeOf('function'))
    await waitFor(() => expect(callbacks['chat-event']).toBeTypeOf('function'))
    rerender({ enabled: false })
    act(() =>
      callbacks['chat-unread']({
        payload: { contact_signing_key: 'aa'.repeat(33), alias: 'Bob', count: 1 },
      }),
    )
    expect(onUnread).not.toHaveBeenCalled()
    expect(onAddressProof).not.toHaveBeenCalled()
    unmount()
  })

  it('maps generic unread and address proof payloads without message bodies', async () => {
    ;(window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {}
    const callbacks: Record<string, (event: { payload: unknown }) => void> = {}
    listenMock.mockImplementation(async (name: string, callback: (event: { payload: unknown }) => void) => {
      callbacks[name] = callback
      return vi.fn()
    })
    const onUnread = vi.fn()
    const onAddressProof = vi.fn()
    const { unmount } = renderHook(() => useChatEvents({ onUnread, onAddressProof }))
    await waitFor(() => expect(callbacks['chat-unread']).toBeTypeOf('function'))
    await waitFor(() => expect(callbacks['chat-event']).toBeTypeOf('function'))

    act(() =>
      callbacks['chat-unread']({
        payload: {
          contact_signing_key: 'aa'.repeat(33),
          alias: 'Bob',
          count: 1,
          body: 'secret body text',
        },
      }),
    )
    expect(onUnread).toHaveBeenCalledWith({
      contactSigningKey: 'aa'.repeat(33),
      alias: 'Bob',
      count: 1,
    })
    expect(onUnread.mock.calls[0][0]).not.toHaveProperty('body')
    expect(JSON.stringify(onUnread.mock.calls[0][0])).not.toContain('secret body text')

    act(() =>
      callbacks['chat-event']({
        payload: {
          kind: 'address_proof',
          contact_signing_key: 'bb'.repeat(33),
          address: 'VverifiedAddress',
          verified_at: 123,
        },
      }),
    )
    expect(onAddressProof).toHaveBeenCalledWith({
      contactSigningKey: 'bb'.repeat(33),
      address: 'VverifiedAddress',
      verifiedAt: 123,
    })

    act(() =>
      callbacks['chat-event']({
        payload: {
          kind: 'other',
          contact_signing_key: 'cc'.repeat(33),
        },
      }),
    )
    expect(onAddressProof).toHaveBeenCalledTimes(1)
    unmount()
  })

  it('cleans up listeners and ignores events when unsubscribed before listen resolves', async () => {
    ;(window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {}
    const pending: Array<{
      name: string
      resolve: (unlisten: () => void) => void
    }> = []
    listenMock.mockImplementation(
      (name: string) =>
        new Promise<() => void>(resolve => {
          pending.push({ name, resolve })
        }),
    )
    const onUnread = vi.fn()
    const { unmount } = renderHook(() => useChatEvents({ onUnread }))
    await waitFor(() => expect(pending).toHaveLength(2))
    unmount()
    const unlistenUnread = vi.fn()
    const unlistenChat = vi.fn()
    for (const item of pending) {
      if (item.name === 'chat-unread') item.resolve(unlistenUnread)
      else item.resolve(unlistenChat)
    }
    await waitFor(() => expect(unlistenUnread).toHaveBeenCalled())
    expect(unlistenChat).toHaveBeenCalled()
    expect(onUnread).not.toHaveBeenCalled()
  })

  it('keeps the page usable when the event bridge rejects', async () => {
    ;(window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {}
    listenMock.mockRejectedValue(new Error('event bridge unavailable'))
    const onUnread = vi.fn()
    const { unmount } = renderHook(() => useChatEvents({ onUnread }))
    await waitFor(() => expect(listenMock).toHaveBeenCalledTimes(2))
    expect(onUnread).not.toHaveBeenCalled()
    unmount()
  })
})
