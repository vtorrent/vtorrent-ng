// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import SecurityCenterPage from './SecurityCenterPage'

const wallet = vi.hoisted(() => ({
  has2FA: false,
  enable: vi.fn<(passphrase: string) => Promise<{ uri: string; secret: string }>>(),
  verify: vi.fn<(code: string, passphrase: string) => Promise<boolean>>(),
  disable: vi.fn<(code: string) => Promise<void>>(),
  changePassphrase: vi.fn<(current: string, next: string, otp?: string) => Promise<void>>(),
}))

vi.mock('../hooks/useWallet', () => ({
  useWallet: () => ({
    has2FA: wallet.has2FA,
    enable2FA: wallet.enable,
    verify2FA: wallet.verify,
    disable2FA: wallet.disable,
    changePassphrase: wallet.changePassphrase,
    createBackup: vi.fn(),
    verifyBackup: vi.fn(),
    restoreBackup: vi.fn(),
    lock: vi.fn(),
  }),
}))

vi.mock('qrcode.react', () => ({
  default: () => <div data-testid="qr-code" />,
}))

describe('2FA enrollment', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    wallet.has2FA = false
    wallet.enable.mockResolvedValue({
      uri: 'otpauth://totp/vTorrent-Wallet?secret=JBSWY3DPEHPK3PXP',
      secret: 'JBSWY3DPEHPK3PXP',
    })
  })
  afterEach(cleanup)

  it('does not enable 2FA until the backend accepts a real code', async () => {
    wallet.verify.mockResolvedValueOnce(false).mockResolvedValueOnce(true)
    render(<MemoryRouter><SecurityCenterPage /></MemoryRouter>)

    fireEvent.change(screen.getByTestId('totp-passphrase'), { target: { value: 'pw' } })
    fireEvent.click(screen.getByRole('button', { name: 'Enable 2FA' }))
    expect(await screen.findByText('JBSWY3DPEHPK3PXP')).toBeInTheDocument()
    expect(wallet.enable).toHaveBeenCalledWith('pw')

    fireEvent.change(screen.getByLabelText('Verification Code'), { target: { value: '123456' } })
    fireEvent.click(screen.getByRole('button', { name: 'Confirm & Enable 2FA' }))

    expect(await screen.findByText(/Invalid code/)).toBeInTheDocument()
    expect(wallet.verify).toHaveBeenCalledWith('123456', 'pw')
    expect(screen.queryByText('2FA Successfully Enabled')).not.toBeInTheDocument()

    fireEvent.change(screen.getByTestId('totp-verify'), { target: { value: '654321' } })
    fireEvent.click(screen.getByRole('button', { name: 'Confirm & Enable 2FA' }))

    await waitFor(() => expect(screen.getByText('2FA Successfully Enabled')).toBeInTheDocument())
    expect(wallet.verify).toHaveBeenLastCalledWith('654321', 'pw')
  })

  it('validates and submits a passphrase change with an optional 2FA code', async () => {
    wallet.has2FA = true
    wallet.changePassphrase.mockResolvedValue(undefined)
    render(<MemoryRouter><SecurityCenterPage /></MemoryRouter>)

    fireEvent.change(screen.getByLabelText('Current passphrase'), { target: { value: 'old-passphrase' } })
    fireEvent.change(screen.getByLabelText('New passphrase'), { target: { value: 'new-passphrase' } })
    fireEvent.change(screen.getByLabelText('Confirm new passphrase'), { target: { value: 'other-passphrase' } })
    fireEvent.click(screen.getByRole('button', { name: 'Change passphrase' }))
    expect(await screen.findByText('New passphrase confirmation does not match')).toBeInTheDocument()
    expect(wallet.changePassphrase).not.toHaveBeenCalled()

    fireEvent.change(screen.getByLabelText('Confirm new passphrase'), { target: { value: 'new-passphrase' } })
    fireEvent.change(screen.getByLabelText('Current 2FA code for passphrase change'), { target: { value: '123456' } })
    fireEvent.click(screen.getByRole('button', { name: 'Change passphrase' }))
    await waitFor(() => expect(wallet.changePassphrase).toHaveBeenCalledWith(
      'old-passphrase',
      'new-passphrase',
      '123456'
    ))
    expect(await screen.findByText('Wallet passphrase changed.')).toBeInTheDocument()
  })

  it('distinguishes restore credentials from the code to disable 2FA', () => {
    wallet.has2FA = true
    render(<MemoryRouter><SecurityCenterPage /></MemoryRouter>)
    fireEvent.click(screen.getByRole('button', { name: 'Disable 2FA...' }))
    expect(screen.getByLabelText('Code to disable 2FA')).toBeVisible()
    expect(screen.getByLabelText('Current wallet passphrase')).toBeVisible()
    expect(screen.getByLabelText('Current wallet 2FA code')).toBeVisible()
  })
})
