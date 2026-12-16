import { useEffect, useRef } from 'react'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { camel, isTauri, tauriInvoke } from '../api'

export type ChatAccessState = 'locked' | 'offline' | 'ineligible' | 'disabled' | 'enabled'

export interface ChatStatus {
  state: ChatAccessState
  message: string
  requiredSats: number
  balanceSats: number
  restoreRequired: boolean
}

export interface ChatContact {
  signingKey: string
  noiseKey: string
  overlayNodeId: string | null
  endpoint: string | null
  endpointConfirmed: boolean
  alias: string | null
  addedAt: number
  outgoingRequest: boolean
  incomingRequest: boolean
  acceptedIncoming: boolean
  acceptedOutgoing: boolean
  requestId: string | null
  muted: boolean
  presenceEnabled: boolean
  lastSeenAt: number | null
  verifiedAddress: string | null
  verifiedAt: number | null
}

export interface ChatBlock {
  signingKey: string
  blockedAt: number
}

export interface ChatProfile {
  network: string
  signingKey: string
  noiseKey: string
  fingerprint: string
  enabled: boolean
  qr: string | null
  qrExpiresAt: number | null
  overlayNodeId: string | null
  endpoint: string | null
  contacts: ChatContact[]
  blocks: ChatBlock[]
}

export type ChatMessageState = 'pending' | 'delivered' | 'unconfirmed'
export type ChatMessageDirection = 'incoming' | 'outgoing'

export type ChatThreadRef =
  | { kind: 'torrent'; infoHash: string; name?: string | null }
  | { kind: 'trade'; reference: string; label?: string | null }

export interface ChatMagnetCard {
  infoHash: string
  name: string
  totalSize: number | null
  magnet: string
}

export type ChatThreadFilter =
  | { scope: 'all' }
  | { scope: 'main' }
  | { scope: 'thread'; thread: ChatThreadRef }

export interface ChatThreadSummary {
  thread: ChatThreadRef
  lastMessageAt: number
}

export interface ChatMessage {
  messageId: string
  contactSigningKey: string
  direction: ChatMessageDirection
  body: string
  timestamp: number
  state: ChatMessageState
  attempts: number
  thread?: ChatThreadRef | null
  magnet?: ChatMagnetCard | null
}

export interface AddressProofPreview {
  challengeHex: string
  issuedAt: number
  expiresAt: number
  message: string
}

export interface AddressProofSent {
  address: string
  message: string
}

export interface ChatUnreadEvent {
  contactSigningKey: string
  alias: string | null
  count: number
}

export interface ChatAddressProofEvent {
  contactSigningKey: string
  address: string
  verifiedAt: number
}

export interface ChatEventHandlers {
  onUnread?: (event: ChatUnreadEvent) => void
  onAddressProof?: (event: ChatAddressProofEvent) => void
}

function asRecord(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== 'object') return null
  return value as Record<string, unknown>
}

export function useChatEvents(handlers: ChatEventHandlers, enabled = true): void {
  const handlersRef = useRef(handlers)
  const enabledRef = useRef(enabled)
  useEffect(() => {
    handlersRef.current = handlers
  })
  useEffect(() => {
    enabledRef.current = enabled
  }, [enabled])

  useEffect(() => {
    if (!isTauri() || !enabled) return
    let disposed = false
    let unlisteners: UnlistenFn[] = []
    void (async () => {
      try {
        const [unread, chat] = await Promise.all([
          listen<unknown>('chat-unread', event => {
            if (disposed || !enabledRef.current) return
            const payload = asRecord(event.payload)
            if (!payload) return
            const contactSigningKey = payload.contact_signing_key
            if (typeof contactSigningKey !== 'string') return
            const alias = typeof payload.alias === 'string' ? payload.alias : null
            const rawCount = payload.count
            const count =
              typeof rawCount === 'number' && Number.isFinite(rawCount) && rawCount > 0
                ? Math.floor(rawCount)
                : 1
            handlersRef.current.onUnread?.({ contactSigningKey, alias, count })
          }),
          listen<unknown>('chat-event', event => {
            if (disposed || !enabledRef.current) return
            const payload = asRecord(event.payload)
            if (!payload || payload.kind !== 'address_proof') return
            const contactSigningKey = payload.contact_signing_key
            const address = payload.address
            const verifiedAt = payload.verified_at
            if (
              typeof contactSigningKey !== 'string' ||
              typeof address !== 'string' ||
              typeof verifiedAt !== 'number'
            ) {
              return
            }
            handlersRef.current.onAddressProof?.({
              contactSigningKey,
              address,
              verifiedAt,
            })
          }),
        ])
        if (disposed) {
          unread()
          chat()
          return
        }
        unlisteners = [unread, chat]
      } catch {
        // Tauri event bridge unavailable; keep the page usable without live events.
      }
    })()
    return () => {
      disposed = true
      for (const unlisten of unlisteners) unlisten()
    }
  }, [enabled])
}

