// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TorrentCreatorPanel from './TorrentCreatorPanel'

const backend = vi.hoisted(() => ({
  create: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  createTorrent: backend.create,
}))

describe('torrent creator panel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })
  afterEach(cleanup)

  it('passes the source, announce list, output, and options to the backend', async () => {
    backend.create.mockResolvedValue({
      infoHash: '0123456789abcdef0123456789abcdef01234567',
      name: 'payload.bin',
      pieceCount: 2,
      pieceLength: 524288,
      totalSize: 1048576,
      fileCount: 1,
      outputPath: '/tmp/payload.torrent',
    })
    render(<TorrentCreatorPanel />)

    fireEvent.change(screen.getByTestId('torrent-creator-source'), {
      target: { value: '/tmp/payload.bin' },
    })
    fireEvent.change(screen.getByTestId('torrent-creator-announce'), {
      target: { value: 'http://127.0.0.1:8000/announce' },
    })
    fireEvent.change(screen.getByTestId('torrent-creator-extra-announce'), {
      target: { value: 'udp://backup.example:6969/announce\n\n' },
    })
    fireEvent.change(screen.getByTestId('torrent-creator-output'), {
      target: { value: '/tmp/payload.torrent' },
    })
    fireEvent.change(screen.getByTestId('torrent-creator-piece-length'), {
      target: { value: '512' },
    })
    fireEvent.click(screen.getByTestId('torrent-creator-private'))
    fireEvent.click(screen.getByTestId('torrent-creator-submit'))

    await waitFor(() => expect(backend.create).toHaveBeenCalledWith({
      source: '/tmp/payload.bin',
      announce: 'http://127.0.0.1:8000/announce',
      announceList: ['udp://backup.example:6969/announce'],
      output: '/tmp/payload.torrent',
      pieceLength: 524288,
      private: true,
    }))
    expect(await screen.findByTestId('torrent-creator-info-hash')).toHaveTextContent(
      '0123456789abcdef0123456789abcdef01234567',
    )
    expect(screen.getByTestId('torrent-creator-pieces')).toHaveTextContent('2 × 512 KB')
    expect(screen.getByTestId('torrent-creator-output-path')).toHaveTextContent('/tmp/payload.torrent')
  })

  it('shows the backend error and keeps the form usable', async () => {
    backend.create.mockRejectedValue(new Error('Source path must be an absolute path'))
    render(<TorrentCreatorPanel />)

    fireEvent.change(screen.getByTestId('torrent-creator-source'), {
      target: { value: 'payload.bin' },
    })
    fireEvent.change(screen.getByTestId('torrent-creator-announce'), {
      target: { value: 'http://127.0.0.1:8000/announce' },
    })
    fireEvent.change(screen.getByTestId('torrent-creator-output'), {
      target: { value: '/tmp/payload.torrent' },
    })
    fireEvent.click(screen.getByTestId('torrent-creator-submit'))

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Source path must be an absolute path',
    )
    await waitFor(() => expect(screen.getByTestId('torrent-creator-submit')).not.toBeDisabled())
  })

  it('rejects an out-of-range piece length before invoking the backend', async () => {
    render(<TorrentCreatorPanel />)
    fireEvent.change(screen.getByTestId('torrent-creator-source'), {
      target: { value: '/tmp/payload.bin' },
    })
    fireEvent.change(screen.getByTestId('torrent-creator-announce'), {
      target: { value: 'http://127.0.0.1:8000/announce' },
    })
    fireEvent.change(screen.getByTestId('torrent-creator-output'), {
      target: { value: '/tmp/payload.torrent' },
    })
    fireEvent.change(screen.getByTestId('torrent-creator-piece-length'), {
      target: { value: '4' },
    })
    fireEvent.click(screen.getByTestId('torrent-creator-submit'))

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Piece length must be between 16 and 16384 KiB',
    )
    expect(backend.create).not.toHaveBeenCalled()
  })
})
