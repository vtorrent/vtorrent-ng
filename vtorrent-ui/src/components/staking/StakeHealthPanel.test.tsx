// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import StakeHealthPanel from './StakeHealthPanel'
import type { StakeHealth } from '../../hooks/useNode'

const state = vi.hoisted(() => ({
  health: null as StakeHealth | null,
  error: null as string | null,
  loading: false,
}))

const backend = vi.hoisted(() => ({
  quote: vi.fn(),
  consolidate: vi.fn(),
  getPolicy: vi.fn(),
  setPolicy: vi.fn(),
}))

vi.mock('../../hooks/useNode', () => ({
  useStakeHealth: () => ({
    data: state.health,
    loading: state.loading,
    error: state.error,
    refresh: vi.fn(),
  }),
  quoteConsolidation: backend.quote,
  consolidateDust: backend.consolidate,
  getConsolidationPolicy: backend.getPolicy,
  setConsolidationPolicy: backend.setPolicy,
}))

vi.mock('../../hooks/useWallet', () => ({
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

vi.mock('../../api', async importOriginal => {
  const actual = await importOriginal<typeof import('../../api')>()
  return { ...actual, isTauri: () => true }
})

const health: StakeHealth = {
  address: 'VStakingAddress',
  asOfTimestamp: 1_700_100_000,
  minStakeAmountSats: 100_000_000,
  minStakeAgeSeconds: 21_600,
  maxStakeAgeSeconds: 518_400,
  totalStakingSats: 580_000_000,
  eligibleStakingSats: 200_000_000,
  effectiveStakeWeightSats: 200_000_000,
  eligibleFraction: 200 / 580,
  eligibleUtxos: 1,
  immatureUtxos: 1,
  immatureSats: 150_000_000,
  expiredUtxos: 1,
  expiredSats: 120_000_000,
  dustUtxos: 2,
  dustSats: 110_000_000,
  nextMaturityAt: 1_700_118_000,
  nextMaturityInSeconds: 18_000,
  expectedRewardPerDay: 27_397.26,
  consolidation: {
    recommended: true,
    dustUtxos: 2,
    dustSats: 110_000_000,
    minOutputSats: 100_000_000,
    dustCanFormStakeable: true,
    reason: '2 dust UTXO(s) total 1.1 VTR, enough to form a stakeable output.',
    timingGuidance: 'Consolidate just after a successful stake: age resets.',
    feeGuidance: 'Consolidation costs a network fee; nothing is sent automatically.',
    privacyGuidance: 'Merging UTXOs links them on-chain (common-input-ownership).',
  },
  utxos: [
    {
      txid: 'a'.repeat(64),
      vout: 0,
      valueSats: 200_000_000,
      blockHeight: 5,
      blockTimestamp: 1_700_070_000,
      coinAgeSeconds: 30_000,
      status: 'eligible',
      nextEligibleAt: null,
      secondsUntilEligible: null,
    },
    {
      txid: 'b'.repeat(64),
      vout: 1,
      valueSats: 150_000_000,
      blockHeight: 6,
      blockTimestamp: 1_700_096_400,
      coinAgeSeconds: 3_600,
      status: 'immature',
      nextEligibleAt: 1_700_118_000,
      secondsUntilEligible: 18_000,
    },
    {
      txid: 'c'.repeat(64),
      vout: 0,
      valueSats: 50_000_000,
      blockHeight: 7,
      blockTimestamp: 1_700_070_000,
      coinAgeSeconds: 30_000,
      status: 'dust',
      nextEligibleAt: null,
      secondsUntilEligible: null,
    },
    {
      txid: 'd'.repeat(64),
      vout: 0,
      valueSats: 120_000_000,
      blockHeight: 8,
      blockTimestamp: 1_699_495_200,
      coinAgeSeconds: 604_800,
      status: 'expired',
      nextEligibleAt: null,
      secondsUntilEligible: null,
    },
  ],
}

beforeEach(() => {
  backend.getPolicy.mockReset()
  backend.setPolicy.mockReset()
  backend.getPolicy.mockResolvedValue({
    enabled: false,
    minDustUtxos: 2,
    maxFeeRate: 10,
    freshAddress: true,
  })
  backend.setPolicy.mockImplementation(async (policy: unknown) => policy)
})

afterEach(cleanup)

describe('StakeHealthPanel', () => {
  const quote = {
    destination: 'VStakingAddress',
    inputs: [{ txid: 'c'.repeat(64), vout: 0, valueSats: 60_000_000 }],
    inputCount: 2,
    inputSats: 120_000_000,
    feeSats: 10_000,
    feeRate: 1,
    outputSats: 119_990_000,
    minStakeAmountSats: 100_000_000,
    meetsMinimum: true,
    warning: null,
    quoteId: 'cons-quote-1',
    expiresAt: 1_700_100_300,
  }

  it('previews and confirms dust consolidation only after explicit consent and passphrase', async () => {
    state.health = health
    state.error = null
    state.loading = false
    backend.quote.mockReset()
    backend.consolidate.mockReset()
    backend.quote.mockResolvedValueOnce(quote)
    backend.consolidate.mockResolvedValueOnce({
      txid: 'f'.repeat(64),
      destination: quote.destination,
      inputCount: quote.inputCount,
      inputSats: quote.inputSats,
      feeSats: quote.feeSats,
      outputSats: quote.outputSats,
    })
    const onConsolidated = vi.fn()
    render(<StakeHealthPanel address="VStakingAddress" onConsolidated={onConsolidated} />)

    fireEvent.click(screen.getByRole('button', { name: 'Preview dust consolidation' }))
    expect(await screen.findByText(/2 dust input\(s\).*1.1999 VTR output/)).toBeInTheDocument()
    expect(screen.getByText(/Fee 0.0001 VTR \(1 sat\/byte\)/)).toBeInTheDocument()
    const confirm = screen.getByRole('button', { name: 'Consolidate dust' })
    expect(confirm).toBeDisabled()

    fireEvent.change(screen.getByLabelText('Consolidation wallet passphrase'), {
      target: { value: 'wallet-pass' },
    })
    fireEvent.click(
      screen.getByRole('checkbox', { name: /I understand consolidation resets coin age/ })
    )
    expect(confirm).toBeEnabled()
    fireEvent.click(confirm)

    await waitFor(() =>
      expect(backend.consolidate).toHaveBeenCalledWith({
        quoteId: 'cons-quote-1',
        passphrase: 'wallet-pass',
        otpCode: undefined,
        confirm: true,
      })
    )
    expect(await screen.findByTestId('consolidation-success')).toHaveTextContent('f'.repeat(64))
    expect(onConsolidated).toHaveBeenCalled()
  })

  it('resets consent and credentials when the quote is previewed again', async () => {
    state.health = health
    state.error = null
    state.loading = false
    backend.quote.mockReset()
    backend.quote.mockResolvedValue(quote)
    render(<StakeHealthPanel />)
    fireEvent.click(screen.getByRole('button', { name: 'Preview dust consolidation' }))
    await screen.findByText(/2 dust input\(s\)/)
    const pass = screen.getByLabelText('Consolidation wallet passphrase')
    const consent = screen.getByRole('checkbox', { name: /I understand consolidation resets coin age/ })
    fireEvent.change(pass, { target: { value: 'wallet-pass' } })
    fireEvent.click(consent)
    expect(consent).toBeChecked()
    fireEvent.click(screen.getByRole('button', { name: 'Preview dust consolidation' }))
    await waitFor(() => expect(pass).toHaveValue(''))
    expect(consent).not.toBeChecked()
  })

  it('disables consolidation when the quote output is below the minimum stake amount', async () => {
    state.health = health
    state.error = null
    state.loading = false
    backend.quote.mockReset()
    backend.consolidate.mockReset()
    backend.quote.mockResolvedValueOnce({
      ...quote,
      outputSats: 99_000_000,
      meetsMinimum: false,
      warning: 'consolidated output 99000000 sat is below the minimum stake amount',
    })
    render(<StakeHealthPanel />)
    fireEvent.click(screen.getByRole('button', { name: 'Preview dust consolidation' }))
    expect(
      await screen.findByText(/below the minimum stake amount/)
    ).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Consolidate dust' })).toBeDisabled()
  })

  it('shows maturity summary, UTXO statuses, and consolidation guidance', () => {
    state.health = health
    state.error = null
    state.loading = false
    render(<StakeHealthPanel address="VStakingAddress" />)

    expect(screen.getByRole('heading', { name: /Stake health/ })).toBeInTheDocument()
    expect(screen.getByText('5.8 VTR')).toBeInTheDocument()
    expect(screen.getByText(/34.5% eligible · 1 UTXO/)).toBeInTheDocument()
    expect(screen.getByText(/1 immature.*5h 0m/)).toBeInTheDocument()
    expect(screen.getByText('2 · 1.1 VTR')).toBeInTheDocument()
    expect(screen.getByText('Eligible')).toBeInTheDocument()
    expect(screen.getByText('Immature')).toBeInTheDocument()
    expect(screen.getByText('Expired')).toBeInTheDocument()
    expect(screen.getByText('Dust')).toBeInTheDocument()
    expect(screen.getByText('in 5h 0m')).toBeInTheDocument()
    expect(screen.getByText('Consolidation recommended')).toBeInTheDocument()
    expect(screen.getByText(/Consolidate just after a successful stake/)).toBeInTheDocument()
    expect(screen.getByText(/common-input-ownership/)).toBeInTheDocument()
  })

  it('shows guidance without recommending consolidation when there is no dust', () => {
    state.health = {
      ...health,
      dustUtxos: 0,
      dustSats: 0,
      consolidation: {
        ...health.consolidation,
        recommended: false,
        dustUtxos: 0,
        dustSats: 0,
        dustCanFormStakeable: false,
        reason: 'No dust UTXOs below the minimum stake amount.',
      },
    }
    state.error = null
    state.loading = false
    render(<StakeHealthPanel />)

    expect(screen.getByText('No dust UTXOs below the minimum stake amount.')).toBeInTheDocument()
    expect(screen.queryByText('Consolidation recommended')).not.toBeInTheDocument()
    expect(screen.getByText('Consolidation guidance')).toBeInTheDocument()
  })

  it('shows an error without claiming the wallet has no UTXOs', () => {
    state.health = null
    state.error = 'Node unavailable'
    state.loading = false
    render(<StakeHealthPanel />)

    expect(screen.getByText(/Node unavailable/)).toBeInTheDocument()
    expect(screen.queryByText(/No staking UTXOs/)).not.toBeInTheDocument()
  })

  it('proposes consolidation under policy and previews a fresh destination', async () => {
    state.health = health
    state.error = null
    state.loading = false
    backend.quote.mockReset()
    backend.consolidate.mockReset()
    backend.getPolicy.mockResolvedValue({
      enabled: true,
      minDustUtxos: 2,
      maxFeeRate: 10,
      freshAddress: true,
    })
    backend.quote.mockResolvedValueOnce({
      ...quote,
      destination: 'VFreshConsolidationAddress',
      feeRate: 12,
    })
    render(<StakeHealthPanel />)
    expect(await screen.findByTestId('consolidation-policy-proposal')).toHaveTextContent(
      '2 dust UTXO(s) at or above the 2-UTXO threshold'
    )
    const fresh = await screen.findByRole('checkbox', {
      name: 'Send consolidated output to a fresh address',
    })
    await waitFor(() => expect(fresh).toBeChecked())
    fireEvent.click(screen.getByRole('button', { name: 'Preview dust consolidation' }))
    await waitFor(() => expect(backend.quote).toHaveBeenCalledWith({ freshAddress: true }))
    expect(await screen.findByText('VFreshConsolidationAddress')).toBeInTheDocument()
    expect(screen.getByTestId('consolidation-policy-fee-warning')).toHaveTextContent(
      'Fee rate 12 sat/vbyte exceeds the policy maximum of 10'
    )
  })

  it('saves the local proposal policy without sending funds', async () => {
    state.health = health
    state.error = null
    state.loading = false
    backend.setPolicy.mockReset()
    backend.setPolicy.mockImplementation(async (policy: unknown) => policy)
    render(<StakeHealthPanel />)
    fireEvent.click(
      await screen.findByRole('checkbox', {
        name: 'Suggest consolidation when dust threshold is met',
      })
    )
    fireEvent.change(screen.getByLabelText(/Minimum dust UTXOs/), {
      target: { value: '4' },
    })
    fireEvent.change(screen.getByLabelText(/Max fee rate/), {
      target: { value: '3' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Save policy' }))
    await waitFor(() =>
      expect(backend.setPolicy).toHaveBeenCalledWith({
        enabled: true,
        minDustUtxos: 4,
        maxFeeRate: 3,
        freshAddress: true,
      })
    )
    expect(
      await screen.findByText(/Consolidation proposal policy saved/)
    ).toBeInTheDocument()
  })

  it('clamps policy inputs to integers within backend bounds', async () => {
    state.health = health
    state.error = null
    state.loading = false
    backend.setPolicy.mockReset()
    backend.setPolicy.mockImplementation(async (policy: unknown) => policy)
    render(<StakeHealthPanel />)
    const minDust = await screen.findByLabelText(/Minimum dust UTXOs/)
    const maxFee = screen.getByLabelText(/Max fee rate/)

    fireEvent.change(minDust, { target: { value: '999' } })
    expect(minDust).toHaveValue(256)
    fireEvent.change(minDust, { target: { value: '0' } })
    expect(minDust).toHaveValue(1)
    fireEvent.change(minDust, { target: { value: '2.9' } })
    expect(minDust).toHaveValue(2)

    fireEvent.change(maxFee, { target: { value: '10001' } })
    expect(maxFee).toHaveValue(10000)
    fireEvent.change(maxFee, { target: { value: '-5' } })
    expect(maxFee).toHaveValue(1)
    fireEvent.change(maxFee, { target: { value: '3.8' } })
    expect(maxFee).toHaveValue(3)

    fireEvent.click(screen.getByRole('button', { name: 'Save policy' }))
    await waitFor(() =>
      expect(backend.setPolicy).toHaveBeenCalledWith({
        enabled: false,
        minDustUtxos: 2,
        maxFeeRate: 3,
        freshAddress: true,
      })
    )
  })
})
