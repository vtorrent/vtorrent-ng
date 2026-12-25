// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import ActivityPage from './ActivityPage'
import type { ActivityItem } from '../hooks/useNode'

const items: ActivityItem[] = [
  {
    txid: 'confirmed-tx',
    status: 'confirmed',
    txType: 'receive',
    amountSatoshis: 100_000_000,
    timestamp: 1_700_000_000,
    blockHeight: 10,
    confirmations: 3,
    feeSatoshis: 0,
  },
  {
    txid: 'pending-tx',
    status: 'pending',
    txType: 'send',
    amountSatoshis: 50_000_000,
    timestamp: 1_700_000_100,
    blockHeight: 0,
    confirmations: 0,
    feeSatoshis: 1_000,
  },
]

const state = vi.hoisted(() => ({
  data: [] as ActivityItem[],
  error: null as string | null,
}))

const backend = vi.hoisted(() => ({
  exportStatement: vi.fn(),
  save: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  useActivity: () => ({
    data: state.data,
    loading: false,
    error: state.error,
    refresh: vi.fn(),
  }),
  exportWalletStatement: backend.exportStatement,
}))

vi.mock('../utils/walletStatement', () => ({
  saveWalletStatementFile: backend.save,
}))

vi.mock('../hooks/useWallet', () => ({
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

describe('activity page', () => {
  afterEach(cleanup)
  beforeEach(() => {
    vi.resetAllMocks()
    state.data = items
    state.error = null
    backend.exportStatement.mockResolvedValue('{"transactions":[]}')
    backend.save.mockImplementation(
      async (_options: unknown, fetchText: () => Promise<string>) => {
        await fetchText()
        return 'vtorrent-statement.csv'
      }
    )
  })

  it('shows confirmed and pending activity and opens details', () => {
    render(
      <MemoryRouter initialEntries={['/activity']}>
        <ActivityPage />
      </MemoryRouter>
    )

    expect(screen.getByText('confirmed-tx')).toBeInTheDocument()
    expect(screen.getByText('pending-tx')).toBeInTheDocument()
    expect(screen.getAllByText('Confirmed').length).toBeGreaterThan(0)
    expect(screen.getAllByText('Pending').length).toBeGreaterThan(0)

    fireEvent.click(screen.getByText('pending-tx').closest('button')!)
    expect(screen.getByRole('heading', { name: 'Transaction details' })).toBeInTheDocument()
    expect(screen.getByText(/This transaction is in the mempool/)).toBeInTheDocument()
  })

  it('explains when a linked transaction is outside the window', () => {
    render(
      <MemoryRouter initialEntries={['/activity?txid=missing-tx']}>
        <ActivityPage />
      </MemoryRouter>
    )
    expect(screen.getByText(/not in the recent activity window/)).toBeInTheDocument()
  })

  it('filters by search text', () => {
    render(
      <MemoryRouter initialEntries={['/activity']}>
        <ActivityPage />
      </MemoryRouter>
    )
    fireEvent.change(screen.getByPlaceholderText('Search by txid or type'), {
      target: { value: 'pending-tx' },
    })
    expect(screen.queryByText('confirmed-tx')).not.toBeInTheDocument()
    expect(screen.getByText('pending-tx')).toBeInTheDocument()
  })

  it('exports full history as CSV using the shared save flow', async () => {
    render(
      <MemoryRouter initialEntries={['/activity']}>
        <ActivityPage />
      </MemoryRouter>
    )
    fireEvent.click(screen.getByRole('button', { name: /Export CSV/ }))
    expect(await screen.findByText(/Exports include full confirmed financial history/)).toBeInTheDocument()
    await waitFor(() =>
      expect(backend.save).toHaveBeenCalledWith(
        expect.objectContaining({ format: 'csv' }),
        expect.any(Function)
      )
    )
    expect(backend.exportStatement).toHaveBeenCalledWith(
      expect.objectContaining({ format: 'csv' })
    )
  })

  it('shows an export failure instead of a false success', async () => {
    backend.exportStatement.mockRejectedValueOnce(new Error('RPC down'))
    render(
      <MemoryRouter initialEntries={['/activity']}>
        <ActivityPage />
      </MemoryRouter>
    )
    fireEvent.click(screen.getByRole('button', { name: /Export CSV/ }))
    expect(await screen.findByText('RPC down')).toBeInTheDocument()
  })
})

describe('activity load failure', () => {
  afterEach(cleanup)

  it('does not claim there are no matching transactions when loading failed', () => {
    // The error card already explains the failure; an empty-state line below it
    // says "No transactions match this filter", which is false — the data was
    // never loaded.
    state.data = []
    state.error = 'Cannot reach the node. Check that it is running, then try again.'
    render(
      <MemoryRouter initialEntries={['/activity']}>
        <ActivityPage />
      </MemoryRouter>
    )
    expect(screen.getByText(/Cannot reach the node/)).toBeInTheDocument()
    expect(screen.queryByText('No transactions match this filter.')).not.toBeInTheDocument()
  })

  it('still shows the empty state when the load succeeded', () => {
    state.data = []
    state.error = null
    render(
      <MemoryRouter initialEntries={['/activity']}>
        <ActivityPage />
      </MemoryRouter>
    )
    expect(screen.getByText('No transactions match this filter.')).toBeInTheDocument()
  })
})
