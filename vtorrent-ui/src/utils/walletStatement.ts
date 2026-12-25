export type WalletStatementFormat = 'csv' | 'json'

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
