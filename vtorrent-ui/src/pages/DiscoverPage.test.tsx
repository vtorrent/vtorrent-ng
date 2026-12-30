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
  validate: vi.fn(),
}))

vi.mock('../hooks/useTorrentCatalog', () => ({
  listTorrentCatalog: catalog.list,
  validateDiscoverTracker: catalog.validate,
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
  const clipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
  afterEach(() => {
    cleanup()
    if (clipboard) Object.defineProperty(navigator, 'clipboard', clipboard)
    else Reflect.deleteProperty(navigator, 'clipboard')
  })

  async function reviewMissingTracker() {
    catalog.list.mockResolvedValue([{ ...entries[1], tracker: null }])
    render(<MemoryRouter><DiscoverPage /></MemoryRouter>)
    fireEvent.click(await screen.findByRole('button', { name: 'Add' }))
    expect(catalog.add).not.toHaveBeenCalled()
    expect(screen.getByText(/may never find a peer/i)).toBeVisible()
    return screen.getByLabelText('Tracker URL')
  }

  const original = `magnet:?xt=urn:btih:${'bb'.repeat(20)}&dn=beta.show`

  it('keeps copy failures outside another listing’s tracker review', async () => {
    const writeText = vi.fn().mockRejectedValue(new Error('Clipboard unavailable'))
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    render(<MemoryRouter><DiscoverPage /></MemoryRouter>)
    fireEvent.click((await screen.findAllByText('Use another tracker'))[0])
    fireEvent.click(screen.getAllByText('Magnet')[1])
    expect(await screen.findByTestId('discover-error')).toHaveTextContent('Clipboard unavailable')
    expect(screen.getByLabelText('Tracker URL')).toBeVisible()
  })

  it('keeps direct Add for a published tracker', async () => {
    catalog.list.mockResolvedValue([entries[1]])
    render(<MemoryRouter><DiscoverPage /></MemoryRouter>)
    fireEvent.click(await screen.findByRole('button', { name: 'Add' }))
    expect(await screen.findByText('Added beta.show')).toBeVisible()
    expect(catalog.add).toHaveBeenCalledWith(`${original}&tr=http%3A%2F%2Ftracker.example%2Fannounce`, 'magnet', '')
    expect(catalog.validate).not.toHaveBeenCalled()
  })

  it('discards cancelled input and allows an explicit trackerless add', async () => {
    const input = await reviewMissingTracker()
    fireEvent.change(input, { target: { value: 'https://tracker.example/announce' } })
    fireEvent.click(screen.getByText('Cancel'))
    expect(catalog.add).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Add' }))
    expect(screen.getByLabelText('Tracker URL')).toHaveValue('')
    fireEvent.click(screen.getByText('Add without tracker'))
    expect(await screen.findByText('Added beta.show')).toBeVisible()
    expect(catalog.add).toHaveBeenCalledWith(original, 'magnet', '')
    expect(catalog.validate).not.toHaveBeenCalled()
  })

  it('replaces a stale tracker for one download and clears input when switching listings', async () => {
    render(<MemoryRouter><DiscoverPage /></MemoryRouter>)
    const choices = await screen.findAllByText('Use another tracker')
    fireEvent.click(choices[0])
    fireEvent.change(screen.getByLabelText('Tracker URL'), { target: { value: 'https://first.example' } })
    fireEvent.click(choices[1])
    const input = screen.getByLabelText('Tracker URL')
    expect(input).toHaveValue('')
    expect(screen.queryByText(/No tracker listed/)).toBeNull()
    const tracker = 'https://second.example/announce'
    fireEvent.change(input, { target: { value: tracker } })
    catalog.validate.mockResolvedValue(true)
    fireEvent.click(screen.getByText('Add with tracker'))
    expect(await screen.findByText('Added beta.show')).toBeVisible()
    expect(catalog.add).toHaveBeenCalledExactlyOnceWith(`${original}&tr=${encodeURIComponent(tracker)}`, 'magnet', '')
  })

  it('validates a local tracker only on submit and leaves the copied listing unchanged', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    const input = await reviewMissingTracker()
    const tracker = 'https://tracker.example:8443/announce'
    fireEvent.change(input, { target: { value: ` ${tracker} ` } })
    expect(catalog.validate).not.toHaveBeenCalled()
    catalog.validate.mockResolvedValue(true)
    fireEvent.click(screen.getByText('Add with tracker'))
    expect(await screen.findByText('Added beta.show')).toBeVisible()
    expect(catalog.validate).toHaveBeenCalledWith(tracker)
    expect(catalog.add).toHaveBeenCalledWith(`${original}&tr=${encodeURIComponent(tracker)}`, 'magnet', '')
    expect(screen.queryByLabelText('Tracker URL')).toBeNull()
    fireEvent.click(screen.getByText('Magnet'))
    expect(await screen.findByText('Copied')).toBeVisible()
    expect(writeText).toHaveBeenCalledWith(original)
    expect(catalog.availability).not.toHaveBeenCalled()
    expect(JSON.stringify(localStorage)).not.toContain(tracker)
  })

  it('fails closed on rejected trackers and preserves holding errors on retry', async () => {
    const input = await reviewMissingTracker()
    const submit = screen.getByText('Add with tracker')
    expect(submit).toBeDisabled()
    fireEvent.change(input, { target: { value: 'http://127.0.0.1/announce' } })
    catalog.validate.mockResolvedValueOnce(false).mockRejectedValueOnce(new Error('unavailable'))
    for (let i = 0; i < 2; i++) {
      fireEvent.click(submit)
      expect(await screen.findByRole('alert')).toHaveTextContent(/public HTTP/i)
      expect(catalog.add).not.toHaveBeenCalled()
    }
    fireEvent.change(input, { target: { value: 'https://tracker.example/announce' } })
    catalog.validate.mockResolvedValue(true)
    catalog.add.mockRejectedValueOnce('requires holding 100 VTR')
    fireEvent.click(submit)
    expect(await screen.findByText('requires holding 100 VTR')).toBeVisible()
    expect(input).toBeVisible()
  })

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
