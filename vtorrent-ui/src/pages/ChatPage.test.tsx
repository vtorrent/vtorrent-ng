// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import ChatPage from './ChatPage'
import type { ChatContact, ChatMessage, ChatProfile } from '../hooks/useChat'

const chat = vi.hoisted(() => ({
  status: vi.fn(),
  profile: vi.fn(),
  enable: vi.fn(),
  disable: vi.fn(),
  rotate: vi.fn(),
  importContact: vi.fn(),
  confirmEndpoint: vi.fn(),
  removeContact: vi.fn(),
  block: vi.fn(),
  unblock: vi.fn(),
  request: vi.fn(),
  accept: vi.fn(),
  decline: vi.fn(),
  send: vi.fn(),
  listMessages: vi.fn(),
  mute: vi.fn(),
  setPresence: vi.fn(),
  prepareProof: vi.fn(),
  sendProof: vi.fn(),
  events: null as null | {
    onUnread?: (event: unknown) => void
    onAddressProof?: (event: unknown) => void
  },
}))

vi.mock('../hooks/useChat', () => ({
  fetchChatStatus: chat.status,
  fetchChatProfile: chat.profile,
  enableChat: chat.enable,
  disableChat: chat.disable,
  rotateChatInvitation: chat.rotate,
  importChatContact: chat.importContact,
  confirmChatContactEndpoint: chat.confirmEndpoint,
  removeChatContact: chat.removeContact,
  blockChatIdentity: chat.block,
  unblockChatIdentity: chat.unblock,
  requestChatContact: chat.request,
  acceptChatRequest: chat.accept,
  declineChatRequest: chat.decline,
  sendChatMessage: chat.send,
  listChatMessages: chat.listMessages,
  muteChatContact: chat.mute,
  setChatPresenceEnabled: chat.setPresence,
  prepareChatAddressProof: chat.prepareProof,
  sendChatAddressProof: chat.sendProof,
  useChatEvents: (handlers: typeof chat.events) => {
    chat.events = handlers
  },
}))

function makeContact(overrides: Partial<ChatContact> = {}): ChatContact {
  return {
    signingKey: 'cc'.repeat(33),
    noiseKey: 'dd'.repeat(32),
    overlayNodeId: '11'.repeat(32),
    endpoint: '127.0.0.1:22530',
    endpointConfirmed: true,
    alias: 'Bob',
    addedAt: 1,
    outgoingRequest: false,
    incomingRequest: false,
    acceptedIncoming: false,
    acceptedOutgoing: false,
    requestId: null,
    muted: false,
    presenceEnabled: false,
    lastSeenAt: null,
    verifiedAddress: null,
    verifiedAt: null,
    ...overrides,
  }
}

const contact = makeContact()

const profile: ChatProfile = {
  network: 'vtorrent-testnet',
  signingKey: 'aa'.repeat(33),
  noiseKey: 'bb'.repeat(32),
  fingerprint: '1111-2222-3333-4444-5555-6666-7777-8888',
  enabled: true,
  qr: 'vtrchat1:abc',
  qrExpiresAt: 2_000_000_000,
  overlayNodeId: '99'.repeat(32),
  endpoint: '127.0.0.1:22526',
  contacts: [],
  blocks: [],
}

const enabledStatus = {
  state: 'enabled' as const,
  message: 'Chat is enabled.',
  requiredSats: 0,
  balanceSats: 0,
  restoreRequired: false,
}

