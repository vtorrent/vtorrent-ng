// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import GovernancePage from './GovernancePage'

const backend = vi.hoisted(() => ({
  cold: vi.fn(),
  vote: vi.fn(),
  propose: vi.fn(),
  desktop: vi.fn<() => boolean>(),
}))

const proposal = {
  id: '0011223344556677',
  param: 'TargetBlockTime',
  newValue: 30,
  activationHeight: 100,
  votingEnd: 50,
  createdHeight: 2,
  yes: 0,
  no: 0,
  abstain: 0,
  decided: false,
  passed: false,
}

vi.mock('../hooks/useNode', () => ({
  getGovernanceParams: vi.fn(async () => ({
    posAnnualRateBps: 500,
    rewardAgeCap: 1,
    maxStakeAge: 1,
    minStakeAge: 1,
    minStakeAmount: 1,
    targetBlockTime: 60,
  })),
  getGovernanceProposals: vi.fn(async () => ({ tipHeight: 1, proposals: [proposal] })),
  submitGovernanceProposal: backend.propose,
  submitGovernanceVote: backend.vote,
  submitPqcsGovernanceVote: backend.cold,
}))

vi.mock('../hooks/useWallet', () => ({
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

vi.mock('../api', async importOriginal => ({
  ...await importOriginal<typeof import('../api')>(),
  isTauri: backend.desktop,
}))

describe('governance page', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    backend.desktop.mockReturnValue(true)
    backend.cold.mockResolvedValue({
      txid: 'cold-txid',
      proposalId: proposal.id,
      choice: 'yes',
    })
    backend.vote.mockResolvedValue({
      txid: 'hot-txid',
      proposalId: proposal.id,
      choice: 'yes',
    })
  })
  afterEach(cleanup)

  it('submits a cold-stake vote with the spending-key file', async () => {
    render(<GovernancePage />)
    fireEvent.change(screen.getByLabelText('Cold proposal ID'), {
      target: { value: proposal.id },
    })
    fireEvent.click(screen.getByLabelText('Cold vote choice'))
    fireEvent.click(screen.getByRole('option', { name: 'Yes' }))
    fireEvent.change(screen.getByLabelText('Spending-key file'), {
      target: { value: '/tmp/wallet.pq-spending-key' },
    })
    fireEvent.change(screen.getByLabelText('File passphrase'), {
      target: { value: 'file-pass' },
    })
    fireEvent.change(screen.getByLabelText('Cold wallet passphrase'), {
      target: { value: 'wallet-pass' },
    })
    fireEvent.change(screen.getByLabelText('Cold 2FA code'), { target: { value: '123456' } })
    fireEvent.click(screen.getByRole('button', { name: 'Submit cold-stake vote' }))

    await waitFor(() =>
      expect(backend.cold).toHaveBeenCalledWith({
        proposalId: proposal.id,
        choice: 'yes',
        passphrase: 'wallet-pass',
        otpCode: '123456',
        spendingKeyPath: '/tmp/wallet.pq-spending-key',
        spendingKeyPassphrase: 'file-pass',
      })
    )
    expect(await screen.findByText(/Cold-stake vote recorded: cold-txid/)).toBeInTheDocument()
  })

  it('keeps the existing P2PQH/ECDSA proposal vote path', async () => {
    render(<GovernancePage />)
    await screen.findByText(/TargetBlockTime/)
    fireEvent.change(screen.getByLabelText('Wallet passphrase'), {
      target: { value: 'wallet-pass' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'yes' }))
    await waitFor(() =>
      expect(backend.vote).toHaveBeenCalledWith({
        proposalId: proposal.id,
        choice: 'yes',
        passphrase: 'wallet-pass',
        otpCode: undefined,
      })
    )
  })

  it('marks cold-stake voting as desktop-only in web mode', () => {
    backend.desktop.mockReturnValue(false)
    render(<GovernancePage />)
    expect(screen.getByTestId('cold-vote-web-warning')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Submit cold-stake vote' })).toBeDisabled()
  })
})
