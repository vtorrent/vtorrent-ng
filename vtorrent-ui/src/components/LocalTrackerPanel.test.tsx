// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import LocalTrackerPanel from './LocalTrackerPanel'

const backend = vi.hoisted(() => ({
  status: vi.fn(),
  start: vi.fn(),
  stop: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  useLocalTracker: () => backend.status(),
  startLocalTracker: backend.start,
  stopLocalTracker: backend.stop,
}))

function trackerState(
  overrides: Partial<{
    running: boolean
    bindAddress: string
    boundAddress: string | null
    announceUrl: string | null
    scrapeUrl: string | null
  }> = {},
) {
  return {
    data: {
      running: false,
      bindAddress: '127.0.0.1:0',
      boundAddress: null,
      announceUrl: null,
      scrapeUrl: null,
      ...overrides,
    },
    loading: false,
    error: null,
    refresh: vi.fn(),
  }
}

describe('local tracker panel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    backend.status.mockReturnValue(trackerState())
    backend.start.mockResolvedValue(
      trackerState({
        running: true,
        bindAddress: '127.0.0.1:7777',
        boundAddress: '127.0.0.1:7777',
        announceUrl: 'http://127.0.0.1:7777/announce',
        scrapeUrl: 'http://127.0.0.1:7777/scrape',
      }).data,
    )
    backend.stop.mockResolvedValue(trackerState().data)
  })
  afterEach(cleanup)

  it('starts the tracker on the requested loopback address', async () => {
    render(<LocalTrackerPanel />)
    fireEvent.change(screen.getByTestId('tracker-port'), {
      target: { value: '7777' },
    })
    fireEvent.click(screen.getByTestId('tracker-start'))

    await waitFor(() =>
      expect(backend.start).toHaveBeenCalledWith('127.0.0.1:7777'),
    )
  })

  it('shows the bound address and announce URLs while running', () => {
    backend.status.mockReturnValue(
      trackerState({
        running: true,
        bindAddress: '127.0.0.1:7777',
        boundAddress: '127.0.0.1:7777',
        announceUrl: 'http://127.0.0.1:7777/announce',
        scrapeUrl: 'http://127.0.0.1:7777/scrape',
      }),
    )
    render(<LocalTrackerPanel />)

    expect(screen.getByTestId('tracker-status')).toHaveTextContent(
      'Running on 127.0.0.1:7777',
    )
    expect(screen.getByTestId('tracker-status')).toHaveTextContent(
      'http://127.0.0.1:7777/announce',
    )
    expect(screen.getByTestId('tracker-stop')).toBeInTheDocument()
    expect(screen.queryByTestId('tracker-start')).not.toBeInTheDocument()
  })

  it('stops the running tracker', async () => {
    backend.status.mockReturnValue(
      trackerState({
        running: true,
        bindAddress: '127.0.0.1:7777',
        boundAddress: '127.0.0.1:7777',
        announceUrl: 'http://127.0.0.1:7777/announce',
        scrapeUrl: 'http://127.0.0.1:7777/scrape',
      }),
    )
    render(<LocalTrackerPanel />)
    fireEvent.click(screen.getByTestId('tracker-stop'))

    await waitFor(() => expect(backend.stop).toHaveBeenCalled())
  })

  it('shows a start failure without hiding the form', async () => {
    backend.start.mockRejectedValue(new Error('The local tracker currently binds loopback addresses only'))
    render(<LocalTrackerPanel />)
    fireEvent.click(screen.getByTestId('tracker-start'))

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'loopback addresses only',
    )
    expect(screen.getByTestId('tracker-start')).not.toBeDisabled()
  })
})
