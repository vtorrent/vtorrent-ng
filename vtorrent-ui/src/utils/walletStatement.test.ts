// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  buildWalletStatementCsv,
  buildWalletStatementJson,
  downloadWalletStatementCsv,
  downloadWalletStatementJson,
  WALLET_STATEMENT_CSV_HEADER,
} from './walletStatement'
import type { WalletStatement } from '../hooks/useNode'

const statement: WalletStatement = {
  from: 100,
  to: 200,
  asOfHeight: 12,
  asOfTimestamp: 200,
  scanFromHeight: 0,
  historyTruncated: false,
  openingBalanceSats: 100_000_000,
  closingBalanceSats: 90_000_000,
  totalInSats: 0,
  totalOutSats: 10_000_000,
  totalFeesSats: 1_000,
  earnings: {
    window: 'custom',
    staking: { rewardsSats: 0, blocks: 0 },
    torrents: {
      earnedSats: 0,
      paidSats: 0,
      sessions: 0,
      uploadedBytes: 0,
      downloadedBytes: 0,
      failedSessions: 0,
    },
    swaps: { completed: 0, open: 0 },
    totalEarnedSats: 0,
    asOfHeight: 12,
  },
  transactions: [
    {
      txid: 'abc',
      blockHeight: 2,
      timestamp: 150,
      date: '1970-01-01T00:02:30Z',
      confirmations: 11,
      direction: 'out',
      category: 'send',
      amountSats: 10_000_000,
      amountVtr: '0.10000000',
      feeSats: 1_000,
      feeVtr: '0.00001000',
      netSats: -10_001_000,
      counterparty: 'Alice, Inc',
      note: 'invoice "42"',
    },
  ],
}

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('wallet statement exports', () => {
  it('renders deterministic CSV with the design columns and 8dp VTR', () => {
    const csv = buildWalletStatementCsv(statement)
    expect(csv.split('\n')[0]).toBe(WALLET_STATEMENT_CSV_HEADER)
    expect(csv).toContain('"Alice, Inc"')
    expect(csv).toContain('"invoice ""42"""')
    expect(csv).toContain('0.10000000')
    expect(csv).toContain('0.00001000')
    expect(buildWalletStatementCsv(statement)).toBe(csv)
  })

  it('renders stable JSON from the statement payload', () => {
    expect(buildWalletStatementJson(statement)).toBe(JSON.stringify(statement, null, 2))
  })

  it('downloads CSV and JSON anchors', () => {
    const createObjectURL = vi.fn()
      .mockReturnValueOnce('blob:csv')
      .mockReturnValueOnce('blob:json')
    const revokeObjectURL = vi.fn()
    vi.stubGlobal('URL', { createObjectURL, revokeObjectURL })
    const click = vi
      .spyOn(HTMLAnchorElement.prototype, 'click')
      .mockImplementation(() => {})

    downloadWalletStatementCsv(statement)
    downloadWalletStatementJson(statement)

    expect(createObjectURL).toHaveBeenCalledTimes(2)
    expect(click).toHaveBeenCalledTimes(2)
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:csv')
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:json')
  })
})
