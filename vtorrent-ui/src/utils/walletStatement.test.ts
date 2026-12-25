// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const api = vi.hoisted(() => ({
  isTauri: vi.fn(),
  tauriInvoke: vi.fn(),
  save: vi.fn(),
}))

vi.mock('../api', () => ({
  isTauri: api.isTauri,
  tauriInvoke: api.tauriInvoke,
}))

vi.mock('@tauri-apps/plugin-dialog', () => ({
  save: api.save,
}))

import { downloadWalletStatement, saveWalletStatementFile } from './walletStatement'

function stubDownloadEnvironment() {
  const createObjectURL = vi.fn().mockReturnValue('blob:statement')
  const revokeObjectURL = vi.fn()
  vi.stubGlobal('URL', { createObjectURL, revokeObjectURL })
  const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
  return { createObjectURL, revokeObjectURL, click }
}

beforeEach(() => {
  vi.resetAllMocks()
})

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('wallet statement download', () => {
  it('downloads backend CSV and JSON text with matching names and types', () => {
    const createObjectURL = vi.fn()
      .mockReturnValueOnce('blob:csv')
      .mockReturnValueOnce('blob:json')
    const revokeObjectURL = vi.fn()
    vi.stubGlobal('URL', { createObjectURL, revokeObjectURL })
    const click = vi
      .spyOn(HTMLAnchorElement.prototype, 'click')
      .mockImplementation(() => {})
    const blobs: Blob[] = []
    const OriginalBlob = globalThis.Blob
    vi.stubGlobal(
      'Blob',
      class extends OriginalBlob {
        constructor(parts: BlobPart[], options?: BlobPropertyBag) {
          super(parts, options)
          blobs.push(this)
        }
      }
    )

    downloadWalletStatement('date,txid\n', 'csv')
    downloadWalletStatement('{"transactions":[]}', 'json')

    expect(createObjectURL).toHaveBeenCalledTimes(2)
    expect(click).toHaveBeenCalledTimes(2)
    expect(blobs[0].type).toBe('text/csv;charset=utf-8')
    expect(blobs[1].type).toBe('application/json;charset=utf-8')
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:csv')
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:json')
  })
})

describe('saveWalletStatementFile', () => {
  it('downloads backend-rendered text in browser mode', async () => {
    api.isTauri.mockReturnValue(false)
    const env = stubDownloadEnvironment()
    const fetchText = vi.fn().mockResolvedValue('date,txid\n')
    await expect(
      saveWalletStatementFile({ format: 'csv' }, fetchText)
    ).resolves.toBe('vtorrent-statement.csv')
    expect(fetchText).toHaveBeenCalledOnce()
    expect(env.click).toHaveBeenCalledOnce()
    expect(env.revokeObjectURL).toHaveBeenCalledWith('blob:statement')
    expect(api.tauriInvoke).not.toHaveBeenCalled()
  })

  it('uses the desktop save dialog and private file write command in Tauri mode', async () => {
    api.isTauri.mockReturnValue(true)
    api.save.mockResolvedValue('/tmp/statement.csv')
    api.tauriInvoke.mockResolvedValue('/tmp/statement.csv')
    const fetchText = vi.fn()
    await expect(
      saveWalletStatementFile(
        { from: 10, to: 20, includeNotes: true, format: 'csv' },
        fetchText
      )
    ).resolves.toBe('/tmp/statement.csv')
    expect(api.save).toHaveBeenCalledWith({
      defaultPath: 'vtorrent-statement.csv',
      filters: [{ name: 'CSV', extensions: ['csv'] }],
    })
    expect(api.tauriInvoke).toHaveBeenCalledWith('save_wallet_statement_file', {
      path: '/tmp/statement.csv',
      format: 'csv',
      from: 10,
      to: 20,
      includeNotes: true,
    })
    expect(fetchText).not.toHaveBeenCalled()
  })

  it('does nothing when the desktop save dialog is cancelled', async () => {
    api.isTauri.mockReturnValue(true)
    api.save.mockResolvedValue(null)
    const fetchText = vi.fn()
    await expect(
      saveWalletStatementFile({ format: 'json' }, fetchText)
    ).resolves.toBeNull()
    expect(api.tauriInvoke).not.toHaveBeenCalled()
    expect(fetchText).not.toHaveBeenCalled()
  })
})
