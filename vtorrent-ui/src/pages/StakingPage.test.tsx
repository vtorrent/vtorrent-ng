// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ColdStakeKeys, PqColdStakeKeys, PqColdStakeSpendQuote } from '../hooks/useNode'
import StakingPage from './StakingPage'

const backend = vi.hoisted(() => ({
  addresses: vi.fn<() => { address: string; watchOnly?: boolean }[]>(),
  create: vi.fn<(locktime?: number, passphrase?: string) => Promise<ColdStakeKeys>>(),
  fund: vi.fn<(script: string, amount: number, passphrase?: string, otp?: string) => Promise<string>>(),
  createPq: vi.fn<(locktime?: number, passphrase?: string, label?: string) => Promise<PqColdStakeKeys>>(),
  importPq: vi.fn<(path: string, passphrase: string, label?: string) => Promise<PqColdStakeKeys>>(),
  contracts: vi.fn<() => Promise<PqColdStakeKeys[]>>(),
  revealPq: vi.fn<(script: string) => Promise<PqColdStakeKeys>>(),
  fundPq: vi.fn<(script: string, amount: number, passphrase?: string, otp?: string) => Promise<string>>(),
  quotePq: vi.fn<() => Promise<PqColdStakeSpendQuote>>(),
  spendPq: vi.fn<() => Promise<string>>(),
  start: vi.fn<(address: string, wif?: string, seed?: string) => Promise<unknown>>(),
  desktop: vi.fn<() => boolean>(),
}))

vi.mock('../hooks/useNode', () => ({
  useStakingStatus: () => ({ data: null, loading: false, error: null, refresh: vi.fn() }),
  useNodeInfo: () => ({ data: null, loading: false, error: null }),
  useStakeHealth: () => ({ data: null, loading: false, error: null, refresh: vi.fn() }),
  quoteConsolidation: vi.fn(),
  consolidateDust: vi.fn(),
  getConsolidationPolicy: async () => ({
    enabled: false,
    minDustUtxos: 2,
    maxFeeRate: 10,
    freshAddress: true,
  }),
  setConsolidationPolicy: async (policy: unknown) => policy,
  startStaking: backend.start,
  stopStaking: vi.fn(),
  createColdStake: backend.create,
  fundColdStake: backend.fund,
  createPqColdStake: backend.createPq,
  importPqColdStake: backend.importPq,
  getPqColdStakeContracts: backend.contracts,
  revealPqColdStakePackage: backend.revealPq,
  fundPqColdStake: backend.fundPq,
  quotePqColdStakeSpend: backend.quotePq,
  spendPqColdStake: backend.spendPq,
  getTransaction: vi.fn(),
}))

