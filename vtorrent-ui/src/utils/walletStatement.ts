import type { WalletStatement } from '../hooks/useNode'

export const WALLET_STATEMENT_CSV_HEADER =
  'date,txid,direction,counterparty,amount_vtr,fee_vtr,confirmations,block_height,category,note'

function csvField(value: string | number | null | undefined): string {
  const text = String(value ?? '')
  if (text.includes(',') || text.includes('"') || text.includes('\n') || text.includes('\r')) {
    return `"${text.replace(/"/g, '""')}"`
  }
  return text
}

export function buildWalletStatementCsv(statement: WalletStatement): string {
  const header = `${WALLET_STATEMENT_CSV_HEADER}\n`
  return statement.transactions.reduce((csv, tx) => {
    const row = [
      tx.date,
      tx.txid,
      tx.direction,
      tx.counterparty ?? '',
      tx.amountVtr,
      tx.feeVtr,
      tx.confirmations,
      tx.blockHeight,
      tx.category,
      tx.note ?? '',
    ]
      .map(csvField)
      .join(',')
    return `${csv}${row}\n`
  }, header)
}

export function buildWalletStatementJson(statement: WalletStatement): string {
  return JSON.stringify(statement, null, 2)
}

function downloadText(text: string, type: string, filename: string): void {
  const blob = new Blob([text], { type })
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = filename
  anchor.click()
  URL.revokeObjectURL(url)
}

export function downloadWalletStatementCsv(statement: WalletStatement): void {
  downloadText(
    buildWalletStatementCsv(statement),
    'text/csv;charset=utf-8',
    'vtorrent-statement.csv'
  )
}

export function downloadWalletStatementJson(statement: WalletStatement): void {
  downloadText(
    buildWalletStatementJson(statement),
    'application/json;charset=utf-8',
    'vtorrent-statement.json'
  )
}
