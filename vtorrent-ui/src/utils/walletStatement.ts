import { isTauri, tauriInvoke } from '../api'

export type WalletStatementFormat = 'csv' | 'json'

export interface WalletStatementExportOptions {
  from?: number
  to?: number
  includeNotes?: boolean
  format: WalletStatementFormat
}

/** Download a backend-rendered statement export as a sensitive local file. */
export function downloadWalletStatement(
  text: string,
  format: WalletStatementFormat
): void {
  const type = format === 'csv' ? 'text/csv;charset=utf-8' : 'application/json;charset=utf-8'
  const blob = new Blob([text], { type })
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = `vtorrent-statement.${format}`
  anchor.click()
  URL.revokeObjectURL(url)
}

/**
 * Save a statement export. The desktop app uses a save dialog and a 0600 file
 * write command; browser mode asks the backend for rendered text and downloads it.
 */
export async function saveWalletStatementFile(
  options: WalletStatementExportOptions,
  fetchText: () => Promise<string>
): Promise<string | null> {
  if (isTauri()) {
    const { save } = await import('@tauri-apps/plugin-dialog')
    const selected = await save({
      defaultPath: `vtorrent-statement.${options.format}`,
      filters: [{ name: options.format.toUpperCase(), extensions: [options.format] }],
    })
    if (!selected) return null
    return tauriInvoke<string>('save_wallet_statement_file', {
      path: selected,
      format: options.format,
      from: options.from ?? null,
      to: options.to ?? null,
      includeNotes: options.includeNotes ?? false,
    })
  }
  const text = await fetchText()
  downloadWalletStatement(text, options.format)
  return `vtorrent-statement.${options.format}`
}
