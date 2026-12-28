// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import ActivityPage from './ActivityPage'

const ipc = vi.hoisted(() => vi.fn())
const activity = vi.hoisted(() => ({ status: 'broadcast', txid: 'parent', txType: 'send', amountSatoshis: 10000, feeSatoshis: 1000, timestamp: 1, blockHeight: 0, confirmations: 0 }))
vi.mock('../api', async importOriginal => ({ ...await importOriginal<typeof import('../api')>(), isTauri: () => true, tauriInvoke: ipc }))
vi.mock('../hooks/useNode', () => ({ useActivity: () => ({ data: [activity], refresh: vi.fn() }) }))
vi.mock('../hooks/useWallet', () => ({ formatVTR: String, useWallet: () => ({ isUnlocked: true, has2FA: true }) }))

const output = { address: 'Vreturn', vout: 1, value_sats: 500000, minimum_fee_sats: 1100, maximum_fee_sats: 499454 }
const quote = () => ({ ...output, allow_confirmed_input: false, confirmed_input: null, input_sats: 500000, total_input_sats: 500000, txid: 'parent', quote_id: 'review', expires_at: Math.floor(Date.now()/1000)+300, fee_sats: 9000, return_sats: 491000, parent_fee_sats: 1000, estimated_package_sat_per_byte: 20, warning: 'Replacement risk' })
const view = () => <MemoryRouter initialEntries={['/?txid=parent']}><ActivityPage /></MemoryRouter>
const change = (name: RegExp, value: string) => fireEvent.change(screen.getByLabelText(name), { target: { value } })
const click = (name: RegExp) => fireEvent.click(screen.getByRole('button', { name }))
async function begin() {
  const page = render(view())
  fireEvent.click(await screen.findByRole('button', { name: 'Accelerate' }))
  change(/Child fee/, '9000')
  return page
}
async function review() {
  click(/Preview/)
  await screen.findByText('Replacement risk')
  change(/Passphrase/, 'fixture')
  change(/Authenticator/, '123456')
}

beforeEach(() => {
  activity.status = 'broadcast'
  ipc.mockReset().mockResolvedValueOnce([output])
})
afterEach(() => { cleanup(); vi.useRealTimers() })

it('requires consent for mixed-only funding and retains the extra coin in the receipt', async () => {
  const mixed = { minimum_fee_sats: 3500, maximum_fee_sats: 9000 }
  const confirmed_input = { txid: 'ac'.repeat(32), vout: 3, value_sats: 8546 }
  const details = { ...quote(), confirmed_input, allow_confirmed_input: true, input_sats: 1000, total_input_sats: 9546, return_sats: 546 }
  ipc.mockReset().mockResolvedValueOnce([{ address: output.address, vout: 1, value_sats: 1000, mixed }])
    .mockResolvedValueOnce(details).mockResolvedValueOnce(details)
    .mockResolvedValueOnce({ ...details, child_txid: 'child', package_sat_per_byte: 21, relay_queued: false })
  await begin()
  const box = screen.getByRole('checkbox')
  expect(box).not.toBeChecked()
  expect(screen.getByText('Preview payment')).toBeDisabled()
  fireEvent.click(box)
  await review()
  expect(screen.getByText(/8546 sats/)).toHaveTextContent(confirmed_input.txid)
  fireEvent.click(box)
  expect(screen.queryByLabelText(/Passphrase/)).toBeNull()
  fireEvent.click(box)
  await review()
  click(/Confirm/)
  await screen.findByText(/admitted locally/i)
  expect(screen.getByRole('status')).toHaveTextContent(confirmed_input.txid)
  expect(ipc).toHaveBeenLastCalledWith('confirm_cpfp', { request: expect.objectContaining({ allow_confirmed_input: true }) })
})

it('rejects the gap between fee ranges and inconsistent mixed totals', async () => {
  ipc.mockReset().mockResolvedValueOnce([{ ...output, value_sats: 3000, maximum_fee_sats: 2454, mixed: { minimum_fee_sats: 3500, maximum_fee_sats: 9000 } }])
    .mockResolvedValueOnce({ ...quote(), allow_confirmed_input: true, total_input_sats: 9999, confirmed_input: { txid: 'ab'.repeat(32), vout: 1, value_sats: 7000 } })
  await begin()
  fireEvent.click(screen.getByRole('checkbox'))
  change(/Child fee/, '3000')
  expect(screen.getByText('Preview payment')).toBeDisabled()
  change(/Child fee/, '9000')
  click(/Preview/)
  await screen.findByRole('alert')
  expect(screen.queryByLabelText(/Passphrase/)).toBeNull()
})

