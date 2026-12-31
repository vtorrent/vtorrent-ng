// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import TorrentSettingsPanel from '../components/TorrentSettingsPanel'
import DiscoverPage from './DiscoverPage'

const listing = { network: 'testnet', blockHash: 'ab'.repeat(32), txid: 'cd'.repeat(32), infoHash: 'ef'.repeat(20) }
const entry = { info_hash: listing.infoHash, block_hash: listing.blockHash, txid: listing.txid, name: 'Book', tracker: null }
const settings = { find: true, help: false, share: false, kib: 8 }
const status = { available: true, settings, verified: [listing], seeds: [], sessions: [], sent: 12, received: 42, drops: 3 }
const discovery = vi.fn()
const invoke = vi.fn()
beforeEach(() => {
  discovery.mockReset().mockResolvedValue(status)
  invoke.mockReset().mockImplementation(async (cmd, args) => {
    if (cmd === 'list_torrent_catalog') return [entry]
    if (cmd === 'torrent_discovery') return discovery(args.request)
    if (cmd === 'validate_discover_tracker') return true
    if (cmd === 'add_torrent' || cmd === 'pause_torrent') return {}
    throw new Error(cmd)
  })
  vi.stubGlobal('__TAURI_INTERNALS__', { invoke })
})
afterEach(() => { cleanup(); vi.unstubAllGlobals() })

function browse() {
  render(<MemoryRouter><DiscoverPage /></MemoryRouter>)
}

it('recovers from temporary fixture unavailability without remounting', async () => {
  discovery.mockResolvedValueOnce({ ...status, available: false })
  browse()
  await screen.findByText('Unavailable')
  await screen.findByText('Verified for lookup', {}, { timeout: 4500 })
})

it('sends only a verified reference and wallet preference on explicit Add', async () => {
  browse()
  await screen.findByText('Verified for lookup')
  expect(discovery).toHaveBeenCalledExactlyOnceWith({ action: 'status' })
  fireEvent.click(screen.getByText('Add'))
  await screen.findByText('Added Book')
  expect(discovery).toHaveBeenLastCalledWith({ action: 'add', listing, walletAddress: '' })
  expect(invoke.mock.calls.map(([cmd]) => cmd)).not.toContain('add_torrent')
})

it.each([[{ ...listing, blockHash: 'other' }], [listing, { ...listing, network: 'other' }]].map(verified => ({ verified })))('reviews mismatched or ambiguous provenance ($verified.length)', async ({ verified }) => {
  discovery.mockResolvedValue({ ...status, verified })
  browse()
  await screen.findByText('Waiting for verified metadata')
  fireEvent.click(screen.getByText('Add'))
  expect(screen.getByLabelText('Tracker URL')).toBeVisible()
  expect(discovery).toHaveBeenCalledExactlyOnceWith({ action: 'status' })
})

it('returns a lapsed add to review and keeps explicit trackerless fallback generic', async () => {
  discovery.mockResolvedValueOnce(status).mockRejectedValueOnce('Unavailable')
  browse()
  await screen.findByText('Verified for lookup')
  fireEvent.click(screen.getByText('Add'))
  fireEvent.click(await screen.findByText('Add without tracker'))
  await screen.findByText('Added Book')
  expect(invoke).toHaveBeenCalledWith('add_torrent', expect.objectContaining({ source: `magnet:?xt=urn:btih:${listing.infoHash}&dn=Book` }), undefined)
  expect(discovery).toHaveBeenCalledTimes(2)
})

it('retries explicitly and validates tracker replacement for the same session', async () => {
  const sessionId = 'existing'
  discovery.mockResolvedValue({ ...status, sessions: [{ sessionId, infoHash: listing.infoHash, status: 'failed' }] })
  browse()
  fireEvent.click(await screen.findByText('Try again'))
  await waitFor(() => expect(discovery).toHaveBeenCalledWith({ action: 'retry', listing, sessionId }))
  fireEvent.click(screen.getByText('Use a tracker'))
  const tracker = 'https://tracker.example/announce'
  fireEvent.change(screen.getByLabelText('Tracker URL'), { target: { value: tracker } })
  fireEvent.click(screen.getByText('Add with tracker'))
  await waitFor(() => expect(discovery).toHaveBeenCalledWith({ action: 'tracker', sessionId, tracker }))
  expect(invoke).toHaveBeenCalledWith('validate_discover_tracker', { tracker }, undefined)
  expect(invoke.mock.calls.map(([cmd]) => cmd)).not.toContain('add_torrent')
})

it('keeps a review opened before verification on the ordinary path', async () => {
  let finish: (result: typeof status) => void = () => {}
  discovery.mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
  browse()
  fireEvent.click(await screen.findByText('Add'))
  finish(status)
  await screen.findByText('Verified for lookup')
  fireEvent.click(screen.getByText('Add without tracker'))
  await screen.findByText('Added Book')
  expect(discovery).toHaveBeenCalledExactlyOnceWith({ action: 'status' })
})

it.each(['missing', 'inactive'])('preserves ordinary review when discovery is %s', async mode => {
  if (mode === 'missing') discovery.mockRejectedValue('command missing')
  else discovery.mockResolvedValue({ ...status, available: false })
  browse()
  fireEvent.click(await screen.findByText('Add'))
  expect(screen.getByLabelText('Tracker URL')).toBeVisible()
  expect(screen.queryByText('Verified for lookup')).toBeNull()
  expect(discovery).toHaveBeenCalledExactlyOnceWith({ action: 'status' })
})

it('does not offer another introduction during a live request and cancels by pausing', async () => {
  discovery.mockResolvedValue({ ...status, sessions: [{ sessionId: 'live', infoHash: listing.infoHash, status: 'finding' }] })
  browse()
  await screen.findByText('Finding a seed')
  expect(screen.queryByText('Try again')).toBeNull()
  fireEvent.click(screen.getByText('Cancel'))
  await waitFor(() => expect(invoke).toHaveBeenCalledWith('pause_torrent', { id: 'live' }, undefined))
})

it('requires a separate file-specific consent after enabling sharing', async () => {
  const seed = { listing, sessionId: 'seed', files: ['docs/a.txt'], enabled: false }
  const next = { ...settings, share: true }
  discovery.mockResolvedValueOnce(status).mockResolvedValue({ ...status, settings: next, seeds: [seed] })
  render(<TorrentSettingsPanel data={null} loading={false} error={null} refresh={vi.fn()} />)
  fireEvent.click(await screen.findByLabelText('Share public seed availability'))
  expect(await screen.findByText('docs/a.txt')).toBeVisible()
  expect(screen.getByText(/cannot be recalled/i)).toBeVisible()
  expect(discovery).toHaveBeenLastCalledWith({ action: 'settings', settings: next })
  fireEvent.click(screen.getByText('Share this seed'))
  await waitFor(() => expect(discovery).toHaveBeenCalledWith({ action: 'consent', listing, sessionId: 'seed', enabled: true }))
})
