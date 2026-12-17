// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import TorrentPaymentFailureNotice from './TorrentPaymentFailureNotice'

const backend = vi.hoisted(() => ({
  retry: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  retryTorrentIncentivePayment: backend.retry,
}))

const healthy = {
  id: 'torrent-1',
  name: 'Test torrent',
  vtrFailedPaymentPeers: 0,
  vtrLastPaymentError: null,
  vtrNextPaymentRetryAt: 0,
}

const failed = {
  ...healthy,
  vtrFailedPaymentPeers: 2,
  vtrLastPaymentError: 'insufficient funds',
  vtrNextPaymentRetryAt: 1_700_000_000,
}

describe('TorrentPaymentFailureNotice', () => {
  beforeEach(() => {
    vi.resetAllMocks()
  })
  afterEach(cleanup)

  it('renders nothing for a healthy torrent', () => {
    const { container } = render(<TorrentPaymentFailureNotice torrent={healthy} />)
    expect(container).toBeEmptyDOMElement()
    expect(screen.queryByTestId('torrent-payment-failure-torrent-1')).not.toBeInTheDocument()
  })

  it('shows failed peers, reason, and formatted retry time', () => {
    render(<TorrentPaymentFailureNotice torrent={failed} />)
    const notice = screen.getByTestId('torrent-payment-failure-torrent-1')
    expect(notice).toHaveTextContent(/2 peers failed/)
    expect(notice).toHaveTextContent('insufficient funds')
    expect(notice).toHaveTextContent(
      new Date(1_700_000_000 * 1000).toLocaleString(),
    )
    expect(screen.getByTestId('torrent-retry-payment-torrent-1')).toHaveTextContent(
      'Retry payment',
    )
  })

  it('handles singular failures, error-only notices, and literal error text', () => {
    const { rerender } = render(
      <TorrentPaymentFailureNotice
        torrent={{
          ...healthy,
          vtrFailedPaymentPeers: 1,
          vtrLastPaymentError: '<b>wallet locked</b>',
        }}
      />,
    )
    const notice = screen.getByTestId('torrent-payment-failure-torrent-1')
    expect(notice).toHaveTextContent(/1 peer failed/)
    expect(notice).toHaveTextContent('<b>wallet locked</b>')
    expect(notice.querySelector('b')).toBeNull()
    expect(notice).not.toHaveTextContent(/Next retry/i)

    rerender(
      <TorrentPaymentFailureNotice
        torrent={{
          ...healthy,
          vtrFailedPaymentPeers: 0,
          vtrLastPaymentError: 'wallet locked',
        }}
      />,
    )
    expect(screen.getByTestId('torrent-payment-failure-torrent-1')).toHaveTextContent(
      'wallet locked',
    )
  })

  it('retries once, disables while pending, and reports success', async () => {
    let resolveRetry!: (value: { success: boolean; message: string }) => void
    backend.retry.mockReturnValueOnce(
      new Promise(resolve => {
        resolveRetry = resolve
      }),
    )
    const onRetried = vi.fn()
    render(<TorrentPaymentFailureNotice torrent={failed} onRetried={onRetried} />)

    const button = screen.getByTestId('torrent-retry-payment-torrent-1')
    fireEvent.click(button)
    fireEvent.click(button)

    expect(backend.retry).toHaveBeenCalledTimes(1)
    expect(backend.retry).toHaveBeenCalledWith('torrent-1')
    expect(button).toBeDisabled()

    resolveRetry({ success: true, message: 'payment retry requested' })
    expect(
      await screen.findByText('Retry requested; the next settlement pass will retry.'),
    ).toBeInTheDocument()
    await waitFor(() => expect(onRetried).toHaveBeenCalledTimes(1))
    expect(button).not.toBeDisabled()
  })

  it('shows an inline error and re-enables after rejection', async () => {
    backend.retry.mockRejectedValueOnce(new Error('wallet locked'))
    const onRetried = vi.fn()
    render(<TorrentPaymentFailureNotice torrent={failed} onRetried={onRetried} />)

    const button = screen.getByTestId('torrent-retry-payment-torrent-1')
    fireEvent.click(button)

    expect(await screen.findByText('wallet locked')).toBeInTheDocument()
    expect(button).not.toBeDisabled()
    expect(backend.retry).toHaveBeenCalledTimes(1)
    expect(onRetried).not.toHaveBeenCalled()
  })
})
