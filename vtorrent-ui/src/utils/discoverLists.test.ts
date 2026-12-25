// @vitest-environment jsdom
import { afterEach, describe, expect, it } from 'vitest'
import { readDiscoverList, toggleDiscoverList } from './discoverLists'

const HASH = 'aa'.repeat(20)
const HASH2 = 'BB'.repeat(20)

afterEach(() => {
  localStorage.clear()
})

describe('discover local lists', () => {
  it('reads empty lists and tolerates corrupt storage', () => {
    expect(readDiscoverList('favorites')).toEqual([])
    localStorage.setItem('vtorrent.discover.watchlist', '{bad json')
    expect(readDiscoverList('watchlist')).toEqual([])
    localStorage.setItem('vtorrent.discover.favorites', JSON.stringify(['bad', HASH, HASH]))
    expect(readDiscoverList('favorites')).toEqual([HASH])
  })

  it('toggles normalized hashes and persists them', () => {
    expect(toggleDiscoverList('favorites', HASH2)).toEqual([HASH2.toLowerCase()])
    expect(readDiscoverList('favorites')).toEqual([HASH2.toLowerCase()])
    expect(toggleDiscoverList('favorites', HASH2)).toEqual([])
    expect(readDiscoverList('favorites')).toEqual([])
  })

  it('ignores invalid hashes and keeps lists independent', () => {
    expect(toggleDiscoverList('favorites', 'not-a-hash')).toEqual([])
    toggleDiscoverList('favorites', HASH)
    toggleDiscoverList('watchlist', HASH)
    expect(readDiscoverList('favorites')).toEqual([HASH])
    expect(readDiscoverList('watchlist')).toEqual([HASH])
  })

  it('caps persisted entries', () => {
    let list = toggleDiscoverList('watchlist', HASH)
    for (let i = 1; i < 520; i += 1) {
      list = toggleDiscoverList('watchlist', i.toString(16).padStart(40, '0'))
    }
    expect(list.length).toBeLessThanOrEqual(512)
    expect(readDiscoverList('watchlist').length).toBeLessThanOrEqual(512)
  })
})
