// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import DashboardPage from './DashboardPage'

const defaultKeys = [{
  address: 'VTestAddress1234567890',
  label: 'Primary',
  isLegacyImport: false,
  isPq: false,
  balance: 100_000_000,
  createdAt: 0,
}]

interface DashboardWalletKey {
  address: string
  label: string
  isLegacyImport: boolean
  isPq: boolean
  watchOnly?: boolean
  balance: number
  createdAt: number
}

const wallet = vi.hoisted(() => ({
  has2FA: false,
  quote: vi.fn(),
  send: vi.fn(),
  keys: [] as DashboardWalletKey[],
  totalBalance: 100_000_000,
}))

vi.mock('../hooks/useWallet', () => ({
  useWallet: () => ({
    keys: wallet.keys,
    defaultAddress: 'VTestAddress1234567890',
    totalBalance: wallet.totalBalance,
    legacyImportCount: 0,
    has2FA: wallet.has2FA,
    generateAddress: vi.fn(),
    quoteVtr: wallet.quote,
    sendVtr: wallet.send,
  }),
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

vi.mock('../hooks/useNode', () => ({
  useNodeInfo: () => ({
    data: {
      blockHeight: 1,
      connections: 1,
      syncing: false,
      syncPercent: 100,
      mempoolSize: 0,
    },
    loading: false,
  }),
  useTransactions: () => ({
    data: [],
    loading: false,
    error: null,
    refresh: vi.fn(),
  }),
  createPaymentRequest: vi.fn(),
  parsePaymentUri: vi.fn(async (uri: string) => {
    const m = /^vtorrent:([^?]+)(?:\?(.*))?$/.exec(uri)
    if (!m) throw new Error('invalid payment URI')
    const q = new URLSearchParams(m[2] ?? '')
    const amount = q.get('amount')
    const exact = amount && /^\d*(\.\d{1,8})?$/.test(amount) ? Math.round(Number(amount) * 100_000_000) : null
    return {
      address: m[1],
      amountSats: exact,
      label: q.get('label'),
      message: q.get('message'),
      req: q.get('req'),
    }
  }),
  listPaymentRequests: vi.fn().mockResolvedValue([]),
  useStakingStatus: () => ({
    data: null,
    loading: false,
    error: null,
    refresh: vi.fn(),
  }),
}))

vi.mock('qrcode.react', () => ({
  default: () => <div data-testid="qr-code" />,
}))

describe('send review', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    wallet.keys = defaultKeys.map(key => ({ ...key }))
    wallet.totalBalance = 100_000_000
    wallet.quote.mockResolvedValue({
      quoteId: 'quote-1',
      fromAddress: 'VTestAddress1234567890',
      toAddress: 'VRecipient1234567890',
      amountSatoshis: 150_000_000,
      feeSatoshis: 1_000,
      totalDebitSatoshis: 150_001_000,
      changeSatoshis: 49_999_000,
      inputCount: 1,
      feeRate: 10,
      network: 'vtorrent-mainnet',
    })
    wallet.send.mockResolvedValue('a'.repeat(64))
  })
  afterEach(() => {
    wallet.has2FA = false
    cleanup()
  })

  it.each([false, true])('shows the backend quote before sending (2FA: %s)', async has2FA => {
    wallet.has2FA = has2FA
    render(
      <MemoryRouter>
        <DashboardPage />
      </MemoryRouter>
    )

    fireEvent.click(screen.getByRole('button', { name: 'Send VTR' }))
    fireEvent.change(screen.getByLabelText('Recipient Address'), {
      target: { value: 'VRecipient1234567890' },
    })
    fireEvent.change(screen.getByLabelText('Amount (VTR)'), {
      target: { value: '1.5' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Review' }))

    await waitFor(() => expect(wallet.quote).toHaveBeenCalledWith(
      'VRecipient1234567890',
      150_000_000
    ))
    expect(await screen.findByText('Review transaction')).toBeInTheDocument()
    expect(screen.getByText('Network fee')).toBeInTheDocument()
    expect(screen.getByText('0.00001 VTR')).toBeInTheDocument()
    expect(screen.getByText('1.50001 VTR')).toBeInTheDocument()

    const confirm = screen.getByRole('button', { name: 'Confirm & Send' })
    expect(confirm).toBeDisabled()
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), {
      target: { value: 'test-pass' },
    })
    if (has2FA) {
      expect(confirm).toBeDisabled()
      fireEvent.change(screen.getByLabelText('2FA code'), { target: { value: '123456' } })
    }
    expect(confirm).not.toBeDisabled()
    fireEvent.click(confirm)
    await waitFor(() => expect(wallet.send).toHaveBeenCalledWith(
      'VRecipient1234567890',
      150_000_000,
      'quote-1',
      'test-pass',
      has2FA ? '123456' : undefined
    ))
    expect(await screen.findByText('Transaction Sent')).toBeInTheDocument()
    expect(screen.getByText('a'.repeat(64))).toBeInTheDocument()
  })
})

describe('staking status card', () => {
  afterEach(cleanup)

  it('separates watch-only balances and hides Send for watched addresses', () => {
    wallet.keys = [
      ...defaultKeys.map(key => ({ ...key })),
      {
        address: 'VWatchedOnlyAddress1234567890',
        label: 'Treasury',
        isLegacyImport: false,
        isPq: false,
        watchOnly: true,
        balance: 200_000_000,
        createdAt: 0,
      },
    ]
    wallet.totalBalance = 100_000_000
    render(
      <MemoryRouter>
        <DashboardPage />
      </MemoryRouter>
    )
    expect(screen.getByText('Watched separately: 2 VTR')).toBeInTheDocument()
    expect(screen.getByText('1 watch-only')).toBeInTheDocument()
    const watchedCard = screen
      .getByText('VWatchedOnlyAddress1234567890')
      .closest('.rounded-lg') as HTMLElement
    expect(within(watchedCard).getByText('Read-only')).toBeInTheDocument()
    expect(within(watchedCard).queryByRole('button', { name: 'Send' })).not.toBeInTheDocument()
    const spendableCard = screen
      .getByText('VTestAddress1234567890')
      .closest('.rounded-lg') as HTMLElement
    expect(within(spendableCard).getByRole('button', { name: 'Send' })).toBeInTheDocument()
  })

  it('does not claim staking is active when the node is offline', () => {
    render(
      <MemoryRouter>
        <DashboardPage />
      </MemoryRouter>
    )

    // The mocked wallet holds no staking keys and the status feed returns
    // nothing, so the card must not advertise an active staker.
    expect(screen.getByText('Staking Status')).toBeInTheDocument()
    expect(screen.queryByText('Active')).not.toBeInTheDocument()
  })

  it('prefills the send form from a vtorrent payment URI and warns to confirm the address', async () => {
    render(<MemoryRouter><DashboardPage /></MemoryRouter>)
    fireEvent.click(screen.getByRole('button', { name: 'Send VTR' }))
    fireEvent.change(screen.getByLabelText('Recipient Address'), {
      target: { value: 'vtorrent:VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k?amount=1.5&label=Rent' },
    })
    await waitFor(() => expect(screen.getByLabelText('Recipient Address')).toHaveValue('VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k'))
    expect(screen.getByLabelText('Amount (VTR)')).toHaveValue('1.5')
    expect(screen.getByTestId('payment-uri-notice')).toHaveTextContent('Rent')
  })

  it('clears stale URI amount and notice on manual edits and shows notice for address-only URIs', async () => {
    render(<MemoryRouter><DashboardPage /></MemoryRouter>)
    fireEvent.click(screen.getByRole('button', { name: 'Send VTR' }))
    const recipient = screen.getByLabelText('Recipient Address')
    fireEvent.change(recipient, {
      target: { value: 'vtorrent:VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k?amount=1.5&label=Rent' },
    })
    await waitFor(() => expect(screen.getByLabelText('Amount (VTR)')).toHaveValue('1.5'))
    expect(screen.getByTestId('payment-uri-notice')).toHaveTextContent('Rent')
    fireEvent.change(recipient, {
      target: { value: 'vtorrent:VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k' },
    })
    await waitFor(() => expect(screen.getByTestId('payment-uri-notice')).toHaveTextContent('Confirm the resolved address'))
    expect(screen.getByLabelText('Amount (VTR)')).toHaveValue('')
    fireEvent.change(recipient, { target: { value: 'VMANUALADDRESS1234567890' } })
    expect(screen.queryByTestId('payment-uri-notice')).not.toBeInTheDocument()
  })
})
