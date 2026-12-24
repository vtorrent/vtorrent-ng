// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter, useLocation } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import ChatPage from './ChatPage'
import type {
  ChatContact,
  ChatMagnetCard as ChatMagnetCardData,
  ChatMessage,
  ChatProfile,
  ChatThreadRef,
  ChatThreadSummary,
} from '../hooks/useChat'

const wallet = vi.hoisted(() => ({
  defaultAddress: null as string | null,
}))

const node = vi.hoisted(() => ({
  addTorrent: vi.fn(),
}))

vi.mock('../hooks/useWallet', () => ({
  useWallet: () => ({ defaultAddress: wallet.defaultAddress }),
}))

vi.mock('../hooks/useNode', () => ({
  addTorrent: node.addTorrent,
}))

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
  listThreads: vi.fn(),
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
  listChatThreads: chat.listThreads,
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

function LocationStateProbe() {
  const location = useLocation()
  return (
    <span data-testid="location-state">
      {location.state == null ? 'none' : JSON.stringify(location.state)}
    </span>
  )
}

function renderChatPage(state?: unknown) {
  return render(
    <MemoryRouter initialEntries={[{ pathname: '/chat', state }]}>
      <ChatPage />
    </MemoryRouter>,
  )
}

function renderChatPageWithProbe(state?: unknown) {
  return render(
    <MemoryRouter initialEntries={[{ pathname: '/chat', state }]}>
      <ChatPage />
      <LocationStateProbe />
    </MemoryRouter>,
  )
}

function acceptedContact(overrides: Partial<ChatContact> = {}): ChatContact {
  return makeContact({
    outgoingRequest: true,
    acceptedOutgoing: true,
    requestId: '20'.repeat(16),
    ...overrides,
  })
}

function makeMessage(overrides: Partial<ChatMessage> = {}): ChatMessage {
  return {
    messageId: '30'.repeat(16),
    contactSigningKey: contact.signingKey,
    direction: 'incoming',
    body: 'message',
    timestamp: 1_700_000_000,
    state: 'delivered',
    attempts: 0,
    ...overrides,
  }
}