function requireDesktop(): void {
  if (!isTauri()) throw new Error('Chat is available in the desktop app')
}

async function invokeChat<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  requireDesktop()
  return camel(await tauriInvoke<unknown>(command, args)) as T
}

export async function fetchChatStatus(): Promise<ChatStatus> {
  return invokeChat<ChatStatus>('get_chat_status')
}

export async function enableChat(): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('enable_chat')
}

export async function disableChat(): Promise<void> {
  await invokeChat<null>('disable_chat')
}

export async function fetchChatProfile(): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('get_chat_profile')
}

export async function rotateChatInvitation(): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('rotate_chat_invitation')
}

export async function importChatContact(
  qr: string,
  alias: string | null,
  replace: boolean,
): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('import_chat_contact', {
    qr,
    alias: alias?.trim() || null,
    replace,
  })
}

export async function confirmChatContactEndpoint(signingKey: string): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('confirm_chat_contact_endpoint', { signingKey })
}

export async function removeChatContact(signingKey: string): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('remove_chat_contact', { signingKey })
}

export async function blockChatIdentity(signingKey: string): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('block_chat_identity', { signingKey })
}

export async function unblockChatIdentity(signingKey: string): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('unblock_chat_identity', { signingKey })
}

export async function requestChatContact(signingKey: string): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('request_chat_contact', { signingKey })
}

export async function acceptChatRequest(signingKey: string): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('accept_chat_request', { signingKey })
}

export async function declineChatRequest(signingKey: string): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('decline_chat_request', { signingKey })
}

function serializeThreadRef(thread: ChatThreadRef): Record<string, unknown> {
  if (thread.kind === 'torrent') {
    return {
      kind: 'torrent',
      info_hash: thread.infoHash,
      ...(thread.name != null ? { name: thread.name } : {}),
    }
  }
  return {
    kind: 'trade',
    reference: thread.reference,
    ...(thread.label != null ? { label: thread.label } : {}),
  }
}

function serializeMagnetCard(magnet: ChatMagnetCard): Record<string, unknown> {
  return {
    info_hash: magnet.infoHash,
    name: magnet.name,
    total_size: magnet.totalSize,
    magnet: magnet.magnet,
  }
}

function serializeThreadFilter(filter: ChatThreadFilter): Record<string, unknown> {
  if (filter.scope === 'thread') {
    return { scope: 'thread', thread: serializeThreadRef(filter.thread) }
  }
  return { scope: filter.scope }
}

export async function sendChatMessage(
  signingKey: string,
  body: string,
  options?: { thread?: ChatThreadRef | null; magnet?: ChatMagnetCard | null },
): Promise<ChatMessage> {
  const args: Record<string, unknown> = { signingKey, body }
  if (options?.thread) args.thread = serializeThreadRef(options.thread)
  if (options?.magnet) args.magnet = serializeMagnetCard(options.magnet)
  return invokeChat<ChatMessage>('send_chat_message', args)
}

export async function listChatMessages(
  signingKey: string,
  limit: number | null = 50,
  before: number | null = null,
  filter?: ChatThreadFilter,
): Promise<ChatMessage[]> {
  const args: Record<string, unknown> = { signingKey, limit, before }
  if (filter !== undefined) args.filter = serializeThreadFilter(filter)
  return invokeChat<ChatMessage[]>('list_chat_messages', args)
}

export async function listChatThreads(signingKey: string): Promise<ChatThreadSummary[]> {
  return invokeChat<ChatThreadSummary[]>('list_chat_threads', { signingKey })
}

export async function muteChatContact(signingKey: string, muted: boolean): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('mute_chat_contact', { signingKey, muted })
}

export async function setChatPresenceEnabled(
  signingKey: string,
  enabled: boolean,
): Promise<ChatProfile> {
  return invokeChat<ChatProfile>('set_chat_presence_enabled', { signingKey, enabled })
}

export async function prepareChatAddressProof(
  contactSigningKey: string,
  address: string,
): Promise<AddressProofPreview> {
  return invokeChat<AddressProofPreview>('prepare_chat_address_proof', {
    contactSigningKey,
    address,
  })
}

export async function sendChatAddressProof(
  contactSigningKey: string,
  address: string,
  challengeHex: string,
  issuedAt: number,
  expiresAt: number,
): Promise<AddressProofSent> {
  return invokeChat<AddressProofSent>('send_chat_address_proof', {
    contactSigningKey,
    address,
    challenge: challengeHex,
    issuedAt,
    expiresAt,
  })
}
