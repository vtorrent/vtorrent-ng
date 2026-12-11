// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TorrentAdoptPanel from './TorrentAdoptPanel'

const backend = vi.hoisted(() => ({
  adopt: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  adoptTorrent: backend.adopt,
}))

describe('torrent adopt panel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })
  afterEach(cleanup)

  it('adopts an existing torrent and shows the verified info hash', async () => {
    const infoHash = '0123456789abcdef0123456789abcdef01234567'
    backend.adopt.mockResolvedValue({
      infoHash,
      output: `Verified and adopted complete torrent ${infoHash}`,
    })
    render(<TorrentAdoptPanel />)

    fireEvent.change(screen.getByTestId('adopt-torrent-path'), {
      target: { value: '/tmp/payload.torrent' },
    })
    fireEvent.change(screen.getByTestId('adopt-torrent-download-dir'), {
      target: { value: '/tmp/downloads' },
    })
    fireEvent.click(screen.getByTestId('adopt-torrent-submit'))

    await waitFor(() =>
      expect(backend.adopt).toHaveBeenCalledWith('/tmp/payload.torrent', '/tmp/downloads'),
    )
    expect(await screen.findByTestId('adopt-torrent-info-hash')).toHaveTextContent(infoHash)
    expect(screen.getByTestId('adopt-torrent-output')).toHaveTextContent(
      `Verified and adopted complete torrent ${infoHash}`,
    )
  })

  it('requires a torrent file before invoking the backend', async () => {
    render(<TorrentAdoptPanel />)
    fireEvent.click(screen.getByTestId('adopt-torrent-submit'))

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Torrent file path is required',
    )
    expect(backend.adopt).not.toHaveBeenCalled()
  })

  it('shows an invalid path error from the backend', async () => {
    backend.adopt.mockRejectedValue(new Error('Torrent path must be an absolute path'))
    render(<TorrentAdoptPanel />)

    fireEvent.change(screen.getByTestId('adopt-torrent-path'), {
      target: { value: 'payload.torrent' },
    })
    fireEvent.click(screen.getByTestId('adopt-torrent-submit'))

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Torrent path must be an absolute path',
    )
    expect(screen.getByTestId('adopt-torrent-submit')).not.toBeDisabled()
  })

  it('shows an adoption failure without hiding the form', async () => {
    backend.adopt.mockRejectedValue(
      new Error('Torrent adoption refused: existing torrent data is incomplete, mismatched, or unsafe'),
    )
    render(<TorrentAdoptPanel />)

    fireEvent.change(screen.getByTestId('adopt-torrent-path'), {
      target: { value: '/tmp/payload.torrent' },
    })
    fireEvent.click(screen.getByTestId('adopt-torrent-submit'))

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Torrent adoption refused',
    )
    expect(screen.getByTestId('adopt-torrent-submit')).not.toBeDisabled()
  })
})