it('confirms one exact broadcast payment and retains the local receipt after the row changes', async () => {
  ipc.mockResolvedValueOnce(quote()).mockResolvedValueOnce({ child_txid: 'child', package_sat_per_byte: 21, relay_queued: false })
  const page = await begin()
  await review()
  const confirm = screen.getByRole('button', { name: /Confirm/ })
  fireEvent.click(confirm)
  fireEvent.click(confirm)
  await screen.findByText(/admitted locally/i)
  expect(ipc).toHaveBeenCalledTimes(3)
  expect(ipc).toHaveBeenLastCalledWith('confirm_cpfp', { request: { txid:'parent', vout:1, fee_sats:9000, quote_id:'review', allow_confirmed_input:false, confirm:true, passphrase:'fixture', otp_code:'123456' } })
  activity.status = 'confirmed'
  page.rerender(view())
  expect(screen.getByText(/admitted locally/i)).toHaveTextContent(/relay unavailable/i)
})

it('requires acknowledgment when success arrives after switching payments', async () => {
  let resolve!: (value: unknown) => void
  ipc.mockResolvedValueOnce(quote()).mockReturnValueOnce(new Promise(r => { resolve = r })).mockResolvedValue([output])
  const page = await begin()
  await review()
  click(/Confirm/)
  click(/Close details/)
  activity.txid = 'second'
  try {
    page.rerender(view())
    fireEvent.click(screen.getByText('second'))
    await act(async () => resolve({ ...quote(), child_txid: 'first-child', package_sat_per_byte: 21, relay_queued: false }))
    expect(screen.getByText(/Relay unavailable/)).toBeInTheDocument()
    expect(screen.queryByText('Accelerate')).toBeNull()
    click(/Close details/)
    click(/Dismiss receipt/)
    fireEvent.click(screen.getByText('second'))
    await screen.findByText('Accelerate')
  } finally { activity.txid = 'parent' }
})

it('requires a pending output choice, rejects fractional fees and discards edits', async () => {
  activity.status = 'pending'
  ipc.mockReset().mockResolvedValueOnce([output,{ ...output, vout: 2 }]).mockResolvedValueOnce(quote())
  await begin()
  const preview = screen.getByRole('button', { name: /Preview/ })
  expect(preview).toBeDisabled()
  change(/Wallet output/, '1')
  change(/Child fee/, '9000.5')
  expect(preview).toBeDisabled()
  change(/Child fee/, '9000')
  await review()
  change(/Child fee/, '9100')
  expect(screen.queryByLabelText(/Passphrase/)).toBeNull()
})

it('requires fresh lookup after uncertain submission and ignores a dismissed lookup', async () => {
  let resolve!: (value: unknown) => void
  ipc.mockResolvedValueOnce(quote()).mockRejectedValueOnce(new Error('Disconnected')).mockReturnValueOnce(new Promise(r => { resolve = r }))
  await begin()
  await review()
  click(/Confirm/)
  await waitFor(() => expect(ipc).toHaveBeenCalledTimes(4))
  expect(screen.queryByLabelText(/Passphrase/)).toBeNull()
  click(/Close details/)
  await act(async () => resolve([output]))
  expect(screen.queryByText('Accelerate')).toBeNull()
})

it('ignores a late quote for a different fee and removes the editor on confirmation', async () => {
  let resolve!: (value: unknown) => void
  ipc.mockReturnValueOnce(new Promise(r => { resolve = r }))
  const page = await begin()
  click(/Preview/)
  change(/Child fee/, '9100')
  await act(async () => resolve(quote()))
  expect(screen.queryByLabelText(/Passphrase/)).toBeNull()
  activity.status = 'confirmed'
  page.rerender(view())
  expect(screen.queryByLabelText(/Child fee/)).toBeNull()
})

it('keeps submission pending across dismissal and requires a new lookup and preview after rejection', async () => {
  let reject!: (error: Error) => void
  let lookup!: (value: unknown) => void
  ipc.mockResolvedValueOnce(quote())
    .mockReturnValueOnce(new Promise((_, r) => { reject = r }))
    .mockReturnValueOnce(new Promise(r => { lookup = r }))
    .mockResolvedValueOnce(quote())
  await begin()
  await review()
  click(/Confirm/)
  click(/Close details/)
  fireEvent.click(screen.getByText('parent'))
  expect(screen.getByText(/Submitting payment/)).toBeInTheDocument()
  expect(ipc).toHaveBeenCalledTimes(3)
  await act(async () => reject(new Error('Disconnected')))
  expect(screen.getByText(/Check Activity before retrying/)).toBeInTheDocument()
  expect(screen.queryByText('Accelerate')).toBeNull()
  await act(async () => lookup([output]))
  click(/^Accelerate$/)
  expect(screen.queryByLabelText(/Passphrase/)).toBeNull()
  change(/Child fee/, '9000')
  await review()
  expect(ipc.mock.calls.map(([name]) => name)).toEqual(['cpfp_outputs','quote_cpfp','confirm_cpfp','cpfp_outputs','quote_cpfp'])
})

it('expires the preview and clears credentials', async () => {
  await begin()
  vi.useFakeTimers()
  ipc.mockResolvedValueOnce(quote()).mockResolvedValue([output])
  await act(async () => click(/Preview/))
  change(/Passphrase/, 'fixture')
  await act(async () => vi.advanceTimersByTimeAsync(301000))
  expect(screen.queryByLabelText(/Passphrase/)).toBeNull()
  expect(screen.getByText(/expired/i)).toBeInTheDocument()
})
