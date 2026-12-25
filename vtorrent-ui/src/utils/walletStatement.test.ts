// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { downloadWalletStatement } from './walletStatement'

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
