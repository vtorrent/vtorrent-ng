import { beforeEach, describe, expect, it, vi } from 'vitest'

const backend = vi.hoisted(() => ({
  invoke: vi.fn(),
}))

vi.mock('../api', async importOriginal => {
  const actual = await importOriginal<typeof import('../api')>()
  return {
    ...actual,
    isTauri: () => true,
    tauriInvoke: backend.invoke,
  }
})

import {
  listChatMessages,
  listChatThreads,
  sendChatMessage,
  type ChatMagnetCard,
  type ChatThreadRef,
} from './useChat'

const HASH = 'ab'.repeat(20)
const MAGNET = `magnet:?xt=urn:btih:${HASH}&dn=Movie`

beforeEach(() => {
  backend.invoke.mockReset()
})

describe('chat API serialization', () => {
  it('preserves plain sends and serializes structured fields', async () => {
    const stored = {
      message_id: 'm1',
      contact_signing_key: 'contact-1',
      direction: 'outgoing',
      body: 'hello',
      timestamp: 123,
      state: 'delivered',
      attempts: 1,
    }
    backend.invoke.mockResolvedValue(stored)

    const plain = await sendChatMessage('signing-key', 'hello')
    expect(backend.invoke).toHaveBeenCalledWith('send_chat_message', {
      signingKey: 'signing-key',
      body: 'hello',
    })
    const plainArgs = backend.invoke.mock.calls[0][1] as Record<string, unknown>
    expect(Object.keys(plainArgs)).not.toContain('thread')
    expect(Object.keys(plainArgs)).not.toContain('magnet')
    expect(plain).toMatchObject({ messageId: 'm1', contactSigningKey: 'contact-1' })

    backend.invoke.mockReset()
    backend.invoke.mockResolvedValue({
      ...stored,
      thread: { kind: 'torrent', info_hash: HASH, name: 'Movie' },
      magnet: { info_hash: HASH, name: 'Movie', total_size: 42, magnet: MAGNET },
    })
    const thread: ChatThreadRef = { kind: 'torrent', infoHash: HASH, name: 'Movie' }
    const magnet: ChatMagnetCard = {
      infoHash: HASH,
      name: 'Movie',
      totalSize: 42,
      magnet: MAGNET,
    }
    const structured = await sendChatMessage('signing-key', 'hello', { thread, magnet })
    expect(backend.invoke).toHaveBeenCalledWith('send_chat_message', {
      signingKey: 'signing-key',
      body: 'hello',
      thread: { kind: 'torrent', info_hash: HASH, name: 'Movie' },
      magnet: {
        info_hash: HASH,
        name: 'Movie',
        total_size: 42,
        magnet: MAGNET,
      },
    })
    expect(structured.thread).toEqual({ kind: 'torrent', infoHash: HASH, name: 'Movie' })
    expect(structured.magnet).toEqual({ infoHash: HASH, name: 'Movie', totalSize: 42, magnet: MAGNET })

    backend.invoke.mockReset()
    backend.invoke.mockResolvedValue(stored)
    await sendChatMessage('signing-key', 'hello', { thread: null, magnet: null })
    const nullArgs = backend.invoke.mock.calls[0][1] as Record<string, unknown>
    expect(Object.keys(nullArgs)).not.toContain('thread')
    expect(Object.keys(nullArgs)).not.toContain('magnet')

    backend.invoke.mockReset()
    backend.invoke.mockResolvedValue(stored)
    await sendChatMessage('signing-key', 'hello', {
      thread: { kind: 'trade', reference: 'order-1', label: 'VTR/BTC' },
    })
    expect(backend.invoke).toHaveBeenCalledWith('send_chat_message', {
      signingKey: 'signing-key',
      body: 'hello',
      thread: { kind: 'trade', reference: 'order-1', label: 'VTR/BTC' },
    })
  })

  it('omits list filters unless present and serializes thread filters', async () => {
    backend.invoke.mockResolvedValue([])

    await listChatMessages('signing-key')
    expect(backend.invoke).toHaveBeenCalledWith('list_chat_messages', {
      signingKey: 'signing-key',
      limit: 50,
      before: null,
    })
    expect(Object.keys(backend.invoke.mock.calls[0][1] as Record<string, unknown>)).not.toContain('filter')

    backend.invoke.mockReset()
    backend.invoke.mockResolvedValue([])
    await listChatMessages('signing-key', 25, 1000, { scope: 'main' })
    expect(backend.invoke).toHaveBeenCalledWith('list_chat_messages', {
      signingKey: 'signing-key',
      limit: 25,
      before: 1000,
      filter: { scope: 'main' },
    })

    backend.invoke.mockReset()
    backend.invoke.mockResolvedValue([])
    await listChatMessages('signing-key', 25, null, { scope: 'all' })
    expect(backend.invoke).toHaveBeenCalledWith('list_chat_messages', {
      signingKey: 'signing-key',
      limit: 25,
      before: null,
      filter: { scope: 'all' },
    })

    backend.invoke.mockReset()
    backend.invoke.mockResolvedValue([])
    await listChatMessages('signing-key', 50, null, {
      scope: 'thread',
      thread: { kind: 'torrent', infoHash: HASH, name: 'Movie' },
    })
    expect(backend.invoke).toHaveBeenCalledWith('list_chat_messages', {
      signingKey: 'signing-key',
      limit: 50,
      before: null,
      filter: {
        scope: 'thread',
        thread: { kind: 'torrent', info_hash: HASH, name: 'Movie' },
      },
    })

    backend.invoke.mockReset()
    backend.invoke.mockResolvedValue([])
    await listChatMessages('signing-key', 50, null, {
      scope: 'thread',
      thread: { kind: 'trade', reference: 'order-1', label: 'VTR/BTC' },
    })
    expect(backend.invoke).toHaveBeenCalledWith('list_chat_messages', {
      signingKey: 'signing-key',
      limit: 50,
      before: null,
      filter: {
        scope: 'thread',
        thread: { kind: 'trade', reference: 'order-1', label: 'VTR/BTC' },
      },
    })
  })

  it('invokes listChatThreads and camelizes summaries', async () => {
    backend.invoke.mockResolvedValue([
      {
        thread: { kind: 'torrent', info_hash: HASH, name: 'Movie' },
        last_message_at: 1234,
      },
      {
        thread: { kind: 'trade', reference: 'order-1', label: 'VTR/BTC' },
        last_message_at: 5678,
      },
    ])

    const summaries = await listChatThreads('signing-key')
    expect(backend.invoke).toHaveBeenCalledWith('list_chat_threads', {
      signingKey: 'signing-key',
    })
    expect(summaries).toEqual([
      {
        thread: { kind: 'torrent', infoHash: HASH, name: 'Movie' },
        lastMessageAt: 1234,
      },
      {
        thread: { kind: 'trade', reference: 'order-1', label: 'VTR/BTC' },
        lastMessageAt: 5678,
      },
    ])
  })
})
