// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { MemoryRouter, Navigate, Route, Routes } from 'react-router-dom'
import { afterEach, expect, it, vi } from 'vitest'
import { WalletProvider, useWallet } from '../hooks/useWallet'
import Layout from './Layout'
import BackupRestorePanel from './BackupRestorePanel'

const backend = vi.hoisted(() => vi.fn())
vi.mock('../api', async original => ({
  ...await original<typeof import('../api')>(),
  isTauri: () => true,
  tauriInvoke: backend,
  fileToBase64: async () => 'fixture',
}))
vi.mock('@tauri-apps/api/path', () => ({
  appDataDir: async () => '/test',
  join: async (...parts: string[]) => parts.join('/'),
}))
vi.mock('../hooks/useNode', () => ({ useNodeInfo: () => ({ data: null, loading: false }) }))
vi.mock('../hooks/useNotifications', () => ({ useNotifications: () => ({ unread: 0 }) }))
vi.mock('../hooks/useTheme', () => ({ useTheme: () => ({ theme: 'modern', toggle: vi.fn() }) }))

function Session() {
  const { unlock, isUnlocked, keys } = useWallet()
  if (!isUnlocked) return <button onClick={() => void unlock('fixture')}>Welcome ({keys.length})</button>
  return <Routes>
    <Route element={<Layout />}><Route path="/settings" element={<BackupRestorePanel />} /></Route>
    <Route path="*" element={<Navigate to="/settings" replace />} />
  </Routes>
}

afterEach(() => {
  cleanup()
  backend.mockReset()
})

async function openWallet() {
  render(<MemoryRouter initialEntries={['/settings']}><WalletProvider><Session /></WalletProvider></MemoryRouter>)
  fireEvent.click(screen.getByText('Welcome (0)'))
  return screen.findByRole('button', { name: 'Lock Wallet' })
}

const preview = { walletAddress: 'VBackup', createdAt: 1, fileCount: 1, files: ['wallet'] }

async function restore() {
  fireEvent.change(screen.getByLabelText(/Choose a .vtrbackup/), {
    target: { files: [new File(['test'], 'test.vtrbackup')] },
  })
  await screen.findByText('test.vtrbackup')
  fireEvent.change(screen.getByLabelText('Backup passphrase'), { target: { value: 'fixture' } })
  fireEvent.click(screen.getByText('Verify backup'))
  await screen.findByText('VBackup')
  fireEvent.click(screen.getByRole('checkbox'))
  await act(async () => { fireEvent.click(screen.getByText('Restore backup')) })
}

it.each(['navigation', 'restore'])('clears the old wallet on immediate confirmation after %s', async entry => {
  backend.mockImplementation(async (cmd: string) => {
    if (cmd === 'open_wallet') return { is_unlocked: true, has_2fa: false }
    if (cmd === 'get_addresses') return [{ address: 'VTest', balance: 10 }]
    if (cmd === 'lock_wallet') return { recoveryWarning: false }
    if (cmd === 'verify_backup' || cmd === 'restore_backup') return preview
    if (cmd === 'start_node') return { running: true }
    throw new Error(`Unexpected ${cmd}`)
  })
  const lock = await openWallet()
  if (entry === 'restore') await restore()
  else await act(async () => { lock.click() })
  expect(screen.queryByRole('navigation')).toBeNull()
  expect(screen.getByText('Welcome (0)')).toBeInTheDocument()
})

it.each(['navigation', 'restore'])('hides wallet and retries only the lock after %s', async entry => {
  let finish!: () => void
  const delay = new Promise<void>(resolve => { finish = resolve })
  let refresh!: () => void
  const late = new Promise<void>(resolve => { refresh = resolve })
  let reads = 0
  let locks = 0
  let restores = 0
  backend.mockImplementation(async (cmd: string) => {
    switch (cmd) {
      case 'open_wallet': return { is_unlocked: true, default_address: 'VTest', wallet_version: 3, has_2fa: false }
      case 'get_addresses':
        if (++reads === 1) return []
        await late
        return [{ address: 'VStale', balance: 10 }]
      case 'start_node': return { running: true }
      case 'stop_node': return delay
      case 'restore_backup':
        restores++
        return preview
      case 'verify_backup': return preview
      case 'lock_wallet':
        if (++locks === 1) {
          await delay
          throw new Error('private backend detail')
        }
        return { recoveryWarning: true }
      default: throw new Error(`Unexpected ${cmd}`)
    }
  })
  const lock = await openWallet()
  if (entry === 'restore') {
    await restore()
  } else {
    act(() => { lock.click(); lock.click() })
  }
  expect(screen.queryByRole('navigation')).toBeNull()
  expect(screen.queryByText(/Welcome/)).toBeNull()
  expect(screen.getByRole('status')).toHaveTextContent(/locking wallet/i)
  expect(locks).toBe(1)
  await act(async () => { finish() })
  expect(screen.getByRole('alert')).not.toHaveTextContent('private backend detail')
  expect(screen.queryByRole('navigation')).toBeNull()
  expect(screen.queryByText(/Welcome/)).toBeNull()
  fireEvent.click(screen.getByRole('button', { name: /retry lock/i }))
  await screen.findByText('Welcome (0)')
  await act(async () => { refresh() })
  expect(screen.getByText('Welcome (0)')).toBeInTheDocument()
  expect(screen.getByRole('alert')).toHaveTextContent(/recovery/i)
  expect(locks).toBe(2)
  expect(restores).toBe(entry === 'restore' ? 1 : 0)
})
