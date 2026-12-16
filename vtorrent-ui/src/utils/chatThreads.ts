import type { ChatMagnetCard, ChatThreadRef } from '../hooks/useChat'

export interface ChatNavigationState {
  thread: ChatThreadRef
  magnetDraft?: ChatMagnetCard | null
}

const MAX_LABEL_BYTES = 128
const MAX_MAGNET_BYTES = 2048
const INFO_HASH_PATTERN = /^[0-9a-fA-F]{40}$/
const TRADE_REFERENCE_PATTERN = /^[A-Za-z0-9:_.-]{1,64}$/

function utf8Length(value: string): number {
  return new TextEncoder().encode(value).length
}

function truncateUtf8(value: string, maxBytes: number): string {
  if (utf8Length(value) <= maxBytes) return value
  let result = ''
  let bytes = 0
  for (const char of value) {
    const charBytes = utf8Length(char)
    if (bytes + charBytes > maxBytes) break
    result += char
    bytes += charBytes
  }
  return result
}

function isUnsafeChar(char: string): boolean {
  const code = char.codePointAt(0) ?? 0
  return (
    code <= 0x1f ||
    (code >= 0x7f && code <= 0x9f) ||
    code === 0x061c ||
    (code >= 0x200b && code <= 0x200f) ||
    (code >= 0x202a && code <= 0x202e) ||
    (code >= 0x2060 && code <= 0x2069) ||
    code === 0xfeff ||
    (code >= 0xfff9 && code <= 0xfffb) ||
    (code >= 0xe0000 && code <= 0xe007f)
  )
}

function sanitizeText(value: string): string {
  let result = ''
  for (const char of value) {
    if (!isUnsafeChar(char)) result += char
  }
  return result.trim()
}

function sanitizeBoundedText(value: string): string {
  return truncateUtf8(sanitizeText(value), MAX_LABEL_BYTES).trim()
}

