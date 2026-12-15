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
  invitationDigest: string
  addedAt: number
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
  contacts: ChatContact[]
  blocks: ChatBlock[]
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
