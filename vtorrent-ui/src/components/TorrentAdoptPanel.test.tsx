// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TorrentAdoptPanel from './TorrentAdoptPanel'

const backend = vi.hoisted(() => ({
  adopt: vi.fn(),
  migrate: vi.fn(),
  add: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  adoptTorrent: backend.adopt,
  migrateTorrent: backend.migrate,
  addTorrent: backend.add,
}))

const INFO_HASH = '0123456789abcdef0123456789abcdef01234567'

describe('torrent adopt panel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    backend.add.mockResolvedValue({
      sessionId: 'session-1',
      infoHash: INFO_HASH,
      name: 'payload.bin',
    })
  })
  afterEach(cleanup)

  it('adopts an existing torrent, adds it, and shows the verified info hash', async () => {
    backend.adopt.mockResolvedValue({
      infoHash: INFO_HASH,
      output: `Verified and adopted complete torrent ${INFO_HASH}`,
      torrentBase64: 'ZGU=',
      downloadDir: '/tmp/downloads',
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
    await waitFor(() => expect(backend.add).toHaveBeenCalledWith('ZGU=', 'file', '', '/tmp/downloads'))
    expect(await screen.findByTestId('adopt-torrent-info-hash')).toHaveTextContent(INFO_HASH)
    expect(screen.getByTestId('adopt-torrent-output')).toHaveTextContent(
      `Verified and adopted complete torrent ${INFO_HASH}`,
    )
    expect(screen.getByTestId('adopt-torrent-added')).toHaveTextContent(
      'Added to the download list and seeding.',
    )
  })

  it('migrates verified pieces from a legacy partial directory and adds the result', async () => {
    backend.migrate.mockResolvedValue({
      infoHash: INFO_HASH,
      copiedPieces: 12,
      missingPieces: 3,
      output: 'Copied 12 verified pieces; 3 pieces need downloading',
      torrentBase64: 'ZGU=',
      downloadDir: '/tmp/downloads',
    })
    render(<TorrentAdoptPanel />)

    fireEvent.change(screen.getByTestId('adopt-torrent-path'), {
      target: { value: '/tmp/payload.torrent' },
    })
    fireEvent.change(screen.getByTestId('adopt-torrent-download-dir'), {
      target: { value: '/tmp/downloads' },
    })
    fireEvent.change(screen.getByTestId('adopt-torrent-source-dir'), {
      target: { value: '/tmp/legacy' },
    })
    fireEvent.click(screen.getByTestId('adopt-torrent-submit'))

    await waitFor(() =>
      expect(backend.migrate).toHaveBeenCalledWith(
        '/tmp/payload.torrent',
        '/tmp/legacy',
        '/tmp/downloads',
      ),
    )
    expect(backend.adopt).not.toHaveBeenCalled()
    expect(await screen.findByTestId('adopt-torrent-pieces')).toHaveTextContent(
      '12 copied, 3 to download',
    )
    expect(screen.getByTestId('adopt-torrent-added')).toBeInTheDocument()
  })

  it('keeps the adoption result when adding the torrent fails', async () => {
    backend.adopt.mockResolvedValue({
      infoHash: INFO_HASH,
      output: `Verified and adopted complete torrent ${INFO_HASH}`,
      torrentBase64: 'ZGU=',
      downloadDir: '/tmp/downloads',
    })
    backend.add.mockRejectedValue(new Error('wallet is locked'))
    render(<TorrentAdoptPanel />)

    fireEvent.change(screen.getByTestId('adopt-torrent-path'), {
      target: { value: '/tmp/payload.torrent' },
    })
    fireEvent.click(screen.getByTestId('adopt-torrent-submit'))

    expect(await screen.findByTestId('adopt-torrent-info-hash')).toHaveTextContent(INFO_HASH)
    expect(await screen.findByRole('status')).toHaveTextContent('wallet is locked')
    expect(screen.queryByTestId('adopt-torrent-added')).not.toBeInTheDocument()
  })

  it('requires a torrent file before invoking the backend', async () => {
    render(<TorrentAdoptPanel />)
    fireEvent.click(screen.getByTestId('adopt-torrent-submit'))

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Torrent file path is required',
    )
    expect(backend.adopt).not.toHaveBeenCalled()
    expect(backend.migrate).not.toHaveBeenCalled()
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
