// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, expect, it, vi } from 'vitest'
import TorrentPage from './TorrentPage'

function renderDesktop() {
  let seeding = false
  vi.stubGlobal('__TAURI_INTERNALS__', {
    invoke: async (command: string, args?: { enabled: boolean }) => {
      if (command === 'get_torrent_sessions') return []
      if (command === 'set_torrent_seeding' && args) seeding = args.enabled
      else if (command !== 'get_torrent_settings') throw new Error(command)
      return {
        seeding,
        seededTorrents: 0,
        downloadDir: '/downloads',
        vtrMinHoldingSats: 10_000_000_000,
        vtrMinHoldingAgeSecs: 3_600,
      }
    },
  })
  render(<MemoryRouter><TorrentPage /></MemoryRouter>)
}

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

it('shows the desktop holding age and the receipt rate without a daemon prerequisite', async () => {
  renderDesktop()
  fireEvent.click(screen.getByRole('button', { name: 'Add Torrent' }))
  expect(await screen.findByText(/Downloads require holding 100 VTR for at least 1 hour\./)).toBeInTheDocument()
  expect(screen.getByText(/0\.5 VTR per GiB/)).toHaveTextContent(/signed.*receipts/i)
  expect(screen.queryAllByText(/--torrent-listen|proportional to your upload ratio/)).toHaveLength(0)
})

it('updates the seeding warning and the summary as soon as the toggle succeeds', async () => {
  renderDesktop()
  expect(await screen.findByText(/Inbound seeding is off/)).toBeInTheDocument()
  fireEvent.click(screen.getByRole('button', { name: 'Enable inbound seeding' }))
  const disable = await screen.findByRole('button', { name: 'Disable inbound seeding' })
  expect(screen.queryByText(/Inbound seeding is off/)).not.toBeInTheDocument()
  expect(screen.getByText('Active Seeds')).toBeInTheDocument()
  fireEvent.click(disable)
  expect(await screen.findByText(/Inbound seeding is off/)).toBeInTheDocument()
  expect(screen.getByText('Completed')).toBeInTheDocument()
})
