// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import EarningsPage from './EarningsPage'

const backend = vi.hoisted(() => ({
  getSummary: vi.fn(),
  getStatement: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  getEarningsSummary: backend.getSummary,
  getWalletStatement: backend.getStatement,
  exportWalletStatement: vi.fn(),
}))

vi.mock('../hooks/useWallet', () => ({
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

function summary(failedSessions: number) {
  return {
    window: '30d',
    staking: { rewardsSats: 0, blocks: 0 },
    torrents: {
      earnedSats: 0,
      paidSats: 0,
      sessions: 2,
      uploadedBytes: 0,
      downloadedBytes: 0,
      failedSessions,
    },
    swaps: { completed: 0, open: 0 },
    totalEarnedSats: 0,
    asOfHeight: 1,
  }
}

describe('EarningsPage payment failures', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    backend.getStatement.mockResolvedValue(null)
  })
  afterEach(cleanup)

  it('does not show the failed-session note when none failed', async () => {
    backend.getSummary.mockResolvedValueOnce(summary(0))
    render(<EarningsPage />)
    expect(await screen.findByText(/2 session\(s\)/)).toBeInTheDocument()
    expect(screen.queryByTestId('earnings-payment-failures')).not.toBeInTheDocument()
  })

  it('shows the failed-session note for one failed session', async () => {
    backend.getSummary.mockResolvedValueOnce(summary(1))
    render(<EarningsPage />)
    const note = await screen.findByTestId('earnings-payment-failures')
    expect(note).toHaveTextContent(
      '1 session needs payment attention — check Torrents for details.',
    )
  })

  it('uses plural wording for multiple failed sessions', async () => {
    backend.getSummary.mockResolvedValueOnce(summary(2))
    render(<EarningsPage />)
    const note = await screen.findByTestId('earnings-payment-failures')
    expect(note).toHaveTextContent(
      '2 sessions need payment attention — check Torrents for details.',
    )
  })
})
