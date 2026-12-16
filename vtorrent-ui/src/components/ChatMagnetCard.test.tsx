// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter, useLocation } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import ChatMagnetCard from './ChatMagnetCard'
import type { ChatMagnetCard as ChatMagnetCardData } from '../hooks/useChat'

const node = vi.hoisted(() => ({
  addTorrent: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  addTorrent: node.addTorrent,
}))

const INFO_HASH = 'ab'.repeat(20)
const MAGNET = `magnet:?xt=urn:btih:${INFO_HASH}&dn=Movie&tr=${encodeURIComponent(
  'udp://tracker.example:80',
)}`
const CARD: ChatMagnetCardData = {
  infoHash: INFO_HASH,
  name: 'Movie',
  totalSize: 1536,
  magnet: MAGNET,
}

function LocationProbe() {
  const location = useLocation()
  return <span data-testid="location-probe">{location.pathname}</span>
}

function renderCard(walletAddress: string | null) {
  return render(
    <MemoryRouter initialEntries={['/chat']}>
      <ChatMagnetCard messageId="msg-1" card={CARD} walletAddress={walletAddress} />
      <LocationProbe />
    </MemoryRouter>,
  )
}

describe('ChatMagnetCard', () => {
  beforeEach(() => {
    node.addTorrent.mockReset()
  })

  afterEach(() => {
    cleanup()
    vi.restoreAllMocks()
  })

  it('renders_claimed_card_without_fetching_or_linking_magnet', () => {
    const { container } = renderCard('Vwallet')

    expect(node.addTorrent).not.toHaveBeenCalled()

    expect(screen.getByText('Movie')).toBeInTheDocument()
    expect(screen.getByText(/claimed name/i)).toBeInTheDocument()
    expect(screen.getByText('1.5 KiB')).toBeInTheDocument()
    expect(screen.getByText(/claimed size/i)).toBeInTheDocument()
    expect(
      screen.getByText(`${INFO_HASH.slice(0, 8)}…${INFO_HASH.slice(-8)}`),
    ).toBeInTheDocument()

    expect(container.textContent).not.toContain(MAGNET)
    expect(container.textContent).not.toContain('magnet:?')
    expect(container.textContent).not.toContain(INFO_HASH)
    expect(container.querySelector('a[href^="magnet:"]')).toBeNull()
    expect(container.querySelector('img')).toBeNull()
  })

  it('download_click_is_the_only_addTorrent_path', async () => {
    node.addTorrent.mockResolvedValue({
      sessionId: 'session-1',
      infoHash: INFO_HASH,
      name: 'Movie',
    })
    renderCard('Vwallet')

    expect(node.addTorrent).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: /download/i }))

    await waitFor(() =>
      expect(node.addTorrent).toHaveBeenCalledWith(MAGNET, 'magnet', 'Vwallet'),
    )
    expect(node.addTorrent).toHaveBeenCalledTimes(1)

    expect(await screen.findByText('Torrent added')).toBeInTheDocument()
    const link = screen.getByRole('link', { name: /torrents/i })
    expect(link).toHaveAttribute('href', '/torrents')
    expect(screen.getByTestId('location-probe')).toHaveTextContent('/chat')
    expect(screen.getByRole('button', { name: /download/i })).toBeDisabled()
  })

  it('ignores_double_click_while_download_is_pending', async () => {
    let resolveAdd: ((value: { sessionId: string; infoHash: string; name: string }) => void) | null =
      null
    node.addTorrent.mockImplementation(
      () =>
        new Promise(resolve => {
          resolveAdd = resolve
        }),
    )
    renderCard('Vwallet')
    const button = screen.getByRole('button', { name: /download/i })
    fireEvent.click(button)
    fireEvent.click(button)

    expect(node.addTorrent).toHaveBeenCalledTimes(1)
    expect(button).toBeDisabled()

    await act(async () => {
      resolveAdd?.({
        sessionId: 'session-1',
        infoHash: INFO_HASH,
        name: 'Movie',
      })
    })
    expect(await screen.findByText('Torrent added')).toBeInTheDocument()
    expect(node.addTorrent).toHaveBeenCalledTimes(1)
  })

  it('download_requires_wallet_address_and_shows_backend_errors', async () => {
    const { rerender } = render(
      <MemoryRouter initialEntries={['/chat']}>
        <ChatMagnetCard messageId="msg-1" card={CARD} walletAddress={null} />
      </MemoryRouter>,
    )

    const disabledButton = screen.getByRole('button', { name: /download/i })
    expect(disabledButton).toBeDisabled()
    expect(screen.getByText('Unlock a wallet address to download')).toBeInTheDocument()
    fireEvent.click(disabledButton)
    expect(node.addTorrent).not.toHaveBeenCalled()

    node.addTorrent.mockRejectedValueOnce(new Error('requires holding at least 100 VTR'))
    rerender(
      <MemoryRouter initialEntries={['/chat']}>
        <ChatMagnetCard messageId="msg-1" card={CARD} walletAddress="Vwallet" />
      </MemoryRouter>,
    )
    const button = screen.getByRole('button', { name: /download/i })
    expect(button).toBeEnabled()
    fireEvent.click(button)

    await waitFor(() =>
      expect(node.addTorrent).toHaveBeenCalledWith(MAGNET, 'magnet', 'Vwallet'),
    )
    expect(node.addTorrent).toHaveBeenCalledTimes(1)
    expect(await screen.findByText('requires holding at least 100 VTR')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /download/i })).toBeEnabled()
    expect(screen.queryByText('Torrent added')).not.toBeInTheDocument()
  })
})
