// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import DiscoverPage from './DiscoverPage'

const catalog = vi.hoisted(() => ({
  list: vi.fn(),
  availability: vi.fn(),
  add: vi.fn(),
}))

vi.mock('../hooks/useTorrentCatalog', () => ({
  listTorrentCatalog: catalog.list,
  getTorrentCatalogAvailability: catalog.availability,
}))

vi.mock('../hooks/useNode', () => ({
  addTorrent: catalog.add,
}))

const entries = [
  {
    infoHash: 'aa'.repeat(20),
    name: 'alpha.movie',
    totalSize: 1_000,
    category: 'movies',
    publisher: 'VpublisherOne',
    tracker: 'http://tracker.example/announce',
    txid: 'tx-alpha-1',
    blockHeight: 10,
    blockHash: '11'.repeat(32),
    announcedAt: 3,
  },
  {
    infoHash: 'bb'.repeat(20),
    name: 'beta.show',
    totalSize: 2_000,
    category: 'tv',
    publisher: null,
    tracker: 'http://tracker.example/announce',
    txid: 'tx-beta',
    blockHeight: 9,
    blockHash: '22'.repeat(32),
    announcedAt: 2,
  },
  {
    infoHash: 'cc'.repeat(20),
    name: 'alpha.movie',
    totalSize: 1_000,
    category: 'movies',
    publisher: 'VpublisherTwo',
    tracker: 'http://tracker.example/announce',
    txid: 'tx-alpha-2',
    blockHeight: 8,
    blockHash: '33'.repeat(32),
    announcedAt: 1,
  },
]

describe('DiscoverPage', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    localStorage.clear()
    catalog.list.mockResolvedValue(entries)
    catalog.availability.mockResolvedValue({
      seeders: 5,
      leechers: 2,
      checkedAt: 1,
      error: null,
    })
  })
  afterEach(cleanup)

  it('lists entries, availability, and duplicate warnings', async () => {
    render(
      <MemoryRouter>
        <DiscoverPage />
      </MemoryRouter>,
    )
    expect(await screen.findAllByText('alpha.movie')).toHaveLength(2)
    expect(screen.getByText('beta.show')).toBeInTheDocument()
    expect(await screen.findAllByText(/5 seeders · 2 leechers/)).toHaveLength(3)
    expect(screen.getAllByTestId('discover-duplicate')).toHaveLength(2)
  })

  it('saves favorites and watchlist locally and filters by them', async () => {
    const first = render(
      <MemoryRouter>
        <DiscoverPage />
      </MemoryRouter>,
    )
    await screen.findAllByText('alpha.movie')
    fireEvent.click(screen.getByTestId('discover-favorite-tx-beta'))
    fireEvent.click(screen.getByTestId('discover-watchlist-tx-alpha-1'))
    expect(localStorage.getItem('vtorrent.discover.favorites')).toContain('bb'.repeat(20))
    expect(localStorage.getItem('vtorrent.discover.watchlist')).toContain('aa'.repeat(20))

    fireEvent.click(screen.getByRole('button', { name: /Favorites \(1\)/ }))
    expect(screen.getByText('beta.show')).toBeInTheDocument()
    expect(screen.queryAllByText('alpha.movie')).toHaveLength(0)

    fireEvent.click(screen.getByRole('button', { name: /Watchlist \(1\)/ }))
    expect(screen.getAllByText('alpha.movie')).toHaveLength(1)
    expect(screen.queryByText('beta.show')).not.toBeInTheDocument()
    first.unmount()

    render(
      <MemoryRouter>
        <DiscoverPage />
      </MemoryRouter>,
    )
    await screen.findAllByText('alpha.movie')
    expect(screen.getByRole('button', { name: /Favorites \(1\)/ })).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /Favorites \(1\)/ }))
    expect(screen.getByText('beta.show')).toBeInTheDocument()
    expect(screen.queryAllByText('alpha.movie')).toHaveLength(0)

    fireEvent.click(screen.getByTestId('discover-favorite-tx-beta'))
    expect(localStorage.getItem('vtorrent.discover.favorites')).toBe('[]')
  })

  it('filters by search and category', async () => {
    render(
      <MemoryRouter>
        <DiscoverPage />
      </MemoryRouter>,
    )
    await screen.findAllByText('alpha.movie')
    fireEvent.change(screen.getByTestId('discover-search'), { target: { value: 'beta' } })
    await waitFor(() => expect(screen.queryAllByText('alpha.movie')).toHaveLength(0))
    expect(screen.getByText('beta.show')).toBeInTheDocument()

    fireEvent.change(screen.getByTestId('discover-search'), { target: { value: '' } })
    fireEvent.click(screen.getByTestId('discover-category'))
    fireEvent.click(screen.getByRole('option', { name: 'tv' }))
    await waitFor(() => expect(screen.queryAllByText('alpha.movie')).toHaveLength(0))
    expect(screen.getByText('beta.show')).toBeInTheDocument()
  })
})
