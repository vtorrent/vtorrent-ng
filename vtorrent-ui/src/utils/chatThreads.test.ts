import { describe, expect, it } from 'vitest'
import {
  buildTorrentShare,
  buildTradeDiscussion,
  parseChatNavigation,
  shortThreadLabel,
  threadKey,
} from './chatThreads'

const HASH = 'ab'.repeat(20)

describe('chatThreads', () => {
  it('builds a sanitized torrent share and bounds the magnet URI', () => {
    const upperHash = HASH.toUpperCase()
    const share = buildTorrentShare({
      infoHash: upperHash,
      name: '  My\u202E Torrent\u0000\u200B  ',
      sizeBytes: 1024,
      trackers: ['http://tracker.example/announce'],
    })
    expect(share).not.toBeNull()
    expect(share?.thread).toEqual({
      kind: 'torrent',
      infoHash: HASH,
      name: 'My Torrent',
    })
    expect(share?.magnetDraft).toEqual({
      infoHash: HASH,
      name: 'My Torrent',
      totalSize: 1024,
      magnet: `magnet:?xt=urn:btih:${HASH}&dn=My%20Torrent&tr=http%3A%2F%2Ftracker.example%2Fannounce`,
    })

    const longName = buildTorrentShare({
      infoHash: HASH,
      name: '€'.repeat(60),
      sizeBytes: 512,
      trackers: [],
    })
    expect(longName).not.toBeNull()
    const nameBytes = new TextEncoder().encode(longName!.thread.kind === 'torrent' ? longName!.thread.name ?? '' : '').length
    expect(nameBytes).toBeLessThanOrEqual(128)
    expect(nameBytes).toBe(126)
    expect(longName!.thread.kind === 'torrent' ? longName!.thread.name : '').toBe('€'.repeat(42))

    const unsafeOnly = buildTorrentShare({
      infoHash: HASH,
      name: ' \u202E\u0000\u200B ',
      sizeBytes: 0,
      trackers: [],
    })
    expect(unsafeOnly?.thread.kind === 'torrent' ? unsafeOnly.thread.name : '').toBe(HASH.slice(0, 12))
    expect(unsafeOnly?.magnetDraft?.name).toBe(HASH.slice(0, 12))
    expect(unsafeOnly?.magnetDraft?.magnet).toBe(
      `magnet:?xt=urn:btih:${HASH}&dn=${HASH.slice(0, 12)}`,
    )

    const trackers = [
      `http://tracker-a.example/announce?x=${'a'.repeat(200)}`,
      `http://tracker-b.example/announce?x=${'b'.repeat(200)}`,
      ...Array.from(
        { length: 40 },
        (_, index) => `http://tracker-${index}.example/announce/${'c'.repeat(80)}`,
      ),
    ]
    const bounded = buildTorrentShare({
      infoHash: HASH,
      name: 'Bounded',
      sizeBytes: 2048,
      trackers,
    })
    expect(bounded).not.toBeNull()
    const magnet = bounded!.magnetDraft!.magnet
    expect(new TextEncoder().encode(magnet).length).toBeLessThanOrEqual(2048)
    expect(magnet.startsWith(`magnet:?xt=urn:btih:${HASH}&dn=Bounded&tr=`)).toBe(true)
    expect(magnet).toContain(
      `&tr=${encodeURIComponent(trackers[0])}`,
    )
    expect(magnet.indexOf(encodeURIComponent(trackers[0]))).toBeLessThan(
      magnet.indexOf(encodeURIComponent(trackers[1])),
    )
    expect(magnet).not.toContain(encodeURIComponent(trackers[trackers.length - 1]))

    const skipOverflowTracker = buildTorrentShare({
      infoHash: HASH,
      name: 'Skip',
      sizeBytes: 2048,
      trackers: [
        `http://too-long.example/${'x'.repeat(2100)}`,
        'http://fits.example/announce',
      ],
    })
    expect(skipOverflowTracker?.magnetDraft?.magnet).toContain(
      `&tr=${encodeURIComponent('http://fits.example/announce')}`,
    )
    expect(new TextEncoder().encode(skipOverflowTracker!.magnetDraft!.magnet).length).toBeLessThanOrEqual(2048)
  })

  it('returns null for invalid torrent hashes and non-safe sizes use null', () => {
    expect(
      buildTorrentShare({ infoHash: 'abc123', name: 'Bad', sizeBytes: 1, trackers: [] }),
    ).toBeNull()
    expect(
      buildTorrentShare({ infoHash: 'zz'.repeat(20), name: 'Bad', sizeBytes: 1, trackers: [] }),
    ).toBeNull()
    expect(
      buildTorrentShare({ infoHash: `${HASH}0`, name: 'Bad', sizeBytes: 1, trackers: [] }),
    ).toBeNull()

    for (const sizeBytes of [-1, 1.5, Number.NaN, Number.MAX_SAFE_INTEGER + 1]) {
      const share = buildTorrentShare({ infoHash: HASH, name: 'Size', sizeBytes, trackers: [] })
      expect(share?.magnetDraft?.totalSize).toBeNull()
    }
  })

  it('builds a trade discussion using only public order fields', () => {
    const order = {
      id: 'order-1',
      offerAsset: 'VTR',
      requestAsset: 'BTC',
      passphrase: 'secret-passphrase',
      preimage: 'secret-preimage',
      privateKey: 'secret-private-key',
    }
    const discussion = buildTradeDiscussion(order)
    expect(discussion).toEqual({
      thread: { kind: 'trade', reference: 'order-1', label: 'VTR/BTC' },
    })
    const serialized = JSON.stringify(discussion)
    expect(serialized).not.toContain('secret-passphrase')
    expect(serialized).not.toContain('secret-preimage')
    expect(serialized).not.toContain('secret-private-key')
    expect(serialized).not.toContain('passphrase')
    expect(serialized).not.toContain('preimage')
    expect(discussion).not.toHaveProperty('magnetDraft')

    for (const id of ['', 'a'.repeat(65), 'bad/id', 'bad id', 'bad[id]']) {
      expect(
        buildTradeDiscussion({ id, offerAsset: 'VTR', requestAsset: 'BTC' }),
      ).toBeNull()
    }

    const noAssets = buildTradeDiscussion({ id: 'order-2', offerAsset: '  ', requestAsset: '\u202E' })
    expect(noAssets).toEqual({ thread: { kind: 'trade', reference: 'order-2' } })
  })

  it('parses only valid navigation state without throwing', () => {
    const validTorrent = {
      thread: { kind: 'torrent', infoHash: HASH.toUpperCase(), name: ' Movie ' },
    }
    expect(parseChatNavigation(validTorrent)).toEqual({
      thread: { kind: 'torrent', infoHash: HASH, name: 'Movie' },
    })

    const share = buildTorrentShare({
      infoHash: HASH,
      name: 'Movie',
      sizeBytes: 10,
      trackers: [],
    })
    expect(parseChatNavigation(share)).toEqual(share)

    expect(
      parseChatNavigation({
        thread: { kind: 'trade', reference: 'order-1', label: 'VTR/BTC' },
      }),
    ).toEqual({
      thread: { kind: 'trade', reference: 'order-1', label: 'VTR/BTC' },
    })

    const malformed: unknown[] = [
      null,
      undefined,
      'state',
      42,
      [],
      {},
      { thread: null },
      { thread: 'torrent' },
      { thread: { kind: 'other', reference: 'order-1' } },
      { thread: { kind: 'torrent', infoHash: 'abc123' } },
      { thread: { kind: 'torrent', infoHash: HASH, name: 5 } },
      { thread: { kind: 'trade', reference: '' } },
      { thread: { kind: 'trade', reference: 'bad/id' } },
      { thread: { kind: 'trade', reference: 'a'.repeat(65) } },
      { thread: { kind: 'trade', reference: 'order-1', label: 5 } },
      {
        thread: { kind: 'torrent', infoHash: HASH },
        magnetDraft: { infoHash: HASH, name: '', totalSize: null, magnet: 'magnet:?xt=urn:btih:' + HASH },
      },
      {
        thread: { kind: 'torrent', infoHash: HASH },
        magnetDraft: { infoHash: HASH, name: 'Movie', totalSize: -1, magnet: 'magnet:?xt=urn:btih:' + HASH },
      },
      {
        thread: { kind: 'torrent', infoHash: HASH },
        magnetDraft: { infoHash: 'cd'.repeat(20), name: 'Movie', totalSize: null, magnet: 'magnet:?xt=urn:btih:' + 'cd'.repeat(20) },
      },
      {
        thread: { kind: 'torrent', infoHash: HASH },
        magnetDraft: { infoHash: HASH, name: 'Movie', totalSize: null, magnet: 'not-a-magnet' },
      },
      {
        thread: { kind: 'torrent', infoHash: HASH },
        magnetDraft: { infoHash: HASH, name: 'Movie', totalSize: null, magnet: `magnet:?xt=urn:btih:${HASH}&x=${'a'.repeat(2050)}` },
      },
      {
        thread: { kind: 'trade', reference: 'order-1' },
        magnetDraft: { infoHash: HASH, name: 'Movie', totalSize: null, magnet: `magnet:?xt=urn:btih:${HASH}` },
      },
    ]
    for (const state of malformed) {
      expect(() => parseChatNavigation(state)).not.toThrow()
      expect(parseChatNavigation(state)).toBeNull()
    }
  })

  it('normalizes thread keys and produces short labels', () => {
    expect(threadKey({ kind: 'torrent', infoHash: HASH.toUpperCase() })).toBe(
      threadKey({ kind: 'torrent', infoHash: HASH }),
    )
    expect(threadKey({ kind: 'torrent', infoHash: HASH })).not.toBe(
      threadKey({ kind: 'trade', reference: HASH }),
    )
    expect(shortThreadLabel({ kind: 'torrent', infoHash: HASH, name: 'Movie' })).toBe('Movie')
    expect(shortThreadLabel({ kind: 'torrent', infoHash: HASH })).toBe(HASH.slice(0, 12))
    expect(shortThreadLabel({ kind: 'trade', reference: 'order-1', label: 'VTR/BTC' })).toBe('VTR/BTC')
    expect(shortThreadLabel({ kind: 'trade', reference: 'order-1' })).toBe('order-1')
    expect(shortThreadLabel({ kind: 'trade', reference: 'r'.repeat(64) })).toBe('r'.repeat(12))
  })
})
