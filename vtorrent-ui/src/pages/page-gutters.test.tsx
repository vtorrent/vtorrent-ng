// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, render } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, describe, expect, it, vi } from 'vitest'
import EarningsPage from './EarningsPage'
import GovernancePage from './GovernancePage'
import NotificationsPage from './NotificationsPage'
import ChatPage from './ChatPage'

vi.mock('../hooks/useWallet', () => ({
  useWallet: () => ({
    keys: [],
    defaultAddress: null,
    totalBalance: 0,
    legacyImportCount: 0,
    has2FA: false,
    generateAddress: vi.fn(),
    quoteVtr: vi.fn(),
    sendVtr: vi.fn(),
  }),
  formatVTR: (satoshis: number) => `${satoshis / 100_000_000} VTR`,
}))

vi.mock('../hooks/useNotifications', () => ({
  useNotifications: () => ({
    notifications: [],
    unread: 0,
    markAllRead: vi.fn(),
    markRead: vi.fn(),
    refresh: vi.fn(),
  }),
}))

vi.mock('../hooks/useNode', () => ({
  useNodeInfo: () => ({ data: null, loading: false, error: null, refresh: vi.fn() }),
  useTransactions: () => ({ data: [], loading: false, error: null, refresh: vi.fn() }),
  useActivity: () => ({ data: [], loading: false, error: null, refresh: vi.fn() }),
  useStakingStatus: () => ({ data: null, loading: false, error: null, refresh: vi.fn() }),
  fetchGovernanceParams: vi.fn().mockResolvedValue(null),
  fetchGovernanceProposals: vi.fn().mockResolvedValue([]),
  submitGovernanceProposal: vi.fn(),
  castGovernanceVote: vi.fn(),
  fetchEarnings: vi.fn().mockResolvedValue(null),
  fetchNotifications: vi.fn().mockResolvedValue([]),
  markNotificationsRead: vi.fn(),
  createPaymentRequest: vi.fn(),
  parsePaymentUri: vi.fn().mockResolvedValue(null),
  listPaymentRequests: vi.fn().mockResolvedValue([]),
  getWalletUtxos: vi.fn().mockResolvedValue([]),
  getWalletStatement: vi.fn().mockResolvedValue(null),
  exportWalletStatement: vi.fn().mockResolvedValue(''),
}))

vi.mock('../hooks/useChat', () => ({
  fetchChatStatus: vi.fn().mockResolvedValue({
    state: 'disabled',
    message: 'Chat is not enabled.',
    requiredSats: 0,
    balanceSats: 0,
    restoreRequired: false,
  }),
  fetchChatProfile: vi.fn(),
  enableChat: vi.fn(),
  disableChat: vi.fn(),
  rotateChatInvitation: vi.fn(),
  importChatContact: vi.fn(),
  removeChatContact: vi.fn(),
  blockChatIdentity: vi.fn(),
  unblockChatIdentity: vi.fn(),
  requestChatContact: vi.fn(),
  acceptChatRequest: vi.fn(),
  declineChatRequest: vi.fn(),
  sendChatMessage: vi.fn(),
  listChatMessages: vi.fn().mockResolvedValue([]),
  listChatThreads: vi.fn().mockResolvedValue([]),
  muteChatContact: vi.fn(),
  setChatPresenceEnabled: vi.fn(),
  prepareChatAddressProof: vi.fn(),
  sendChatAddressProof: vi.fn(),
  useChatEvents: vi.fn(),
}))

/**
 * Every page renders inside <main>, which has no padding of its own: each page
 * supplies its own gutter. A page that forgets it renders flush against the
 * sidebar, which is what Governance, Earnings and Notifications did.
 */
describe('page gutters', () => {
  afterEach(cleanup)

  const pages: Array<[string, React.ComponentType]> = [
    ['Governance', GovernancePage],
    ['Earnings', EarningsPage],
    ['Notifications', NotificationsPage],
    ['Chat', ChatPage],
  ]

  for (const [name, Page] of pages) {
    it(`${name} supplies the page gutter`, () => {
      const { container } = render(
        <MemoryRouter>
          <Page />
        </MemoryRouter>
      )
      const root = container.firstElementChild as HTMLElement
      expect(root).not.toBeNull()
      // p-6 / px-6 / p-8 / px-8 all produce a non-zero horizontal padding.
      const padding = Number.parseFloat(getComputedStyle(root).paddingLeft || '0')
      const classes = root.className
      expect(
        classes.includes('p-6') || classes.includes('px-6') ||
        classes.includes('p-8') || classes.includes('px-8'),
        `${name} root classes are "${classes}" — no horizontal gutter`
      ).toBe(true)
      expect(padding).toBeGreaterThanOrEqual(0)
    })
  }
})
