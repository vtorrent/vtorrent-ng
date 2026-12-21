// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { getTorrentSettings } from '../hooks/useNode'
import TorrentSettingsPanel from './TorrentSettingsPanel'

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

async function openSettings(fields: Record<string, unknown>) {
  const requests: unknown[] = []
  vi.stubGlobal('fetch', async (url: string, options: RequestInit) => {
    expect(url).toMatch(/\/api\/v1\/torrent\/settings$/)
    if (typeof options.body === 'string') requests.push(JSON.parse(options.body))
    return Response.json({
      download_dir: '/downloads', download_limit_bytes_per_sec: 0, upload_limit_bytes_per_sec: 0,
      seed_ratio_target: 1, torrent_encryption: 'prefer', seeding: false, seeded_torrents: 0,
      vtr_min_holding_sats: 0, vtr_min_holding_age_secs: 0, ...fields,
    })
  })
  const data = await getTorrentSettings()
  render(<TorrentSettingsPanel data={data} loading={false} error={null} refresh={vi.fn()} />)
  return requests
}

it.each([true, false])('shows the daemon startup limits read-only with payments enabled=%s', async enabled => {
  const requests = await openSettings({
    incentive_payments_enabled: enabled,
    incentive_budget_sats: 800_000_007,
    incentive_payment_cap_sats: 70_000_003,
  })
  expect(screen.queryByTestId('torrent-incentive-budget')).toBeNull()
  expect(screen.queryByTestId('torrent-incentive-cap')).toBeNull()
  const policy = screen.getByRole('region', { name: 'Daemon settlement settings' })
  expect(policy).toHaveTextContent(enabled ? /payments enabled/i : /payments disabled/i)
  expect(policy).toHaveTextContent('8.00000007 VTR')
  expect(policy).toHaveTextContent('0.70000003 VTR')
  fireEvent.change(screen.getByLabelText('Download limit (KB/s)'), { target: { value: '32' } })
  fireEvent.click(screen.getByRole('button', { name: 'Save torrent settings' }))
  await screen.findByText(/Torrent settings saved/)
  expect(requests).toEqual([{
    download_dir: '/downloads', download_limit_bytes_per_sec: 32768, upload_limit_bytes_per_sec: 0,
    seed_ratio_target: 1, torrent_encryption: 'prefer',
  }])
  expect(screen.queryByText(/next node start|NaN/)).toBeNull()
})

it.each([{}, { incentive_payments_enabled: true, incentive_budget_sats: 8 }, {
  incentive_payments_enabled: true, incentive_budget_sats: 9_007_199_254_740_992, incentive_payment_cap_sats: 1,
}])(
  'keeps an older or incomplete policy unavailable after saving other settings', async fields => {
    await openSettings(fields)
    fireEvent.click(screen.getByRole('button', { name: 'Save torrent settings' }))
    await screen.findByText(/Torrent settings saved/)
    expect(screen.getByText(/settlement limits unavailable/i)).toBeInTheDocument()
    expect(screen.queryByTestId('torrent-incentive-budget')).toBeNull()
    expect(screen.queryByText(/next node start|NaN|10 VTR/)).toBeNull()
  },
)

it('reports held charges without promising an automatic retry', async () => {
  await openSettings({ settlement_review_required: 1 })
  expect(screen.getByRole('alert')).toHaveTextContent(/review.*budget/i)
  expect(screen.queryByText(/next retry/i)).toBeNull()
})

it('keeps the rate draft and reports an invalid save reply even on HTTP 200', async () => {
  await openSettings({})
  const rate = screen.getByLabelText('Download limit (KB/s)')
  fireEvent.change(rate, { target: { value: '32' } })
  vi.stubGlobal('fetch', async () => Response.json({}))
  fireEvent.click(screen.getByRole('button', { name: 'Save torrent settings' }))
  await screen.findByText(/invalid torrent settings/i)
  expect(screen.queryByText(/Torrent settings saved/)).toBeNull()
  expect(rate).toHaveValue('32')
})

it.each([
  { download_dir: null }, { download_limit_bytes_per_sec: '0' }, { upload_limit_bytes_per_sec: -1 },
  { seed_ratio_target: null }, { torrent_encryption: 'sometimes' }, { seeding: 'false' }, { seeded_torrents: -1 },
  { vtr_min_holding_sats: 0.25 }, { vtr_min_holding_age_secs: null },
  { settlement_last_error: {} }, { settlement_ledger_unavailable: 'false' }, { settlement_failed_debts: -1 },
  { port_mapping: { mapped: true } },
])('rejects malformed settings on refresh: %j', async fields => {
  await expect(openSettings(fields)).rejects.toThrow(/invalid torrent settings/i)
})

it('distinguishes unreadable settlement records from no failures', async () => {
  await openSettings({ settlement_ledger_unavailable: true })
  expect(screen.getByRole('alert')).toHaveTextContent(/cannot read.*settlement/i)
})

it('keeps historical errors visible without predicting a retry when payments are off', async () => {
  await openSettings({
    incentive_payments_enabled: false, incentive_budget_sats: 0, incentive_payment_cap_sats: 0,
    settlement_last_error: 'insufficient funds', settlement_next_attempt_at: 42,
  })
  expect(screen.getByText('insufficient funds')).toBeInTheDocument()
  expect(screen.queryByText(/Next retry/i)).toBeNull()
  expect(screen.getByRole('region', { name: 'Daemon settlement settings' })).toHaveTextContent('0 VTR')
})
