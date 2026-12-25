// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import StakeHealthPanel from './StakeHealthPanel'
import type { StakeHealth } from '../../hooks/useNode'

const state = vi.hoisted(() => ({
  health: null as StakeHealth | null,
  error: null as string | null,
  loading: false,
}))

vi.mock('../../hooks/useNode', () => ({
  useStakeHealth: () => ({
    data: state.health,
    loading: state.loading,
    error: state.error,
    refresh: vi.fn(),
  }),
}))

vi.mock('../../hooks/useWallet', () => ({
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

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

afterEach(cleanup)

describe('StakeHealthPanel', () => {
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
})
