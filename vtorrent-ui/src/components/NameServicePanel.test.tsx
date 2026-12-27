// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import NameServicePanel from './NameServicePanel'

const backend = vi.hoisted(() => ({
  list: vi.fn(),
  resolve: vi.fn(),
  register: vi.fn(),
  update: vi.fn(),
}))

vi.mock('../hooks/useNode', () => ({
  listNames: backend.list,
  resolveName: backend.resolve,
  registerName: backend.register,
  updateName: backend.update,
}))

beforeEach(() => {
  backend.list.mockReset().mockResolvedValue([
    {
      name: 'alice',
      address: 'VAl',
      owner: 'VAl',
      registeredHeight: 2,
      updatedHeight: 5,
      registrationTxid: 'aa',
      fresh: true,
    },
  ])
  backend.resolve.mockReset()
  backend.register.mockReset().mockResolvedValue({
    txid: 'bb',
    accepted: true,
    relayed: true,
    name: 'bob',
    address: 'VBob',
  })
  backend.update.mockReset()
})

afterEach(cleanup)

describe('NameServicePanel', () => {
  it('lists names and resolves with freshness warning', async () => {
    backend.resolve.mockResolvedValue({
      name: 'alice',
      address: 'VAl',
      owner: 'VAl',
      registeredHeight: 2,
      updatedHeight: 5,
      registrationTxid: 'aa',
      fresh: true,
    })
    render(<NameServicePanel />)
    expect(await screen.findByText(/alice\.vtr/)).toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'alice.vtr' } })
    fireEvent.click(screen.getByRole('button', { name: 'Resolve name' }))
    expect(await screen.findByText(/Recently updated; verify the resolved address/)).toBeInTheDocument()
    expect(backend.resolve).toHaveBeenCalledWith('alice.vtr')
  })

  it('registers a name with passphrase and refreshes', async () => {
    render(<NameServicePanel />)
    expect(screen.getByTestId('name-privacy-warning')).toHaveTextContent(
      'public on-chain transaction that links the name to the funding/owner address'
    )
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'bob.vtr' } })
    fireEvent.change(screen.getByLabelText(/Target address/), { target: { value: 'VBob' } })
    fireEvent.change(screen.getByLabelText(/Wallet passphrase/), { target: { value: 'pass' } })
    fireEvent.click(screen.getByRole('button', { name: 'Register name' }))
    await waitFor(() =>
      expect(backend.register).toHaveBeenCalledWith({
        name: 'bob.vtr',
        address: 'VBob',
        passphrase: 'pass',
        otpCode: undefined,
      })
    )
    expect(await screen.findByText(/Registered bob\.vtr/)).toBeInTheDocument()
    expect(backend.list).toHaveBeenCalledTimes(2)
  })

  it('updates a name and surfaces errors', async () => {
    backend.update.mockRejectedValue(new Error('name is reserved'))
    render(<NameServicePanel />)
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'admin.vtr' } })
    fireEvent.change(screen.getByLabelText(/Wallet passphrase/), { target: { value: 'pass' } })
    fireEvent.click(screen.getByRole('button', { name: 'Update name' }))
    expect(await screen.findByText(/name is reserved/)).toBeInTheDocument()
    expect(backend.update).toHaveBeenCalledWith({
      name: 'admin.vtr',
      address: undefined,
      passphrase: 'pass',
      otpCode: undefined,
    })
  })
})
