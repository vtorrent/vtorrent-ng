// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import RestoreBackupForm from './RestoreBackupForm'

const wallet = vi.hoisted(() => ({
  verify: vi.fn(),
  restore: vi.fn(),
  has2FA: false,
  isUnlocked: false,
}))

vi.mock('../hooks/useWallet', () => ({
  useWallet: () => ({
    verifyBackup: wallet.verify,
    restoreBackup: wallet.restore,
    has2FA: wallet.has2FA,
    isUnlocked: wallet.isUnlocked,
  }),
}))

vi.mock('../api', async importOriginal => ({
  ...await importOriginal<typeof import('../api')>(),
  fileToBase64: vi.fn().mockResolvedValue('YmFja3Vw'),
}))

const preview = {
  walletAddress: 'VTestWalletAddress',
  has2FA: false,
  fileCount: 3,
  createdAt: 1,
  files: ['wallet.vtr', 'wallet.cold_stake.json', 'wallet.swaps/order.json'],
}

describe('restore backup form', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    wallet.has2FA = false
    wallet.isUnlocked = false
    wallet.verify.mockResolvedValue(preview)
    wallet.restore.mockResolvedValue(preview)
  })
  afterEach(cleanup)

  it('verifies the backup before enabling restore', async () => {
    const onRestored = vi.fn()
    const { container } = render(<RestoreBackupForm onRestored={onRestored} />)

    const fileInput = container.querySelector('input[type="file"]') as HTMLInputElement
    fireEvent.change(fileInput, {
      target: { files: [new File(['backup'], 'test.vtrbackup')] },
    })
    await screen.findByText('test.vtrbackup')

    fireEvent.change(
      screen.getByPlaceholderText('Passphrase used when the backup was created'),
      { target: { value: 'password' } }
    )
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Verify backup' })).toBeEnabled()
    )
    fireEvent.click(screen.getByRole('button', { name: 'Verify backup' }))

    await waitFor(() => expect(wallet.verify).toHaveBeenCalledWith(
      'YmFja3Vw',
      'password',
      undefined
    ))
    expect(await screen.findByText('VTestWalletAddress')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Restore backup' })).toBeDisabled()

    fireEvent.click(screen.getByRole('checkbox'))
    fireEvent.click(screen.getByRole('button', { name: 'Restore backup' }))

    await waitFor(() => expect(wallet.restore).toHaveBeenCalledWith(
      'YmFja3Vw',
      'password',
      undefined,
      true,
      undefined,
      undefined
    ))
    expect(onRestored).toHaveBeenCalledWith({
      preview,
      passphrase: 'password',
      otpCode: undefined,
    })
  })

  it('passes current wallet credentials when the wallet is locked', async () => {
    const onRestored = vi.fn()
    const { container } = render(<RestoreBackupForm onRestored={onRestored} />)

    const fileInput = container.querySelector('input[type="file"]') as HTMLInputElement
    fireEvent.change(fileInput, {
      target: { files: [new File(['backup'], 'test.vtrbackup')] },
    })
    await screen.findByText('test.vtrbackup')

    fireEvent.change(
      screen.getByPlaceholderText('Passphrase used when the backup was created'),
      { target: { value: 'password' } }
    )
    fireEvent.click(screen.getByRole('button', { name: 'Verify backup' }))
    await screen.findByText('VTestWalletAddress')

    fireEvent.change(screen.getByLabelText('Current wallet passphrase'), {
      target: { value: 'old-pass' },
    })
    fireEvent.change(screen.getByLabelText('Current wallet 2FA code'), {
      target: { value: '123456' },
    })
    fireEvent.click(screen.getByRole('checkbox'))
    fireEvent.click(screen.getByRole('button', { name: 'Restore backup' }))

    await waitFor(() => expect(wallet.restore).toHaveBeenCalledWith(
      'YmFja3Vw',
      'password',
      undefined,
      true,
      'old-pass',
      '123456'
    ))
  })

  it('hides current wallet fields when the wallet is unlocked without 2FA', () => {
    wallet.isUnlocked = true
    render(<RestoreBackupForm onRestored={vi.fn()} />)
    expect(screen.queryByLabelText('Current wallet passphrase')).not.toBeInTheDocument()
    expect(screen.queryByLabelText('Current wallet 2FA code')).not.toBeInTheDocument()
  })

  it('shows current wallet fields for an unlocked 2FA wallet', () => {
    wallet.isUnlocked = true
    wallet.has2FA = true
    render(<RestoreBackupForm onRestored={vi.fn()} />)
    expect(screen.getByLabelText('Current wallet passphrase')).toBeVisible()
    expect(screen.getByLabelText('Current wallet 2FA code')).toBeVisible()
  })

  it('accepts backups up to the backend 48 MiB limit and rejects larger files', async () => {
    const { container } = render(<RestoreBackupForm onRestored={vi.fn()} />)
    const fileInput = container.querySelector('input[type="file"]') as HTMLInputElement
    const tooBig = new File(['x'], 'too-big.vtrbackup')
    Object.defineProperty(tooBig, 'size', { value: 48 * 1024 * 1024 + 1 })
    fireEvent.change(fileInput, { target: { files: [tooBig] } })
    expect(await screen.findByText('Backup file is too large')).toBeInTheDocument()
    expect(screen.queryByText('too-big.vtrbackup')).not.toBeInTheDocument()

    const limit = new File(['x'], 'limit.vtrbackup')
    Object.defineProperty(limit, 'size', { value: 48 * 1024 * 1024 })
    fireEvent.change(fileInput, { target: { files: [limit] } })
    expect(await screen.findByText('limit.vtrbackup')).toBeInTheDocument()
  })
})