describe('ChatPage', () => {
  beforeEach(() => {
    chat.status.mockReset()
    chat.profile.mockReset()
    chat.enable.mockReset()
    chat.disable.mockReset()
    chat.rotate.mockReset()
    chat.importContact.mockReset()
    chat.confirmEndpoint.mockReset()
    chat.removeContact.mockReset()
    chat.block.mockReset()
    chat.unblock.mockReset()
    chat.request.mockReset()
    chat.accept.mockReset()
    chat.decline.mockReset()
    chat.send.mockReset()
    chat.listMessages.mockReset()
    chat.mute.mockReset()
    chat.setPresence.mockReset()
    chat.prepareProof.mockReset()
    chat.sendProof.mockReset()
    chat.events = null
    chat.listMessages.mockResolvedValue([])
  })

  afterEach(() => {
    cleanup()
    vi.useRealTimers()
    vi.restoreAllMocks()
  })

  it('shows the locked notice', async () => {
    chat.status.mockResolvedValue({
      state: 'locked',
      message: 'Unlock your wallet to use chat.',
      requiredSats: 0,
      balanceSats: 0,
      restoreRequired: false,
    })
    render(<ChatPage />)
    expect(await screen.findByTestId('chat-notice')).toHaveTextContent('Unlock your wallet')
  })

  it('shows the holding shortfall', async () => {
    chat.status.mockResolvedValue({
      state: 'ineligible',
      message: 'Using chat requires holding at least 100.00 VTR',
      requiredSats: 10_000_000_000,
      balanceSats: 0,
      restoreRequired: false,
    })
    render(<ChatPage />)
    expect(await screen.findByTestId('chat-notice')).toHaveTextContent('100.00 VTR')
  })

  it('enables chat and shows the invitation QR', async () => {
    chat.status.mockResolvedValue({
      state: 'disabled',
      message: 'Chat is not enabled.',
      requiredSats: 0,
      balanceSats: 0,
      restoreRequired: false,
    })
    chat.enable.mockResolvedValue(profile)
    render(<ChatPage />)
    fireEvent.click(await screen.findByTestId('chat-enable'))
    expect(await screen.findByTestId('chat-qr-value')).toHaveTextContent('vtrchat1:')
  })

  it('imports a contact and lists it', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue(profile)
    chat.importContact.mockResolvedValue({ ...profile, contacts: [contact] })
    render(<ChatPage />)
    fireEvent.change(await screen.findByTestId('chat-import-qr'), {
      target: { value: 'vtrchat1:abc' },
    })
    fireEvent.click(screen.getByTestId('chat-import-submit'))
    expect(await screen.findByText('Bob')).toBeInTheDocument()
  })

  it('shows the restore notice without an enable button', async () => {
    chat.status.mockResolvedValue({
      state: 'disabled',
      message: 'chat data exists but this wallet cannot open it',
      requiredSats: 0,
      balanceSats: 0,
      restoreRequired: true,
    })
    render(<ChatPage />)
    expect(await screen.findByTestId('chat-orphaned')).toHaveTextContent('chat data exists')
    expect(screen.queryByTestId('chat-enable')).not.toBeInTheDocument()
  })

  it('requires the replace checkbox for a changed key', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue(profile)
    chat.importContact
      .mockRejectedValueOnce('identity changed: saved contact has a different chat key')
      .mockResolvedValueOnce({ ...profile, contacts: [contact] })
    render(<ChatPage />)
    fireEvent.change(await screen.findByTestId('chat-import-qr'), {
      target: { value: 'vtrchat1:abc' },
    })
    fireEvent.click(screen.getByTestId('chat-import-submit'))
    expect(await screen.findByText(/identity changed/i)).toBeInTheDocument()
    fireEvent.click(screen.getByTestId('chat-import-replace'))
    fireEvent.click(screen.getByTestId('chat-import-submit'))
    await waitFor(() =>
      expect(chat.importContact).toHaveBeenLastCalledWith('vtrchat1:abc', null, true),
    )
  })

  it('blocks and unblocks a contact', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [contact] })
    chat.block.mockResolvedValue({
      ...profile,
      contacts: [],
      blocks: [{ signingKey: contact.signingKey, blockedAt: 2 }],
    })
    chat.unblock.mockResolvedValue(profile)
    render(<ChatPage />)
    fireEvent.click(await screen.findByTestId(`chat-block-${contact.signingKey}`))
    expect(await screen.findByTestId(`chat-unblock-${contact.signingKey}`)).toBeInTheDocument()
    fireEvent.click(screen.getByTestId(`chat-unblock-${contact.signingKey}`))
    await waitFor(() => expect(chat.unblock).toHaveBeenCalledWith(contact.signingKey))
  })

  it('retries after the profile fails to load', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile
      .mockRejectedValueOnce('profile unavailable')
      .mockResolvedValueOnce(profile)
    render(<ChatPage />)
    expect(await screen.findByText('profile unavailable')).toBeInTheDocument()
    fireEvent.click(screen.getByTestId('chat-retry'))
    expect(await screen.findByTestId('chat-qr-value')).toHaveTextContent('vtrchat1:')
  })

  it('disables chat and hides the QR', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue(profile)
    chat.disable.mockResolvedValue(undefined)
    render(<ChatPage />)
    fireEvent.click(await screen.findByTestId('chat-disable'))
    expect(await screen.findByTestId('chat-enable')).toBeInTheDocument()
    expect(screen.queryByTestId('chat-qr-value')).not.toBeInTheDocument()
  })

  it('shows incoming requests and accepts them', async () => {
    const key = contact.signingKey
    const incoming = makeContact({
      incomingRequest: true,
      requestId: '55'.repeat(16),
    })
    const accepted = { ...incoming, acceptedIncoming: true }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [incoming] })
    chat.accept.mockResolvedValue({ ...profile, contacts: [accepted] })
    render(<ChatPage />)
    const acceptButton = await screen.findByTestId(`chat-accept-${key}`)
    expect(screen.getByTestId('chat-request-status')).toHaveTextContent('Incoming request')
    fireEvent.click(acceptButton)
    await waitFor(() => expect(chat.accept).toHaveBeenCalledWith(key))
    await waitFor(() =>
      expect(screen.getByTestId('chat-request-status')).toHaveTextContent('Accepted'),
    )
    expect(screen.queryByTestId(`chat-accept-${key}`)).not.toBeInTheDocument()
  })

  it('shows a preview and sends the request', async () => {
    const key = contact.signingKey
    const preview = makeContact()
    const waiting = {
      ...preview,
      outgoingRequest: true,
      requestId: '77'.repeat(16),
    }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [preview] })
    chat.request.mockResolvedValue({ ...profile, contacts: [waiting] })
    render(<ChatPage />)
    const requestButton = await screen.findByTestId(`chat-send-request-${key}`)
    expect(screen.getByTestId('chat-request-status')).toHaveTextContent('New contact')
    fireEvent.click(requestButton)
    await waitFor(() => expect(chat.request).toHaveBeenCalledWith(key))
    await waitFor(() =>
      expect(screen.getByTestId('chat-request-status')).toHaveTextContent(/waiting/i),
    )
    expect(screen.getByTestId('chat-outgoing-waiting')).toBeInTheDocument()
    expect(screen.queryByTestId(`chat-send-request-${key}`)).not.toBeInTheDocument()
  })

  it('sends a message and shows delivery state', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '88'.repeat(16),
    })
    const pending: ChatMessage = {
      messageId: '12'.repeat(16),
      contactSigningKey: accepted.signingKey,
      direction: 'outgoing',
      body: 'hello there',
      timestamp: 1_700_000_000,
      state: 'pending',
      attempts: 0,
    }
    const delivered: ChatMessage = { ...pending, state: 'delivered' }
    let stored: ChatMessage[] = []
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockImplementation(async () => stored)
    chat.send.mockImplementation(async () => {
      stored = [pending]
      return pending
    })
    render(<ChatPage />)
    const input = await screen.findByTestId('chat-message-input')
    fireEvent.change(input, { target: { value: 'hello there' } })
    fireEvent.click(screen.getByTestId('chat-send'))
    await waitFor(() => expect(chat.send).toHaveBeenCalledWith(accepted.signingKey, 'hello there'))
    expect(await screen.findByTestId(`chat-message-body-${pending.messageId}`)).toHaveTextContent(
      'hello there',
    )
    expect(screen.getByTestId(`chat-message-state-${pending.messageId}`)).toHaveTextContent(
      'Pending',
    )
    stored = [delivered]
    await waitFor(
      () =>
        expect(screen.getByTestId(`chat-message-state-${pending.messageId}`)).toHaveTextContent(
          'Delivered',
        ),
      { timeout: 3000 },
    )
  })

  it('crossed request disables send until both accept', async () => {
    const key = contact.signingKey
    const crossed = makeContact({
      outgoingRequest: true,
      incomingRequest: true,
      acceptedOutgoing: true,
      acceptedIncoming: false,
      requestId: '99'.repeat(16),
    })
    const bothAccepted = { ...crossed, acceptedIncoming: true }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [crossed] })
    chat.accept.mockResolvedValue({ ...profile, contacts: [bothAccepted] })
    render(<ChatPage />)
    const input = await screen.findByTestId('chat-message-input')
    expect(input).toBeDisabled()
    expect(screen.getByTestId('chat-send')).toBeDisabled()
    fireEvent.click(screen.getByTestId(`chat-accept-${key}`))
    await waitFor(() => expect(chat.accept).toHaveBeenCalledWith(key))
    await waitFor(() => expect(screen.getByTestId('chat-message-input')).toBeEnabled())
    fireEvent.change(screen.getByTestId('chat-message-input'), {
      target: { value: 'ready now' },
    })
    expect(screen.getByTestId('chat-send')).toBeEnabled()
  })

  it('blocks and mutes a contact', async () => {
    const key = contact.signingKey
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: 'aa'.repeat(16),
    })
    const muted = { ...accepted, muted: true }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.mute.mockResolvedValue({ ...profile, contacts: [muted] })
    chat.block.mockResolvedValue({
      ...profile,
      contacts: [],
      blocks: [{ signingKey: key, blockedAt: 5 }],
    })
    render(<ChatPage />)
    fireEvent.click(await screen.findByTestId(`chat-mute-${key}`))
    await waitFor(() => expect(chat.mute).toHaveBeenCalledWith(key, true))
    await waitFor(() => expect(screen.getByTestId(`chat-mute-${key}`)).toHaveTextContent('Unmute'))
    fireEvent.click(screen.getByTestId(`chat-block-${key}`))
    await waitFor(() => expect(chat.block).toHaveBeenCalledWith(key))
    expect(await screen.findByTestId(`chat-unblock-${key}`)).toBeInTheDocument()
    expect(screen.queryByTestId('chat-contact')).not.toBeInTheDocument()
  })

  it('shows offline/unavailable route', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: 'bb'.repeat(16),
    })
    const offlineProfile = {
      ...profile,
      overlayNodeId: null,
      endpoint: null,
      contacts: [accepted],
    }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue(offlineProfile)
    chat.listMessages.mockRejectedValue('chat is offline/unavailable')
    render(<ChatPage />)
    expect(await screen.findByTestId('chat-offline')).toHaveTextContent(/offline/i)
    expect(await screen.findByTestId('chat-error')).toHaveTextContent('chat is offline/unavailable')
    expect(screen.getByTestId('chat-send')).toBeDisabled()
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([])
    fireEvent.click(screen.getByTestId('chat-retry'))
    expect(await screen.findByTestId('chat-route')).toHaveTextContent(profile.overlayNodeId!)
    expect(await screen.findByTestId('chat-endpoint')).toHaveTextContent('127.0.0.1:22526')
    await waitFor(() => expect(screen.queryByTestId('chat-offline')).not.toBeInTheDocument())
  })

  it('renders message bodies as text', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: 'cc'.repeat(16),
    })
    const body = '<img src=x onerror=alert(1)><b>not html</b>'
    const incomingMessage: ChatMessage = {
      messageId: 'dd'.repeat(16),
      contactSigningKey: accepted.signingKey,
      direction: 'incoming',
      body,
      timestamp: 1_700_000_000,
      state: 'delivered',
      attempts: 0,
    }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([incomingMessage])
    const { container } = render(<ChatPage />)
    const bodyNode = await screen.findByTestId(`chat-message-body-${incomingMessage.messageId}`)
    expect(bodyNode.textContent).toBe(body)
    expect(bodyNode.querySelector('img')).toBeNull()
    expect(bodyNode.querySelector('b')).toBeNull()
    expect(container.querySelector('img')).toBeNull()
    expect(document.title).not.toContain('not html')
  })

  it('requires re-import for legacy contacts without an overlay node id', async () => {
    const key = contact.signingKey
    const legacy = makeContact({ overlayNodeId: null, endpoint: null })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [legacy] })
    render(<ChatPage />)
    expect(await screen.findByTestId('chat-reimport')).toHaveTextContent('Re-import contact code')
    expect(screen.queryByTestId('chat-message-input')).not.toBeInTheDocument()
    expect(screen.queryByTestId(`chat-send-request-${key}`)).not.toBeInTheDocument()
  })

  it('clears the composer draft when switching contacts', async () => {
    const first = makeContact({
      alias: 'Alice',
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '12'.repeat(16),
    })
    const second = makeContact({
      signingKey: 'ef'.repeat(33),
      alias: 'Cara',
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '34'.repeat(16),
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [first, second] })
    render(<ChatPage />)
    const input = await screen.findByTestId('chat-message-input')
    fireEvent.change(input, { target: { value: 'draft for Alice' } })
    expect(input).toHaveValue('draft for Alice')
    fireEvent.click(screen.getByTestId(`chat-select-${second.signingKey}`))
    expect(screen.getByTestId('chat-message-input')).toHaveValue('')
  })

  it('clears the composer draft on disable and re-enable', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '56'.repeat(16),
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.disable.mockResolvedValue(undefined)
    chat.enable.mockResolvedValue({ ...profile, contacts: [accepted] })
    render(<ChatPage />)
    const input = await screen.findByTestId('chat-message-input')
    fireEvent.change(input, { target: { value: 'draft before disable' } })
    fireEvent.click(screen.getByTestId('chat-disable'))
    fireEvent.click(await screen.findByTestId('chat-enable'))
    expect(await screen.findByTestId('chat-message-input')).toHaveValue('')
  })

  it('toggles sharing online status for an accepted contact', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '01'.repeat(16),
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.setPresence.mockResolvedValue({
      ...profile,
      contacts: [{ ...accepted, presenceEnabled: true }],
    })
    render(<ChatPage />)
    const toggle = await screen.findByTestId(`chat-presence-${accepted.signingKey}`)
    expect(toggle).not.toBeChecked()
    fireEvent.click(toggle)
    await waitFor(() =>
      expect(chat.setPresence).toHaveBeenCalledWith(accepted.signingKey, true),
    )
    await waitFor(() =>
      expect(screen.getByTestId(`chat-presence-${accepted.signingKey}`)).toBeChecked(),
    )
  })

  it('shows an online dot within ninety seconds and no last-seen timestamp', async () => {
    const now = 1_700_000_000
    vi.spyOn(Date, 'now').mockReturnValue(now * 1000)
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '02'.repeat(16),
      lastSeenAt: now - 10,
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    render(<ChatPage />)
    expect(await screen.findByTestId(`chat-online-${accepted.signingKey}`)).toBeInTheDocument()
    expect(screen.queryByTestId('chat-last-seen')).not.toBeInTheDocument()
    expect(screen.queryByText(/last seen/i)).not.toBeInTheDocument()
  })

  it('hides the online dot after ninety seconds', async () => {
    const now = 1_700_000_000
    vi.spyOn(Date, 'now').mockReturnValue(now * 1000)
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '03'.repeat(16),
      lastSeenAt: now - 100,
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    render(<ChatPage />)
    expect(await screen.findByTestId(`chat-select-${accepted.signingKey}`)).toBeInTheDocument()
    expect(screen.queryByTestId(`chat-online-${accepted.signingKey}`)).not.toBeInTheDocument()
  })

  it('prepares an address proof preview without sending', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '04'.repeat(16),
    })
    const preview = {
      challengeHex: 'ab'.repeat(16),
      issuedAt: 1_700_000_000,
      expiresAt: 1_700_003_600,
      message: 'vtorrent-chat-address-proof-v1\nvtorrent-testnet\nexact message',
    }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.prepareProof.mockResolvedValue(preview)
    render(<ChatPage />)
    fireEvent.change(await screen.findByTestId('chat-proof-address'), {
      target: { value: 'VwalletAddress' },
    })
    fireEvent.click(screen.getByTestId('chat-proof-prepare'))
    await waitFor(() =>
      expect(chat.prepareProof).toHaveBeenCalledWith(accepted.signingKey, 'VwalletAddress'),
    )
    await waitFor(() =>
      expect(screen.getByTestId('chat-proof-message').textContent).toBe(preview.message),
    )
    expect(chat.sendProof).not.toHaveBeenCalled()
  })

  it('cancels an address proof preview without sending', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '05'.repeat(16),
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.prepareProof.mockResolvedValue({
      challengeHex: 'cd'.repeat(16),
      issuedAt: 1_700_000_000,
      expiresAt: 1_700_003_600,
      message: 'preview message',
    })
    render(<ChatPage />)
    fireEvent.change(await screen.findByTestId('chat-proof-address'), {
      target: { value: 'VwalletAddress' },
    })
    fireEvent.click(screen.getByTestId('chat-proof-prepare'))
    await screen.findByTestId('chat-proof-message')
    fireEvent.click(screen.getByTestId('chat-proof-cancel'))
    expect(screen.queryByTestId('chat-proof-preview')).not.toBeInTheDocument()
    expect(chat.sendProof).not.toHaveBeenCalled()
  })

  it('sends the exact preview parameters on confirm and refreshes the profile', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '06'.repeat(16),
    })
    const verified = {
      ...accepted,
      verifiedAddress: 'VwalletAddress',
      verifiedAt: 1_700_000_050,
    }
    const preview = {
      challengeHex: 'ef'.repeat(16),
      issuedAt: 1_700_000_000,
      expiresAt: 1_700_003_600,
      message: 'vtorrent-chat-address-proof-v1\nvtorrent-testnet\nexact preview',
    }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile
      .mockResolvedValueOnce({ ...profile, contacts: [accepted] })
      .mockResolvedValueOnce({ ...profile, contacts: [verified] })
    chat.prepareProof.mockResolvedValue(preview)
    chat.sendProof.mockResolvedValue({
      address: 'VwalletAddress',
      message: preview.message,
    })
    render(<ChatPage />)
    fireEvent.change(await screen.findByTestId('chat-proof-address'), {
      target: { value: 'VwalletAddress' },
    })
    fireEvent.click(screen.getByTestId('chat-proof-prepare'))
    await screen.findByTestId('chat-proof-message')
    fireEvent.click(screen.getByTestId('chat-proof-confirm'))
    await waitFor(() =>
      expect(chat.sendProof).toHaveBeenCalledWith(
        accepted.signingKey,
        'VwalletAddress',
        preview.challengeHex,
        preview.issuedAt,
        preview.expiresAt,
      ),
    )
    await waitFor(() =>
      expect(screen.getByTestId('chat-verified-address')).toHaveTextContent('VwalletAddress'),
    )
    expect(screen.queryByTestId('chat-proof-preview')).not.toBeInTheDocument()
  })

  it('increments and clears unread badges from generic unread events', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '07'.repeat(16),
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    render(<ChatPage />)
    await screen.findByTestId(`chat-select-${accepted.signingKey}`)
    act(() => {
      chat.events?.onUnread?.({
        contactSigningKey: accepted.signingKey,
        alias: 'Bob',
        count: 1,
        body: 'secret body text',
      })
    })
    expect(await screen.findByTestId(`chat-unread-${accepted.signingKey}`)).toHaveTextContent('1')
    expect(screen.getByTestId('chat-unread-notice')).toHaveTextContent('New message from Bob')
    expect(screen.getByTestId('chat-unread-notice').textContent).not.toContain('secret body text')
    act(() => {
      chat.events?.onUnread?.({
        contactSigningKey: accepted.signingKey,
        alias: 'Bob',
        count: 1,
      })
    })
    await waitFor(() =>
      expect(screen.getByTestId(`chat-unread-${accepted.signingKey}`)).toHaveTextContent('2'),
    )
    fireEvent.click(screen.getByTestId(`chat-select-${accepted.signingKey}`))
    await waitFor(() =>
      expect(screen.queryByTestId(`chat-unread-${accepted.signingKey}`)).not.toBeInTheDocument(),
    )
  })

  it('ignores unread events for muted contacts', async () => {
    const muted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '08'.repeat(16),
      muted: true,
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [muted] })
    render(<ChatPage />)
    await screen.findByTestId(`chat-select-${muted.signingKey}`)
    act(() => {
      chat.events?.onUnread?.({
        contactSigningKey: muted.signingKey,
        alias: 'Bob',
        count: 1,
      })
    })
    expect(screen.queryByTestId(`chat-unread-${muted.signingKey}`)).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-unread-notice')).not.toBeInTheDocument()
  })

  it('updates the verified address on address proof events', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '09'.repeat(16),
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    render(<ChatPage />)
    await screen.findByTestId(`chat-select-${accepted.signingKey}`)
    act(() => {
      chat.events?.onAddressProof?.({
        contactSigningKey: accepted.signingKey,
        address: 'VverifiedAddress',
        verifiedAt: 1_700_000_077,
      })
    })
    expect(await screen.findByTestId('chat-verified-address')).toHaveTextContent('VverifiedAddress')
  })

  it('clears history, QR, and contacts when status becomes ineligible', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '10'.repeat(16),
      lastSeenAt: 1_700_000_000,
    })
    const message: ChatMessage = {
      messageId: '21'.repeat(16),
      contactSigningKey: accepted.signingKey,
      direction: 'incoming',
      body: 'private history',
      timestamp: 1_700_000_000,
      state: 'delivered',
      attempts: 0,
    }
    chat.status
      .mockResolvedValueOnce(enabledStatus)
      .mockResolvedValue({
        state: 'ineligible',
        message: 'Using chat requires holding at least 100.00 VTR',
        requiredSats: 10_000_000_000,
        balanceSats: 0,
        restoreRequired: false,
      })
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([message])
    vi.useFakeTimers({ shouldAdvanceTime: true })
    render(<ChatPage />)
    expect(await screen.findByTestId('chat-qr-value')).toBeInTheDocument()
    expect(await screen.findByTestId(`chat-message-body-${message.messageId}`)).toBeInTheDocument()
    expect(screen.getByTestId(`chat-contact-endpoint-${accepted.signingKey}`)).toBeInTheDocument()

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000)
    })

    expect(await screen.findByTestId('chat-notice')).toHaveTextContent('100.00 VTR')
    expect(screen.queryByTestId('chat-qr-value')).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-contact')).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-message-body-${message.messageId}`),
    ).not.toBeInTheDocument()
    expect(screen.queryByTestId(`chat-online-${accepted.signingKey}`)).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-send-form')).not.toBeInTheDocument()
  })

  it('clears cached history when the profile poll fails', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '11'.repeat(16),
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile
      .mockResolvedValueOnce({ ...profile, contacts: [accepted] })
      .mockRejectedValue('profile unavailable')
    vi.useFakeTimers({ shouldAdvanceTime: true })
    render(<ChatPage />)
    expect(await screen.findByTestId('chat-qr-value')).toBeInTheDocument()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000)
    })
    expect(await screen.findByTestId('chat-error')).toHaveTextContent('profile unavailable')
    expect(screen.queryByTestId('chat-qr-value')).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-contact')).not.toBeInTheDocument()
  })

  it('disables chat from the ineligible state', async () => {
    chat.status.mockResolvedValue({
      state: 'ineligible',
      message: 'Using chat requires holding at least 100.00 VTR',
      requiredSats: 10_000_000_000,
      balanceSats: 0,
      restoreRequired: false,
    })
    chat.disable.mockResolvedValue(undefined)
    render(<ChatPage />)
    fireEvent.click(await screen.findByTestId('chat-disable-ineligible'))
    await waitFor(() => expect(chat.disable).toHaveBeenCalled())
    expect(await screen.findByTestId('chat-enable')).toBeInTheDocument()
    expect(screen.queryByTestId('chat-notice')).not.toBeInTheDocument()
  })

  it('confirms a local network endpoint before sending a request', async () => {
    const key = contact.signingKey
    const local = makeContact({
      endpoint: '192.168.1.5:22526',
      endpointConfirmed: false,
    })
    const confirmed = { ...local, endpointConfirmed: true }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [local] })
    chat.confirmEndpoint.mockResolvedValue({ ...profile, contacts: [confirmed] })
    chat.request.mockResolvedValue({
      ...profile,
      contacts: [{ ...confirmed, outgoingRequest: true, requestId: '55'.repeat(16) }],
    })
    render(<ChatPage />)
    expect(await screen.findByTestId('chat-local-endpoint-notice')).toHaveTextContent(
      'Local network endpoint',
    )
    expect(screen.getByTestId('chat-contact-endpoint')).toHaveTextContent('192.168.1.5:22526')
    expect(screen.getByTestId(`chat-send-request-${key}`)).toBeDisabled()
    fireEvent.click(screen.getByTestId(`chat-confirm-endpoint-${key}`))
    await waitFor(() => expect(chat.confirmEndpoint).toHaveBeenCalledWith(key))
    await waitFor(() => expect(screen.getByTestId(`chat-send-request-${key}`)).toBeEnabled())
    expect(screen.queryByTestId('chat-local-endpoint-notice')).not.toBeInTheDocument()
    fireEvent.click(screen.getByTestId(`chat-send-request-${key}`))
    await waitFor(() => expect(chat.request).toHaveBeenCalledWith(key))
  })

  it('ignores chat events when chat is not enabled', async () => {
    const accepted = makeContact({
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '13'.repeat(16),
    })
    chat.status.mockResolvedValue({
      state: 'locked',
      message: 'Unlock your wallet to use chat.',
      requiredSats: 0,
      balanceSats: 0,
      restoreRequired: false,
    })
    render(<ChatPage />)
    await screen.findByTestId('chat-notice')
    act(() => {
      chat.events?.onUnread?.({
        contactSigningKey: accepted.signingKey,
        alias: 'Bob',
        count: 1,
      })
    })
    expect(screen.queryByTestId('chat-unread-notice')).not.toBeInTheDocument()
  })

  it('clears the composer draft when a removed contact falls back', async () => {
    const first = makeContact({
      alias: 'Alice',
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '78'.repeat(16),
    })
    const second = makeContact({
      signingKey: 'ef'.repeat(33),
      alias: 'Cara',
      outgoingRequest: true,
      acceptedOutgoing: true,
      requestId: '90'.repeat(16),
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [first, second] })
    chat.removeContact.mockResolvedValue({ ...profile, contacts: [second] })
    render(<ChatPage />)
    const input = await screen.findByTestId('chat-message-input')
    fireEvent.change(input, { target: { value: 'draft for Alice' } })
    fireEvent.click(screen.getByTestId(`chat-remove-${first.signingKey}`))
    await waitFor(() =>
      expect(screen.queryByTestId(`chat-remove-${first.signingKey}`)).not.toBeInTheDocument(),
    )
    expect(screen.getByTestId(`chat-remove-${second.signingKey}`)).toBeInTheDocument()
    expect(screen.getByTestId('chat-message-input')).toHaveValue('')
  })
})
