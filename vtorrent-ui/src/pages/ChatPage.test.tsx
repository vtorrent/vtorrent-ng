// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import ChatPage from './ChatPage'
import type { ChatContact, ChatProfile } from '../hooks/useChat'

const chat = vi.hoisted(() => ({
  status: vi.fn(),
  profile: vi.fn(),
  enable: vi.fn(),
  disable: vi.fn(),
  rotate: vi.fn(),
  importContact: vi.fn(),
  removeContact: vi.fn(),
  block: vi.fn(),
  unblock: vi.fn(),
}))

vi.mock('../hooks/useChat', () => ({
  fetchChatStatus: chat.status,
  fetchChatProfile: chat.profile,
  enableChat: chat.enable,
  disableChat: chat.disable,
  rotateChatInvitation: chat.rotate,
  importChatContact: chat.importContact,
  removeChatContact: chat.removeContact,
  blockChatIdentity: chat.block,
  unblockChatIdentity: chat.unblock,
}))

const contact: ChatContact = {
  signingKey: 'cc'.repeat(33),
  noiseKey: 'dd'.repeat(32),
  overlayNodeId: null,
  endpoint: null,
  alias: 'Bob',
  invitationDigest: 'ee'.repeat(32),
  addedAt: 1,
}

const profile: ChatProfile = {
  network: 'vtorrent-testnet',
  signingKey: 'aa'.repeat(33),
  noiseKey: 'bb'.repeat(32),
  fingerprint: '1111-2222-3333-4444-5555-6666-7777-8888',
  enabled: true,
  qr: 'vtrchat1:abc',
  qrExpiresAt: 2_000_000_000,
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
    chat.removeContact.mockReset()
    chat.block.mockReset()
    chat.unblock.mockReset()
  })

  afterEach(cleanup)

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
})