const TORRENT_HASH = 'ab'.repeat(20)
const torrentThread: ChatThreadRef = {
  kind: 'torrent',
  infoHash: TORRENT_HASH,
  name: 'Movie',
}
const MAGNET_DRAFT: ChatMagnetCardData = {
  infoHash: TORRENT_HASH,
  name: 'Movie',
  totalSize: 2048,
  magnet: `magnet:?xt=urn:btih:${TORRENT_HASH}&dn=Movie&tr=${encodeURIComponent(
    'udp://tracker.example:80',
  )}`,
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
    chat.listThreads.mockReset()
    chat.mute.mockReset()
    chat.setPresence.mockReset()
    chat.prepareProof.mockReset()
    chat.sendProof.mockReset()
    chat.events = null
    chat.listMessages.mockResolvedValue([])
    chat.listThreads.mockResolvedValue([])
    wallet.defaultAddress = null
    node.addTorrent.mockReset()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
    fireEvent.click(await screen.findByTestId('chat-enable'))
    expect(await screen.findByTestId('chat-qr-value')).toHaveTextContent('vtrchat1:')
  })

  it('imports a contact and lists it', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue(profile)
    chat.importContact.mockResolvedValue({ ...profile, contacts: [contact] })
    renderChatPage()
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
    renderChatPage()
    expect(await screen.findByTestId('chat-orphaned')).toHaveTextContent('chat data exists')
    expect(screen.queryByTestId('chat-enable')).not.toBeInTheDocument()
  })

  it('requires the replace checkbox for a changed key', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue(profile)
    chat.importContact
      .mockRejectedValueOnce('identity changed: saved contact has a different chat key')
      .mockResolvedValueOnce({ ...profile, contacts: [contact] })
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
    expect(await screen.findByText('profile unavailable')).toBeInTheDocument()
    fireEvent.click(screen.getByTestId('chat-retry'))
    expect(await screen.findByTestId('chat-qr-value')).toHaveTextContent('vtrchat1:')
  })

  it('recovers after the initial status request fails', async () => {
    chat.status
      .mockRejectedValueOnce('status unavailable')
      .mockResolvedValueOnce(enabledStatus)
    chat.profile.mockResolvedValue(profile)
    renderChatPage()
    expect(await screen.findByText('status unavailable')).toBeInTheDocument()
    fireEvent.click(screen.getByTestId('chat-retry'))
    expect(await screen.findByTestId('chat-qr-value')).toHaveTextContent('vtrchat1:')
  })

  it('disables chat and hides the QR', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue(profile)
    chat.disable.mockResolvedValue(undefined)
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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

  it('keeps message history in the keyboard tab order', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [acceptedContact()] })
    chat.listMessages.mockResolvedValue([makeMessage({ body: 'Earlier message' })])
    renderChatPage()

    const history = await screen.findByRole('region', { name: 'Message history' })
    await waitFor(() => expect(history).toHaveTextContent('Earlier message'))
    expect(history.tabIndex).toBe(0)
    history.focus()
    expect(history).toHaveFocus()
  })

  it('keeps chat fields named when their placeholders disappear', async () => {
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [acceptedContact()] })
    renderChatPage()

    for (const name of ['Contact code', 'Local name (optional)', 'Your VTR address', 'Message']) {
      const field = await screen.findByRole('textbox', { name })
      fireEvent.change(field, { target: { value: 'draft' } })
      expect(field).toHaveValue('draft')
      expect(field).toHaveAccessibleName(name)
    }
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
    const { container } = renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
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
    renderChatPage()
    const input = await screen.findByTestId('chat-message-input')
    fireEvent.change(input, { target: { value: 'draft for Alice' } })
    fireEvent.click(screen.getByTestId(`chat-remove-${first.signingKey}`))
    await waitFor(() =>
      expect(screen.queryByTestId(`chat-remove-${first.signingKey}`)).not.toBeInTheDocument(),
    )
    expect(screen.getByTestId(`chat-remove-${second.signingKey}`)).toBeInTheDocument()
    expect(screen.getByTestId('chat-message-input')).toHaveValue('')
  })

  it('navigation thread preselects thread but requires explicit contact', async () => {
    const first = acceptedContact({ alias: 'Alice' })
    const second = acceptedContact({
      signingKey: 'ef'.repeat(33),
      alias: 'Cara',
      requestId: '21'.repeat(16),
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [first, second] })
    renderChatPage({ thread: torrentThread })

    await screen.findByTestId(`chat-select-${first.signingKey}`)
    expect(screen.queryByTestId('chat-send-form')).not.toBeInTheDocument()
    expect(screen.getByText('Select a contact to view the conversation.')).toBeInTheDocument()
    expect(chat.listMessages).not.toHaveBeenCalled()

    fireEvent.click(screen.getByTestId(`chat-select-${first.signingKey}`))
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(first.signingKey, 50, null, {
        scope: 'thread',
        thread: torrentThread,
      }),
    )
    const chip = await screen.findByTestId(`chat-thread-torrent:${TORRENT_HASH}`)
    expect(chip).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByTestId('chat-thread-main')).toHaveAttribute('aria-pressed', 'false')
    expect(screen.getByTestId('chat-send-form')).toBeInTheDocument()
  })

  it('pending_thread_stays_available_after_main_and_filtering', async () => {
    const accepted = acceptedContact()
    const threadMessage = makeMessage({
      messageId: '31'.repeat(16),
      body: 'thread history',
      thread: torrentThread,
    })
    const mainMessage = makeMessage({
      messageId: '32'.repeat(16),
      body: 'main history',
    })
    let resolveMain: ((items: ChatMessage[]) => void) | null = null
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockImplementation(
      async (
        _signingKey: string,
        _limit: number | null,
        _before: number | null,
        filter?: { scope: string },
      ): Promise<ChatMessage[]> => {
        if (filter?.scope === 'thread') return [threadMessage]
        return new Promise<ChatMessage[]>(resolve => {
          resolveMain = resolve
        })
      },
    )
    renderChatPage({ thread: torrentThread })

    await screen.findByTestId(`chat-select-${accepted.signingKey}`)
    fireEvent.click(screen.getByTestId(`chat-select-${accepted.signingKey}`))
    expect(
      await screen.findByTestId(`chat-message-body-${threadMessage.messageId}`),
    ).toHaveTextContent('thread history')
    const pendingChip = await screen.findByTestId(`chat-thread-torrent:${TORRENT_HASH}`)
    expect(pendingChip).toHaveAttribute('aria-pressed', 'true')

    fireEvent.click(screen.getByTestId('chat-thread-main'))
    expect(screen.getByTestId('chat-thread-main')).toHaveAttribute('aria-pressed', 'true')
    expect(pendingChip).toBeInTheDocument()
    await waitFor(() =>
      expect(
        screen.queryByTestId(`chat-message-body-${threadMessage.messageId}`),
      ).not.toBeInTheDocument(),
    )
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(accepted.signingKey, 50, null, {
        scope: 'main',
      }),
    )
    expect(resolveMain).not.toBeNull()
    const finishMain = resolveMain as ((items: ChatMessage[]) => void) | null
    await act(async () => {
      finishMain?.([mainMessage])
    })
    expect(
      await screen.findByTestId(`chat-message-body-${mainMessage.messageId}`),
    ).toHaveTextContent('main history')

    chat.listMessages.mockClear()
    fireEvent.click(pendingChip)
    expect(pendingChip).toHaveAttribute('aria-pressed', 'true')
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(accepted.signingKey, 50, null, {
        scope: 'thread',
        thread: torrentThread,
      }),
    )
    expect(
      await screen.findByTestId(`chat-message-body-${threadMessage.messageId}`),
    ).toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-message-body-${mainMessage.messageId}`),
    ).not.toBeInTheDocument()
  })

  it('stored_thread_chips_merge_pending_and_use_summaries', async () => {
    const accepted = acceptedContact()
    const storedTorrent: ChatThreadRef = {
      kind: 'torrent',
      infoHash: TORRENT_HASH,
      name: 'Stored Movie',
    }
    const pendingTorrent: ChatThreadRef = {
      kind: 'torrent',
      infoHash: TORRENT_HASH,
      name: 'Pending Movie',
    }
    const tradeThread: ChatThreadRef = {
      kind: 'trade',
      reference: 'order-7',
      label: 'VTR/BTC',
    }
    const summaries: ChatThreadSummary[] = [
      { thread: storedTorrent, lastMessageAt: 200 },
      { thread: tradeThread, lastMessageAt: 100 },
    ]
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listThreads.mockResolvedValue(summaries)
    renderChatPage({ thread: pendingTorrent })

    await screen.findByTestId(`chat-select-${accepted.signingKey}`)
    fireEvent.click(screen.getByTestId(`chat-select-${accepted.signingKey}`))
    const torrentChip = await screen.findByTestId(`chat-thread-torrent:${TORRENT_HASH}`)
    expect(screen.getAllByTestId(`chat-thread-torrent:${TORRENT_HASH}`)).toHaveLength(1)
    expect(torrentChip).toHaveTextContent('Stored Movie')
    expect(torrentChip).toHaveTextContent('Torrent')
    expect(torrentChip).not.toHaveTextContent('Pending Movie')
    const tradeChip = await screen.findByTestId('chat-thread-trade:order-7')
    expect(tradeChip).toHaveTextContent('VTR/BTC')
    expect(tradeChip).toHaveTextContent('Trade')

    fireEvent.click(tradeChip)
    expect(tradeChip).toHaveAttribute('aria-pressed', 'true')
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(accepted.signingKey, 50, null, {
        scope: 'thread',
        thread: tradeThread,
      }),
    )
  })

  it('threaded_send_uses_structured_options_and_refreshes_threads', async () => {
    const accepted = acceptedContact()
    const sentThreaded = makeMessage({
      messageId: '33'.repeat(16),
      direction: 'outgoing',
      body: 'threaded text',
      state: 'pending',
      thread: torrentThread,
    })
    const sentMain = makeMessage({
      messageId: '34'.repeat(16),
      direction: 'outgoing',
      body: 'main text',
      state: 'pending',
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([])
    chat.listThreads.mockResolvedValue([])
    chat.send.mockResolvedValue(sentThreaded)
    renderChatPage({ thread: torrentThread })

    await screen.findByTestId(`chat-select-${accepted.signingKey}`)
    fireEvent.click(screen.getByTestId(`chat-select-${accepted.signingKey}`))
    const input = await screen.findByTestId('chat-message-input')
    await waitFor(() => expect(chat.listThreads).toHaveBeenCalledWith(accepted.signingKey))
    chat.listThreads.mockClear()

    fireEvent.change(input, { target: { value: 'threaded text' } })
    fireEvent.click(screen.getByTestId('chat-send'))
    await waitFor(() =>
      expect(chat.send).toHaveBeenCalledWith(accepted.signingKey, 'threaded text', {
        thread: torrentThread,
      }),
    )
    await waitFor(() => expect(chat.listThreads).toHaveBeenCalledWith(accepted.signingKey))
    expect(
      await screen.findByTestId(`chat-message-body-${sentThreaded.messageId}`),
    ).toHaveTextContent('threaded text')

    fireEvent.click(screen.getByTestId('chat-thread-main'))
    chat.send.mockClear()
    chat.send.mockResolvedValue(sentMain)
    fireEvent.change(screen.getByTestId('chat-message-input'), {
      target: { value: 'main text' },
    })
    fireEvent.click(screen.getByTestId('chat-send'))
    await waitFor(() =>
      expect(chat.send).toHaveBeenCalledWith(accepted.signingKey, 'main text'),
    )
    expect(chat.send.mock.calls[0]).toHaveLength(2)
  })

  it('clears_thread_chips_and_pending_thread_on_access_loss', async () => {
    const accepted = acceptedContact()
    const tradeThread: ChatThreadRef = {
      kind: 'trade',
      reference: 'order-9',
      label: 'VTR/USDT',
    }
    const message = makeMessage({
      messageId: '35'.repeat(16),
      body: 'thread message',
      thread: torrentThread,
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([message])
    chat.listThreads.mockResolvedValue([{ thread: tradeThread, lastMessageAt: 50 }])
    chat.disable.mockResolvedValue(undefined)
    chat.enable.mockResolvedValue({ ...profile, contacts: [accepted] })
    renderChatPage({ thread: torrentThread })

    await screen.findByTestId(`chat-select-${accepted.signingKey}`)
    fireEvent.click(screen.getByTestId(`chat-select-${accepted.signingKey}`))
    const pendingChip = await screen.findByTestId(`chat-thread-torrent:${TORRENT_HASH}`)
    expect(pendingChip).toHaveAttribute('aria-pressed', 'true')
    expect(await screen.findByTestId('chat-thread-trade:order-9')).toBeInTheDocument()
    expect(
      await screen.findByTestId(`chat-message-body-${message.messageId}`),
    ).toBeInTheDocument()

    fireEvent.click(screen.getByTestId('chat-disable'))
    expect(await screen.findByTestId('chat-enable')).toBeInTheDocument()
    expect(screen.queryByTestId('chat-thread-bar')).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-thread-torrent:${TORRENT_HASH}`),
    ).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-thread-trade:order-9')).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-message-body-${message.messageId}`),
    ).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-send-form')).not.toBeInTheDocument()

    fireEvent.click(screen.getByTestId('chat-enable'))
    await screen.findByTestId(`chat-select-${accepted.signingKey}`)
    fireEvent.click(screen.getByTestId(`chat-select-${accepted.signingKey}`))
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(accepted.signingKey, 50, null, {
        scope: 'main',
      }),
    )
    expect(await screen.findByTestId('chat-thread-main')).toHaveAttribute(
      'aria-pressed',
      'true',
    )
    expect(
      screen.queryByTestId(`chat-thread-torrent:${TORRENT_HASH}`),
    ).not.toBeInTheDocument()
  })

  it('navigation_magnet_draft_preview_removal_and_empty_text_send', async () => {
    const accepted = acceptedContact()
    const sent = makeMessage({
      messageId: '36'.repeat(16),
      direction: 'outgoing',
      body: '',
      state: 'pending',
      thread: torrentThread,
      magnet: MAGNET_DRAFT,
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([])
    chat.listThreads.mockResolvedValue([])
    chat.send.mockResolvedValue(sent)
    const { container } = renderChatPage({ thread: torrentThread, magnetDraft: MAGNET_DRAFT })

    const preview = await screen.findByTestId('chat-magnet-draft')
    expect(preview).toHaveTextContent('Movie')
    expect(preview).toHaveTextContent(/claimed/i)
    expect(preview).toHaveTextContent('2.0 KiB')
    expect(preview).toHaveTextContent(`${TORRENT_HASH.slice(0, 8)}…${TORRENT_HASH.slice(-8)}`)
    expect(container.textContent).not.toContain('magnet:?')
    expect(container.querySelector('a[href^="magnet:"]')).toBeNull()

    fireEvent.click(await screen.findByTestId(`chat-select-${accepted.signingKey}`))
    const input = await screen.findByTestId('chat-message-input')
    expect(input).toHaveValue('')
    expect(screen.getByTestId('chat-send')).toBeEnabled()

    fireEvent.click(screen.getByTestId('chat-send'))
    await waitFor(() =>
      expect(chat.send).toHaveBeenCalledWith(accepted.signingKey, '', {
        thread: torrentThread,
        magnet: MAGNET_DRAFT,
      }),
    )
    await waitFor(() =>
      expect(screen.queryByTestId('chat-magnet-draft')).not.toBeInTheDocument(),
    )
    await waitFor(() => expect(screen.getByTestId('chat-send')).toBeDisabled())

    cleanup()
    chat.send.mockClear()
    renderChatPage({ thread: torrentThread, magnetDraft: MAGNET_DRAFT })
    await screen.findByTestId('chat-magnet-draft')
    fireEvent.click(await screen.findByTestId(`chat-select-${accepted.signingKey}`))
    expect(await screen.findByTestId('chat-send')).toBeEnabled()
    fireEvent.click(screen.getByTestId('chat-magnet-draft-remove'))
    expect(screen.queryByTestId('chat-magnet-draft')).not.toBeInTheDocument()
    expect(screen.getByTestId('chat-send')).toBeDisabled()
    expect(chat.send).not.toHaveBeenCalled()
  })

  it('received_magnet_card_renders_and_download_uses_wallet', async () => {
    const accepted = acceptedContact()
    const incoming = makeMessage({
      messageId: '37'.repeat(16),
      direction: 'incoming',
      body: '',
      magnet: MAGNET_DRAFT,
    })
    wallet.defaultAddress = 'Vdefaultwallet'
    node.addTorrent.mockRejectedValueOnce(new Error('requires holding at least 100 VTR'))
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([incoming])
    chat.listThreads.mockResolvedValue([])
    const { container } = renderChatPage({ thread: torrentThread })

    fireEvent.click(await screen.findByTestId(`chat-select-${accepted.signingKey}`))
    const card = await screen.findByTestId(`chat-magnet-card-${incoming.messageId}`)
    expect(card).toHaveTextContent('Movie')
    expect(card).toHaveTextContent(/claimed/i)
    expect(
      screen.queryByTestId(`chat-message-body-${incoming.messageId}`),
    ).not.toBeInTheDocument()
    expect(container.textContent).not.toContain('magnet:?')
    expect(node.addTorrent).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole('button', { name: /download/i }))
    await waitFor(() =>
      expect(node.addTorrent).toHaveBeenCalledWith(
        MAGNET_DRAFT.magnet,
        'magnet',
        'Vdefaultwallet',
      ),
    )
    expect(node.addTorrent).toHaveBeenCalledTimes(1)
    expect(await screen.findByText('requires holding at least 100 VTR')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /download/i })).toBeEnabled()
  })

  it('clears_magnet_draft_and_thread_state_on_access_loss', async () => {
    const accepted = acceptedContact()
    const tradeThread: ChatThreadRef = {
      kind: 'trade',
      reference: 'order-9',
      label: 'VTR/USDT',
    }
    const message = makeMessage({
      messageId: '38'.repeat(16),
      body: '',
      thread: torrentThread,
      magnet: MAGNET_DRAFT,
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([message])
    chat.listThreads.mockResolvedValue([{ thread: tradeThread, lastMessageAt: 50 }])
    chat.disable.mockResolvedValue(undefined)
    chat.enable.mockResolvedValue({ ...profile, contacts: [accepted] })
    renderChatPage({ thread: torrentThread, magnetDraft: MAGNET_DRAFT })

    await screen.findByTestId('chat-magnet-draft')
    fireEvent.click(await screen.findByTestId(`chat-select-${accepted.signingKey}`))
    expect(await screen.findByTestId(`chat-magnet-card-${message.messageId}`)).toBeInTheDocument()
    expect(await screen.findByTestId('chat-thread-trade:order-9')).toBeInTheDocument()

    fireEvent.click(screen.getByTestId('chat-disable'))
    expect(await screen.findByTestId('chat-enable')).toBeInTheDocument()
    expect(screen.queryByTestId('chat-magnet-draft')).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-thread-bar')).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-thread-torrent:${TORRENT_HASH}`),
    ).not.toBeInTheDocument()
    expect(screen.queryByTestId(`chat-thread-trade:order-9`)).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-magnet-card-${message.messageId}`),
    ).not.toBeInTheDocument()

    chat.listMessages.mockResolvedValue([])
    chat.listThreads.mockResolvedValue([])
    fireEvent.click(screen.getByTestId('chat-enable'))
    await screen.findByTestId(`chat-select-${accepted.signingKey}`)
    fireEvent.click(screen.getByTestId(`chat-select-${accepted.signingKey}`))
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(accepted.signingKey, 50, null, {
        scope: 'main',
      }),
    )
    expect(screen.queryByTestId('chat-magnet-draft')).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-thread-torrent:${TORRENT_HASH}`),
    ).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-magnet-card-${message.messageId}`),
    ).not.toBeInTheDocument()
  })

  it('resets_selected_stored_thread_when_switching_contacts', async () => {
    const first = acceptedContact({ alias: 'Alice', requestId: '61'.repeat(16) })
    const second = acceptedContact({
      signingKey: 'ef'.repeat(33),
      alias: 'Cara',
      requestId: '62'.repeat(16),
    })
    const storedThread: ChatThreadRef = {
      kind: 'torrent',
      infoHash: TORRENT_HASH,
      name: 'Alice Movie',
    }
    const sent = makeMessage({
      messageId: '63'.repeat(16),
      contactSigningKey: second.signingKey,
      direction: 'outgoing',
      body: 'to cara',
      state: 'pending',
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [first, second] })
    chat.listThreads.mockResolvedValue([{ thread: storedThread, lastMessageAt: 100 }])
    chat.listMessages.mockResolvedValue([])
    chat.send.mockResolvedValue(sent)
    renderChatPage()

    const chip = await screen.findByTestId(`chat-thread-torrent:${TORRENT_HASH}`)
    fireEvent.click(chip)
    expect(chip).toHaveAttribute('aria-pressed', 'true')
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(first.signingKey, 50, null, {
        scope: 'thread',
        thread: storedThread,
      }),
    )
    chat.listMessages.mockClear()

    fireEvent.click(screen.getByTestId(`chat-select-${second.signingKey}`))
    expect(await screen.findByTestId('chat-thread-main')).toHaveAttribute('aria-pressed', 'true')
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(second.signingKey, 50, null, {
        scope: 'main',
      }),
    )
    expect(chat.listMessages).not.toHaveBeenCalledWith(second.signingKey, 50, null, {
      scope: 'thread',
      thread: storedThread,
    })
    const secondChip = await screen.findByTestId(`chat-thread-torrent:${TORRENT_HASH}`)
    expect(secondChip).toHaveAttribute('aria-pressed', 'false')

    fireEvent.change(screen.getByTestId('chat-message-input'), {
      target: { value: 'to cara' },
    })
    fireEvent.click(screen.getByTestId('chat-send'))
    await waitFor(() =>
      expect(chat.send).toHaveBeenCalledWith(second.signingKey, 'to cara'),
    )
    expect(chat.send.mock.calls[0]).toHaveLength(2)
  })

  it('resets_selected_stored_thread_when_selected_contact_is_removed', async () => {
    const first = acceptedContact({ alias: 'Alice', requestId: '64'.repeat(16) })
    const second = acceptedContact({
      signingKey: 'ef'.repeat(33),
      alias: 'Cara',
      requestId: '65'.repeat(16),
    })
    const storedThread: ChatThreadRef = {
      kind: 'trade',
      reference: 'order-77',
      label: 'VTR/BTC',
    }
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [first, second] })
    chat.listThreads.mockResolvedValue([{ thread: storedThread, lastMessageAt: 100 }])
    chat.listMessages.mockResolvedValue([])
    chat.removeContact.mockResolvedValue({ ...profile, contacts: [second] })
    renderChatPage()

    const chip = await screen.findByTestId('chat-thread-trade:order-77')
    fireEvent.click(chip)
    expect(chip).toHaveAttribute('aria-pressed', 'true')
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(first.signingKey, 50, null, {
        scope: 'thread',
        thread: storedThread,
      }),
    )
    chat.listMessages.mockClear()

    fireEvent.click(screen.getByTestId(`chat-remove-${first.signingKey}`))
    await waitFor(() =>
      expect(screen.queryByTestId(`chat-remove-${first.signingKey}`)).not.toBeInTheDocument(),
    )
    expect(await screen.findByTestId('chat-thread-main')).toHaveAttribute('aria-pressed', 'true')
    await waitFor(() =>
      expect(chat.listMessages).toHaveBeenCalledWith(second.signingKey, 50, null, {
        scope: 'main',
      }),
    )
    expect(chat.listMessages).not.toHaveBeenCalledWith(second.signingKey, 50, null, {
      scope: 'thread',
      thread: storedThread,
    })
  })

  it('clears_navigation_history_state_after_mount_while_keeping_pending_ui_state', async () => {
    const accepted = acceptedContact()
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    renderChatPageWithProbe({ thread: torrentThread, magnetDraft: MAGNET_DRAFT })

    expect(await screen.findByTestId('chat-magnet-draft')).toBeInTheDocument()
    await waitFor(() =>
      expect(screen.getByTestId('location-state')).toHaveTextContent('none'),
    )

    fireEvent.click(await screen.findByTestId(`chat-select-${accepted.signingKey}`))
    const pendingChip = await screen.findByTestId(`chat-thread-torrent:${TORRENT_HASH}`)
    expect(pendingChip).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByTestId('chat-magnet-draft')).toBeInTheDocument()
    expect(screen.getByTestId('location-state')).toHaveTextContent('none')

    fireEvent.click(screen.getByTestId('chat-magnet-draft-remove'))
    expect(screen.queryByTestId('chat-magnet-draft')).not.toBeInTheDocument()
    expect(pendingChip).toBeInTheDocument()
    expect(screen.getByTestId('location-state')).toHaveTextContent('none')
  })

  it('does_not_block_send_completion_on_thread_refresh', async () => {
    const accepted = acceptedContact()
    const sent = makeMessage({
      messageId: '66'.repeat(16),
      direction: 'outgoing',
      body: 'quick send',
      state: 'pending',
    })
    let resolveRefresh: ((items: ChatThreadSummary[]) => void) | null = null
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([])
    chat.listThreads.mockResolvedValue([])
    chat.send.mockResolvedValue(sent)
    renderChatPage()

    const input = await screen.findByTestId('chat-message-input')
    await waitFor(() => expect(chat.listThreads).toHaveBeenCalled())
    chat.listThreads.mockClear()
    chat.listThreads.mockImplementation(() => {
      if (!resolveRefresh) {
        return new Promise<ChatThreadSummary[]>(resolve => {
          resolveRefresh = resolve
        })
      }
      return Promise.resolve([])
    })

    fireEvent.change(input, { target: { value: 'quick send' } })
    fireEvent.click(screen.getByTestId('chat-send'))
    await waitFor(() =>
      expect(chat.send).toHaveBeenCalledWith(accepted.signingKey, 'quick send'),
    )
    await waitFor(() => expect(chat.listThreads).toHaveBeenCalledWith(accepted.signingKey))
    await waitFor(() => expect(screen.getByTestId('chat-message-input')).toBeEnabled())

    await act(async () => {
      resolveRefresh?.([{ thread: torrentThread, lastMessageAt: 200 }])
    })
    expect(
      await screen.findByTestId(`chat-thread-torrent:${TORRENT_HASH}`),
    ).toBeInTheDocument()
  })

  it('clears_pending_thread_chips_and_draft_when_status_becomes_ineligible', async () => {
    const accepted = acceptedContact()
    const tradeThread: ChatThreadRef = {
      kind: 'trade',
      reference: 'order-9',
      label: 'VTR/USDT',
    }
    const message = makeMessage({
      messageId: '67'.repeat(16),
      body: '',
      thread: torrentThread,
      magnet: MAGNET_DRAFT,
    })
    chat.status.mockResolvedValueOnce(enabledStatus).mockResolvedValue({
      state: 'ineligible',
      message: 'Using chat requires holding at least 100.00 VTR',
      requiredSats: 10_000_000_000,
      balanceSats: 0,
      restoreRequired: false,
    })
    chat.profile.mockResolvedValue({ ...profile, contacts: [accepted] })
    chat.listMessages.mockResolvedValue([message])
    chat.listThreads.mockResolvedValue([{ thread: tradeThread, lastMessageAt: 50 }])
    vi.useFakeTimers({ shouldAdvanceTime: true })
    renderChatPage({ thread: torrentThread, magnetDraft: MAGNET_DRAFT })

    expect(await screen.findByTestId('chat-magnet-draft')).toBeInTheDocument()
    fireEvent.click(await screen.findByTestId(`chat-select-${accepted.signingKey}`))
    expect(await screen.findByTestId(`chat-magnet-card-${message.messageId}`)).toBeInTheDocument()
    const tradeChip = await screen.findByTestId('chat-thread-trade:order-9')
    fireEvent.click(tradeChip)
    expect(tradeChip).toHaveAttribute('aria-pressed', 'true')

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000)
    })

    expect(await screen.findByTestId('chat-notice')).toHaveTextContent('100.00 VTR')
    expect(screen.queryByTestId('chat-magnet-draft')).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-thread-bar')).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-thread-torrent:${TORRENT_HASH}`),
    ).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-thread-trade:order-9')).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-magnet-card-${message.messageId}`),
    ).not.toBeInTheDocument()
  })

  it('clears_pending_thread_chips_and_draft_when_profile_poll_fails', async () => {
    const accepted = acceptedContact()
    const tradeThread: ChatThreadRef = {
      kind: 'trade',
      reference: 'order-10',
      label: 'VTR/USDT',
    }
    const message = makeMessage({
      messageId: '68'.repeat(16),
      body: '',
      thread: torrentThread,
      magnet: MAGNET_DRAFT,
    })
    chat.status.mockResolvedValue(enabledStatus)
    chat.profile
      .mockResolvedValueOnce({ ...profile, contacts: [accepted] })
      .mockRejectedValue('profile unavailable')
    chat.listMessages.mockResolvedValue([message])
    chat.listThreads.mockResolvedValue([{ thread: tradeThread, lastMessageAt: 50 }])
    vi.useFakeTimers({ shouldAdvanceTime: true })
    renderChatPage({ thread: torrentThread, magnetDraft: MAGNET_DRAFT })

    expect(await screen.findByTestId('chat-magnet-draft')).toBeInTheDocument()
    fireEvent.click(await screen.findByTestId(`chat-select-${accepted.signingKey}`))
    expect(await screen.findByTestId(`chat-magnet-card-${message.messageId}`)).toBeInTheDocument()
    const tradeChip = await screen.findByTestId('chat-thread-trade:order-10')
    fireEvent.click(tradeChip)
    expect(tradeChip).toHaveAttribute('aria-pressed', 'true')

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000)
    })

    expect(await screen.findByTestId('chat-error')).toHaveTextContent('profile unavailable')
    expect(screen.queryByTestId('chat-magnet-draft')).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-thread-bar')).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-thread-torrent:${TORRENT_HASH}`),
    ).not.toBeInTheDocument()
    expect(screen.queryByTestId('chat-thread-trade:order-10')).not.toBeInTheDocument()
    expect(
      screen.queryByTestId(`chat-magnet-card-${message.messageId}`),
    ).not.toBeInTheDocument()
  })
})