function normalizeInfoHash(value: unknown): string | null {
  if (typeof value !== 'string' || !INFO_HASH_PATTERN.test(value)) return null
  return value.toLowerCase()
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function threadKey(thread: ChatThreadRef): string {
  return thread.kind === 'torrent'
    ? `torrent:${thread.infoHash.toLowerCase()}`
    : `trade:${thread.reference}`
}

export function shortThreadLabel(thread: ChatThreadRef): string {
  if (thread.kind === 'torrent') {
    const name = typeof thread.name === 'string' ? sanitizeBoundedText(thread.name) : ''
    if (name) return name
    return thread.infoHash.toLowerCase().slice(0, 12)
  }
  const label = typeof thread.label === 'string' ? sanitizeBoundedText(thread.label) : ''
  if (label) return label
  return truncateUtf8(thread.reference, MAX_LABEL_BYTES)
}

export function buildTorrentShare(input: {
  infoHash: string
  name: string
  sizeBytes: number
  trackers: string[]
}): ChatNavigationState | null {
  const infoHash = normalizeInfoHash(input.infoHash)
  if (!infoHash) return null

  const sanitized = sanitizeBoundedText(typeof input.name === 'string' ? input.name : '')
  const name = sanitized || infoHash.slice(0, 12)
  let magnet = `magnet:?xt=urn:btih:${infoHash}&dn=${encodeURIComponent(name)}`
  const trackers = Array.isArray(input.trackers) ? input.trackers : []
  for (const tracker of trackers) {
    if (typeof tracker !== 'string') continue
    const candidate = `${magnet}&tr=${encodeURIComponent(tracker)}`
    if (utf8Length(candidate) <= MAX_MAGNET_BYTES) magnet = candidate
  }

  const totalSize =
    typeof input.sizeBytes === 'number' &&
    Number.isSafeInteger(input.sizeBytes) &&
    input.sizeBytes >= 0
      ? input.sizeBytes
      : null

  return {
    thread: { kind: 'torrent', infoHash, name },
    magnetDraft: { infoHash, name, totalSize, magnet },
  }
}

export function buildTradeDiscussion(order: {
  id: string
  offerAsset: string
  requestAsset: string
}): ChatNavigationState | null {
  if (!isRecord(order)) return null
  const reference = typeof order.id === 'string' ? order.id : ''
  if (!TRADE_REFERENCE_PATTERN.test(reference)) return null

  const offer = sanitizeBoundedText(typeof order.offerAsset === 'string' ? order.offerAsset : '')
  const request = sanitizeBoundedText(typeof order.requestAsset === 'string' ? order.requestAsset : '')
  const joined = [offer, request].filter(Boolean).join('/')
  const label = joined ? truncateUtf8(joined, MAX_LABEL_BYTES) : undefined
  return {
    thread: {
      kind: 'trade',
      reference,
      ...(label ? { label } : {}),
    },
  }
}

function parseThreadRef(value: unknown): ChatThreadRef | null {
  if (!isRecord(value)) return null
  if (value.kind === 'torrent') {
    const infoHash = normalizeInfoHash(value.infoHash)
    if (!infoHash) return null
    if (value.name !== undefined && value.name !== null && typeof value.name !== 'string') {
      return null
    }
    const name = typeof value.name === 'string' ? sanitizeBoundedText(value.name) : ''
    return {
      kind: 'torrent',
      infoHash,
      ...(name ? { name } : {}),
    }
  }
  if (value.kind === 'trade') {
    if (typeof value.reference !== 'string' || !TRADE_REFERENCE_PATTERN.test(value.reference)) {
      return null
    }
    if (value.label !== undefined && value.label !== null && typeof value.label !== 'string') {
      return null
    }
    const label = typeof value.label === 'string' ? sanitizeBoundedText(value.label) : ''
    return {
      kind: 'trade',
      reference: value.reference,
      ...(label ? { label } : {}),
    }
  }
  return null
}

function parseMagnetCard(
  value: unknown,
  thread: ChatThreadRef,
): ChatMagnetCard | null {
  if (!isRecord(value)) return null
  const infoHash = normalizeInfoHash(value.infoHash)
  if (!infoHash) return null
  if (typeof value.name !== 'string') return null
  const name = sanitizeBoundedText(value.name)
  if (!name) return null

  let totalSize: number | null = null
  if (value.totalSize !== undefined && value.totalSize !== null) {
    if (
      typeof value.totalSize !== 'number' ||
      !Number.isSafeInteger(value.totalSize) ||
      value.totalSize < 0
    ) {
      return null
    }
    totalSize = value.totalSize
  }

  if (typeof value.magnet !== 'string') return null
  const magnet = value.magnet
  if (!magnet.startsWith('magnet:?') || utf8Length(magnet) > MAX_MAGNET_BYTES) return null
  for (const char of magnet) {
    if (isUnsafeChar(char) || /\s/.test(char)) return null
  }
  let hasXt = false
  for (const parameter of magnet.slice('magnet:?'.length).split('&')) {
    const separator = parameter.indexOf('=')
    if (separator <= 0) return null
    const key = parameter.slice(0, separator)
    const parameterValue = parameter.slice(separator + 1)
    if (key !== 'xt') continue
    if (!parameterValue.startsWith('urn:btih:')) return null
    const hashPart = parameterValue.slice('urn:btih:'.length)
    if (!INFO_HASH_PATTERN.test(hashPart) || hashPart.toLowerCase() !== infoHash) return null
    hasXt = true
  }
  if (!hasXt) return null
  if (thread.kind === 'torrent' && thread.infoHash !== infoHash) return null

  return { infoHash, name, totalSize, magnet }
}

export function parseChatNavigation(state: unknown): ChatNavigationState | null {
  if (!isRecord(state)) return null
  const thread = parseThreadRef(state.thread)
  if (!thread) return null

  if (state.magnetDraft === undefined || state.magnetDraft === null) {
    return { thread }
  }
  if (thread.kind !== 'torrent') return null
  const magnetDraft = parseMagnetCard(state.magnetDraft, thread)
  if (!magnetDraft) return null
  return { thread, magnetDraft }
}
