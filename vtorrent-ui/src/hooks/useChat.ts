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

export interface ChatMessage {
  messageId: string
  contactSigningKey: string
  direction: ChatMessageDirection
  body: string
  timestamp: number
  state: ChatMessageState
  attempts: number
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

export async function sendChatMessage(signingKey: string, body: string): Promise<ChatMessage> {
  return invokeChat<ChatMessage>('send_chat_message', { signingKey, body })
}

export async function listChatMessages(
  signingKey: string,
  limit: number | null = 50,
  before: number | null = null,
): Promise<ChatMessage[]> {
  return invokeChat<ChatMessage[]>('list_chat_messages', {
    signingKey,
    limit,
    before,
  })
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