vi.mock('../hooks/useWallet', () => ({
  useWallet: () => ({ keys: backend.addresses(), totalBalance: 0, defaultAddress: 'VDefaultAddress' }),
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

vi.mock('../api', async importOriginal => ({
  ...await importOriginal<typeof import('../api')>(),
  isTauri: backend.desktop,
}))

const keys: ColdStakeKeys = {
  scriptPubkey: '63' + 'ab'.repeat(59),
  scriptHash: 'cd'.repeat(20),
  stakingWif: 'test-hot-key',
  spendingKeyFile: '/tmp/wallet.spending-key',
  stakingAddress: 'VStakingAddress',
  spendingAddress: 'VSpendingAddress',
  locktime: 0,
}

const pqKeys: PqColdStakeKeys = {
  scriptPubkey: '63' + 'ef'.repeat(59),
  scriptHash: '12'.repeat(20),
  hasStakingKey: true,
  stakingSeed: 'ab'.repeat(32),
  spendingKeyFile: '/tmp/wallet.pq-spending-key',
  stakingAddress: 'QStakingAddress',
  spendingAddress: 'QSpendingAddress',
  locktime: 0,
  label: 'Delegated',
  createdAt: 1,
}

const otherPqKeys: PqColdStakeKeys = {
  ...pqKeys,
  scriptPubkey: '63' + 'aa'.repeat(59),
  scriptHash: '34'.repeat(20),
  stakingAddress: 'QOtherStakingAddress',
  spendingAddress: 'QOtherSpendingAddress',
  label: 'Other',
  createdAt: 2,
}

function chooseLegacy() {
  fireEvent.click(screen.getByTestId('cold-stake-scheme-ecdsa'))
}

async function generate() {
  chooseLegacy()
  fireEvent.change(screen.getByPlaceholderText('Export passphrase for the spending-key file (min 8 characters)'), {
    target: { value: 'test-passphrase' },
  })
  fireEvent.click(screen.getByRole('button', { name: 'Generate key pair' }))
  await screen.findByText(keys.scriptPubkey)
}

async function generatePq() {
  fireEvent.change(screen.getByPlaceholderText('Export passphrase for the spending-key file (min 8 characters)'), {
    target: { value: 'test-passphrase' },
  })
  fireEvent.click(screen.getByRole('button', { name: 'Generate key pair' }))
  await screen.findByText(pqKeys.scriptPubkey)
}

function saveSpendingKey() {
  fireEvent.click(screen.getByTestId('cold-stake-saved-spending'))
}

describe('cold-stake panel', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    backend.addresses.mockReturnValue([])
    backend.desktop.mockReturnValue(false)
    backend.create.mockResolvedValue(keys)
    backend.fund.mockResolvedValue('test-funding-txid')
    backend.createPq.mockResolvedValue(pqKeys)
    backend.importPq.mockResolvedValue({ ...pqKeys, stakingSeed: undefined, hasStakingKey: false })
    backend.contracts.mockResolvedValue([])
    backend.revealPq.mockResolvedValue(pqKeys)
    backend.fundPq.mockResolvedValue('test-funding-txid')
    backend.start.mockResolvedValue({ owned: true })
  })
  afterEach(cleanup)

  it('labels the staking address selector when the wallet has several addresses', () => {
    backend.addresses.mockReturnValue([{ address: 'VDefaultAddress' }, { address: 'VSecondAddress' }])
    render(<StakingPage />)
    const selector = screen.getByRole('combobox', { name: 'Staking Address' })
    fireEvent.click(selector)
    fireEvent.click(screen.getByRole('option', { name: 'VSecondAddress' }))
    expect(selector).toHaveTextContent('VSecondAddress')
    expect(backend.start).not.toHaveBeenCalled()
  })

  it('excludes watch-only addresses from staking address choices', () => {
    backend.addresses.mockReturnValue([
      { address: 'VDefaultAddress' },
      { address: 'VSecondAddress' },
      { address: 'VWatchedAddress', watchOnly: true },
    ])
    render(<StakingPage />)
    fireEvent.click(screen.getByRole('combobox', { name: 'Staking Address' }))
    expect(screen.getByRole('option', { name: 'VDefaultAddress' })).toBeInTheDocument()
    expect(screen.getByRole('option', { name: 'VSecondAddress' })).toBeInTheDocument()
    expect(screen.queryByRole('option', { name: 'VWatchedAddress' })).not.toBeInTheDocument()
  })

  it('generates keys and funds the displayed raw script in browser mode', async () => {
    render(<StakingPage />)
    await generate()
    saveSpendingKey()
    expect(backend.create).toHaveBeenCalledWith(0, 'test-passphrase')
    expect(screen.getByText(keys.scriptHash)).toBeInTheDocument()
    expect(screen.queryByText('P2CS address (fund this)')).not.toBeInTheDocument()

    fireEvent.change(screen.getByPlaceholderText('Amount (VTR)'), { target: { value: '1.25' } })
    fireEvent.change(screen.getByPlaceholderText('Wallet passphrase'), { target: { value: 'test-passphrase' } })
    fireEvent.click(screen.getByRole('button', { name: 'Fund cold stake' }))

    await waitFor(() => expect(backend.fund).toHaveBeenCalledWith(keys.scriptPubkey, 125_000_000, 'test-passphrase', undefined))
    expect(await screen.findByText('Funding txid: test-funding-txid')).toBeInTheDocument()
  })

  it('passes desktop wallet authentication when funding', async () => {
    backend.desktop.mockReturnValue(true)
    render(<StakingPage />)
    await generate()
    saveSpendingKey()
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), { target: { value: 'wallet-pass' } })
    fireEvent.change(screen.getByLabelText('2FA code (if enabled)'), { target: { value: '123456' } })
    fireEvent.change(screen.getByLabelText('Amount (VTR)'), { target: { value: '1' } })
    fireEvent.click(screen.getByRole('button', { name: 'Fund cold stake' }))
    await waitFor(() => expect(backend.fund).toHaveBeenCalledWith(keys.scriptPubkey, 100_000_000, 'wallet-pass', '123456'))
    expect(await screen.findByText('Funding txid: test-funding-txid')).toBeInTheDocument()
  })

  it('rejects a non-positive amount before calling the backend', async () => {
    render(<StakingPage />)
    await generate()
    saveSpendingKey()
    fireEvent.change(screen.getByPlaceholderText('Amount (VTR)'), { target: { value: '0' } })
    fireEvent.click(screen.getByRole('button', { name: 'Fund cold stake' }))
    expect(await screen.findByText('Enter a positive VTR amount')).toBeInTheDocument()
    expect(backend.fund).not.toHaveBeenCalled()
  })

  it('shows a funding failure and allows retrying', async () => {
    backend.fund.mockRejectedValueOnce(new Error('Wallet locked'))
    render(<StakingPage />)
    await generate()
    saveSpendingKey()
    fireEvent.change(screen.getByPlaceholderText('Amount (VTR)'), { target: { value: '1' } })
    fireEvent.click(screen.getByRole('button', { name: 'Fund cold stake' }))
    expect(await screen.findByText('Wallet locked')).toBeInTheDocument()
    expect(screen.queryByText(/Funding txid:/)).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Fund cold stake' })).toBeEnabled()
    fireEvent.click(screen.getByRole('button', { name: 'Fund cold stake' }))
    expect(await screen.findByText('Funding txid: test-funding-txid')).toBeInTheDocument()
  })

  it('defaults to post-quantum and shows a package without a spending seed', async () => {
    backend.desktop.mockReturnValue(true)
    render(<StakingPage />)
    await generatePq()
    expect(backend.createPq).toHaveBeenCalledWith(0, 'test-passphrase', undefined)
    const packageText = screen.getByTestId('cold-stake-pq-package').textContent ?? ''
    expect(packageText).toContain(pqKeys.stakingSeed)
    expect(packageText).not.toContain('spendingSeed')
    expect(packageText).not.toContain('spending_seed')
  })

  it('funds a PQ contract only after the spending file is acknowledged', async () => {
    backend.desktop.mockReturnValue(true)
    render(<StakingPage />)
    await generatePq()
    fireEvent.change(screen.getByPlaceholderText('Amount (VTR)'), { target: { value: '1' } })
    fireEvent.click(screen.getByRole('button', { name: 'Fund cold stake' }))
    expect(backend.fundPq).not.toHaveBeenCalled()
    saveSpendingKey()
    fireEvent.click(screen.getByRole('button', { name: 'Fund cold stake' }))
    await waitFor(() => expect(backend.fundPq).toHaveBeenCalledWith(pqKeys.scriptPubkey, 100_000_000, '', undefined))
    expect(await screen.findByText('Funding txid: test-funding-txid')).toBeInTheDocument()
  })

  it('imports a PQ spending-key file', async () => {
    backend.desktop.mockReturnValue(true)
    render(<StakingPage />)
    fireEvent.change(screen.getByLabelText('Spending-key file'), { target: { value: '/tmp/key' } })
    fireEvent.change(screen.getByLabelText('File passphrase'), { target: { value: 'file-pass' } })
    fireEvent.click(screen.getByRole('button', { name: 'Import spending key' }))
    await waitFor(() => expect(backend.importPq).toHaveBeenCalledWith('/tmp/key', 'file-pass', undefined))
    expect(await screen.findByText(pqKeys.scriptPubkey)).toBeInTheDocument()
  })

  it('starts staking from a stored PQ contract without a seed', async () => {
    backend.desktop.mockReturnValue(true)
    backend.contracts.mockResolvedValue([{ ...pqKeys, stakingSeed: undefined }])
    render(<StakingPage />)
    await screen.findByText(pqKeys.scriptPubkey)
    fireEvent.click(screen.getByRole('button', { name: 'Start staking' }))
    await waitFor(() => expect(backend.start).toHaveBeenCalledWith(pqKeys.stakingAddress))
  })

  it('reveals a stored PQ package only when the user asks', async () => {
    backend.desktop.mockReturnValue(true)
    backend.contracts.mockResolvedValue([{ ...pqKeys, stakingSeed: undefined }])
    render(<StakingPage />)
    await screen.findByText(pqKeys.scriptPubkey)
    expect(screen.queryByTestId('cold-stake-pq-package')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Show package' }))
    await waitFor(() => expect(backend.revealPq).toHaveBeenCalledWith(pqKeys.scriptPubkey))
    expect(await screen.findByTestId('cold-stake-pq-package')).toHaveTextContent(pqKeys.stakingSeed ?? '')
  })

  it('parses a PQ delegate package and passes the seed', async () => {
    backend.desktop.mockReturnValue(true)
    render(<StakingPage />)
    fireEvent.click(screen.getByRole('button', { name: 'Run a staking node' }))
    fireEvent.change(screen.getByLabelText('Staking package'), {
      target: {
        value: JSON.stringify({
          kind: 'vtorrent-cold-stake-pq-staking',
          staking_address: pqKeys.stakingAddress,
          staking_seed: pqKeys.stakingSeed,
        }),
      },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Start staking with this key' }))
    await waitFor(() => expect(backend.start).toHaveBeenCalledWith(pqKeys.stakingAddress, undefined, pqKeys.stakingSeed))
  })

  it('tells web users that PQ cold staking needs the desktop app', () => {
    backend.desktop.mockReturnValue(false)
    render(<StakingPage />)
    expect(screen.getByTestId('cold-stake-pq-web-warning')).toBeInTheDocument()
    expect(screen.getByTestId('cold-stake-generate')).toBeDisabled()
  })

  it('resets scheme-specific state when switching between PQ and ECDSA', async () => {
    backend.desktop.mockReturnValue(true)
    render(<StakingPage />)
    await generatePq()
    expect(screen.getByText(pqKeys.scriptPubkey)).toBeInTheDocument()
    chooseLegacy()
    expect(screen.queryByText(pqKeys.scriptPubkey)).not.toBeInTheDocument()
    expect(
      screen.getByPlaceholderText('Export passphrase for the spending-key file (min 8 characters)'),
    ).toBeInTheDocument()
  })
  it('reviews and broadcasts a PQ cold-stake withdrawal', async () => {
    backend.desktop.mockReturnValue(true)
    backend.contracts.mockResolvedValue([pqKeys])
    backend.quotePq.mockResolvedValue({
      quoteId: 'quote-1', utxoTxid: 'ab'.repeat(32), utxoVout: 0,
      availableSatoshis: 100_000_000, amountSatoshis: 99_990_000,
      feeSatoshis: 10_000, changeSatoshis: 0, changeAddress: null,
      lockTime: 0, network: 'vtorrent-regtest',
    })
    backend.spendPq.mockResolvedValue('spend-txid')

    render(<StakingPage />)
    await screen.findByTestId(`pq-withdraw-${pqKeys.scriptHash}`)
    fireEvent.click(screen.getByTestId(`pq-withdraw-${pqKeys.scriptHash}`))
    fireEvent.change(screen.getByTestId('pq-withdraw-amount'), { target: { value: '99990000' } })
    fireEvent.change(screen.getByTestId('pq-withdraw-change'), { target: { value: '' } })
    fireEvent.click(screen.getByTestId('pq-withdraw-review'))
    await screen.findByTestId('pq-withdraw-quote')
    expect(backend.quotePq).toHaveBeenCalledWith(
      pqKeys.scriptPubkey,
      'VDefaultAddress',
      99_990_000,
      10_000,
      'VDefaultAddress',
    )
    fireEvent.change(screen.getByTestId('pq-withdraw-key-path'), { target: { value: '/tmp/key' } })
    fireEvent.change(screen.getByTestId('pq-withdraw-key-passphrase'), { target: { value: 'pass' } })
    fireEvent.click(screen.getByTestId('pq-withdraw-confirm'))
    await screen.findByTestId('pq-withdraw-txid')
    expect(backend.spendPq).toHaveBeenCalledWith('quote-1', '/tmp/key', 'pass')
  })

  it('resets the quote when another contract is selected', async () => {
    backend.desktop.mockReturnValue(true)
    backend.contracts.mockResolvedValue([pqKeys, otherPqKeys])
    backend.quotePq.mockResolvedValue({
      quoteId: 'quote-1', utxoTxid: 'ab'.repeat(32), utxoVout: 0,
      availableSatoshis: 100_000_000, amountSatoshis: 99_990_000,
      feeSatoshis: 10_000, changeSatoshis: 0, changeAddress: null,
      lockTime: 0, network: 'vtorrent-regtest',
    })

    render(<StakingPage />)
    await screen.findByTestId(`pq-withdraw-${pqKeys.scriptHash}`)
    fireEvent.click(screen.getByTestId(`pq-withdraw-${pqKeys.scriptHash}`))
    fireEvent.change(screen.getByTestId('pq-withdraw-amount'), { target: { value: '99990000' } })
    fireEvent.click(screen.getByTestId('pq-withdraw-review'))
    await screen.findByTestId('pq-withdraw-quote')

    fireEvent.click(screen.getByTestId(`pq-withdraw-${otherPqKeys.scriptHash}`))
    await screen.findByText('Withdraw from Other')
    expect(screen.queryByTestId('pq-withdraw-quote')).not.toBeInTheDocument()
  })

  it('clears a consumed quote after a failed confirmation', async () => {
    backend.desktop.mockReturnValue(true)
    backend.contracts.mockResolvedValue([pqKeys])
    backend.quotePq.mockResolvedValue({
      quoteId: 'quote-1', utxoTxid: 'ab'.repeat(32), utxoVout: 0,
      availableSatoshis: 100_000_000, amountSatoshis: 99_990_000,
      feeSatoshis: 10_000, changeSatoshis: 0, changeAddress: null,
      lockTime: 0, network: 'vtorrent-regtest',
    })
    backend.spendPq.mockRejectedValue(new Error('spending key passphrase is incorrect'))

    render(<StakingPage />)
    await screen.findByTestId(`pq-withdraw-${pqKeys.scriptHash}`)
    fireEvent.click(screen.getByTestId(`pq-withdraw-${pqKeys.scriptHash}`))
    fireEvent.change(screen.getByTestId('pq-withdraw-amount'), { target: { value: '99990000' } })
    fireEvent.click(screen.getByTestId('pq-withdraw-review'))
    await screen.findByTestId('pq-withdraw-quote')
    fireEvent.change(screen.getByTestId('pq-withdraw-key-path'), { target: { value: '/tmp/key' } })
    fireEvent.change(screen.getByTestId('pq-withdraw-key-passphrase'), { target: { value: 'wrong' } })
    fireEvent.click(screen.getByTestId('pq-withdraw-confirm'))

    await screen.findByTestId('pq-withdraw-error')
    expect(screen.queryByTestId('pq-withdraw-quote')).not.toBeInTheDocument()
    expect(screen.getByTestId('pq-withdraw-review')).not.toBeDisabled()
  })

})
