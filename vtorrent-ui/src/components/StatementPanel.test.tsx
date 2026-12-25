// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import StatementPanel from './StatementPanel'
import type { WalletStatement } from '../hooks/useNode'

const backend = vi.hoisted(() => ({
  getStatement: vi.fn(),
  exportStatement: vi.fn(),
  save: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  getWalletStatement: backend.getStatement,
  exportWalletStatement: backend.exportStatement,
}))

vi.mock('../utils/walletStatement', () => ({
  saveWalletStatementFile: backend.save,
}))

vi.mock('../hooks/useWallet', () => ({
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

const statement: WalletStatement = {
  from: 1_767_225_600,
  to: 1_769_000_000,
  asOfHeight: 12,
  asOfTimestamp: 1_769_000_000,
  scanFromHeight: 0,
  historyTruncated: false,
  openingBalanceSats: 100_000_000,
  closingBalanceSats: 90_000_000,
  totalInSats: 0,
  totalOutSats: 10_000_000,
  totalFeesSats: 1_000,
  earnings: {
    window: 'custom',
    staking: { rewardsSats: 0, blocks: 0 },
    torrents: {
      earnedSats: 0,
      paidSats: 0,
      sessions: 0,
      uploadedBytes: 0,
      downloadedBytes: 0,
      failedSessions: 0,
    },
    swaps: { completed: 0, open: 0 },
    totalEarnedSats: 0,
    asOfHeight: 12,
  },
  transactions: [
    {
      txid: 'abc123',
      blockHeight: 2,
      timestamp: 1_768_000_000,
      date: '2026-01-07T00:00:00Z',
      confirmations: 11,
      direction: 'out',
      category: 'send',
      amountSats: 10_000_000,
      amountVtr: '0.10000000',
      feeSats: 1_000,
      feeVtr: '0.00001000',
      netSats: -10_001_000,
      counterparty: 'Bob',
      note: 'lunch',
    },
  ],
}

describe('StatementPanel', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    backend.getStatement.mockResolvedValue(statement)
    backend.exportStatement.mockImplementation(async ({ format }: { format: string }) =>
      format === 'csv' ? 'date,txid\nabc,1\n' : '{"transactions":[]}'
    )
    backend.save.mockImplementation(
      async (_options: unknown, fetchText: () => Promise<string>) => {
        await fetchText()
        return 'vtorrent-statement.csv'
      }
    )
  })
  afterEach(cleanup)

  it('renders opening/closing flows, earnings, and transaction rows', async () => {
    render(<StatementPanel />)
    expect(await screen.findByText(/as of block 12/)).toBeInTheDocument()
    expect(screen.getAllByText('1 VTR').length).toBeGreaterThan(0)
    expect(screen.getAllByText('0.9 VTR').length).toBeGreaterThan(0)
    expect(screen.getByText('abc123')).toBeInTheDocument()
    expect(screen.getByText('send')).toBeInTheDocument()
    expect(screen.getByText('Bob · lunch')).toBeInTheDocument()
    expect(screen.getByText(/Statement exports include full financial history/)).toBeInTheDocument()
  })

  it('exports backend-rendered CSV and JSON for the current range', async () => {
    render(<StatementPanel />)
    await screen.findByText(/as of block 12/)
    fireEvent.click(screen.getByRole('button', { name: /Export CSV/ }))
    await waitFor(() =>
      expect(backend.save).toHaveBeenCalledWith(
        expect.objectContaining({ includeNotes: false, format: 'csv' }),
        expect.any(Function)
      )
    )
    expect(backend.exportStatement).toHaveBeenCalledWith(
      expect.objectContaining({ includeNotes: false, format: 'csv' })
    )

    fireEvent.click(screen.getByRole('button', { name: /Export JSON/ }))
    await waitFor(() =>
      expect(backend.save).toHaveBeenLastCalledWith(
        expect.objectContaining({ includeNotes: false, format: 'json' }),
        expect.any(Function)
      )
    )
    expect(backend.exportStatement).toHaveBeenLastCalledWith(
      expect.objectContaining({ includeNotes: false, format: 'json' })
    )
  })

  it('reports an export failure without downloading', async () => {
    backend.exportStatement.mockRejectedValueOnce(new Error('RPC down'))
    render(<StatementPanel />)
    await screen.findByText(/as of block 12/)
    fireEvent.click(screen.getByRole('button', { name: /Export CSV/ }))
    expect(await screen.findByText(/RPC down/)).toBeInTheDocument()
  })

  it('refetches with opt-in notes and supports the all-history preset', async () => {
    render(<StatementPanel />)
    await screen.findByText(/as of block 12/)
    backend.getStatement.mockClear()

    fireEvent.click(screen.getByRole('checkbox', { name: /Include local transaction notes/ }))
    await waitFor(() =>
      expect(backend.getStatement).toHaveBeenCalledWith(
        expect.objectContaining({ includeNotes: true })
      )
    )

    backend.getStatement.mockClear()
    fireEvent.click(screen.getByRole('button', { name: 'all' }))
    await waitFor(() =>
      expect(backend.getStatement).toHaveBeenCalledWith({
        from: undefined,
        to: undefined,
        includeNotes: true,
      })
    )
  })

  it('reports an inverted date range without fetching', async () => {
    render(<StatementPanel />)
    await screen.findByText(/as of block 12/)
    backend.getStatement.mockClear()
    fireEvent.change(screen.getByLabelText('From (UTC)'), {
      target: { value: '2999-01-01' },
    })
    expect(await screen.findByText(/Start date must be on or before end date/)).toBeInTheDocument()
    expect(backend.getStatement).not.toHaveBeenCalled()
  })
})
