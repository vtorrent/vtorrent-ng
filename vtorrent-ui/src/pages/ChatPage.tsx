import { useCallback, useEffect, useRef, useState } from 'react'
import { useLocation, useNavigate } from 'react-router-dom'
import { QRCodeSVG } from 'qrcode.react'
import { Ban, Copy, RefreshCw, Send, Trash2, Volume2, VolumeX } from 'lucide-react'
import { describeError } from '../api'
import ChatMagnetCard, { ClaimedMagnetMetadata } from '../components/ChatMagnetCard'
import {
  acceptChatRequest,
  blockChatIdentity,
  confirmChatContactEndpoint,
  declineChatRequest,
  disableChat,
  enableChat,
  fetchChatProfile,
  fetchChatStatus,
  importChatContact,
  listChatMessages,
  listChatThreads,
  muteChatContact,
  prepareChatAddressProof,
  removeChatContact,
  requestChatContact,
  rotateChatInvitation,
  sendChatAddressProof,
  sendChatMessage,
  setChatPresenceEnabled,
  unblockChatIdentity,
  useChatEvents,
  type AddressProofPreview,
  type ChatContact,
  type ChatMagnetCard as ChatMagnetCardType,
  type ChatMessage,
  type ChatMessageState,
  type ChatProfile,
  type ChatStatus,
  type ChatThreadFilter,
  type ChatThreadRef,
  type ChatThreadSummary,
} from '../hooks/useChat'
import { useWallet } from '../hooks/useWallet'
import { parseChatNavigation, shortThreadLabel, threadKey } from '../utils/chatThreads'

const DELIVERY_LABELS: Record<ChatMessageState, string> = {
  pending: 'Pending',
  delivered: 'Delivered',
  unconfirmed: 'Unconfirmed',
}

function shortKey(key: string): string {
  return key.length > 20 ? `${key.slice(0, 12)}...${key.slice(-8)}` : key
}

function formatExpiry(seconds: number | null): string {
  if (!seconds) return ''
  return new Date(seconds * 1000).toLocaleString()
}

function formatTimestamp(seconds: number): string {
  return new Date(seconds * 1000).toLocaleString()
}

function contactCanSend(contact: ChatContact): boolean {
  if (contact.outgoingRequest && contact.incomingRequest) {
    return contact.acceptedIncoming && contact.acceptedOutgoing
  }
  if (contact.outgoingRequest) return contact.acceptedOutgoing
  if (contact.incomingRequest) return contact.acceptedIncoming
  return false
}

function contactStatusLabel(contact: ChatContact): string {
  if (contactCanSend(contact)) return 'Accepted'
  if (contact.incomingRequest && !contact.acceptedIncoming) return 'Incoming request'
  if (contact.outgoingRequest && !contact.acceptedOutgoing) return 'Waiting for acceptance'
  return 'New contact'
}

const ONLINE_WINDOW_SECS = 90
const PROFILE_POLL_MS = 5_000
const STATUS_POLL_MS = 2_000

function isOnline(contact: ChatContact, nowSec: number): boolean {
  return contact.lastSeenAt !== null && Math.abs(nowSec - contact.lastSeenAt) <= ONLINE_WINDOW_SECS
}

function threadHasLabel(thread: ChatThreadRef): boolean {
  if (thread.kind === 'torrent') {
    return typeof thread.name === 'string' && thread.name.trim().length > 0
  }
  return typeof thread.label === 'string' && thread.label.trim().length > 0
}

interface ThreadChip {
  key: string
  thread: ChatThreadRef
}

function mergeThreadChips(
  stored: ChatThreadSummary[],
  pending: ChatThreadRef | null,
): ThreadChip[] {
  const byKey = new Map<string, ChatThreadRef>()
  const order: string[] = []
  const add = (thread: ChatThreadRef, prepend = false) => {
    const key = threadKey(thread)
    const existing = byKey.get(key)
    if (!existing) {
      byKey.set(key, thread)
      if (prepend) order.unshift(key)
      else order.push(key)
      return
    }
    if (!threadHasLabel(existing) && threadHasLabel(thread)) {
      byKey.set(key, thread)
    }
  }
  for (const summary of stored) add(summary.thread)
  if (pending) add(pending, true)
  return order.map(key => ({ key, thread: byKey.get(key) as ChatThreadRef }))
}

export default function ChatPage() {
  const location = useLocation()
  const navigate = useNavigate()
  const { defaultAddress } = useWallet()
  const [navigation] = useState(() => parseChatNavigation(location.state))
  const [status, setStatus] = useState<ChatStatus | null>(null)
  const [profile, setProfile] = useState<ChatProfile | null>(null)
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [profileError, setProfileError] = useState<string | null>(null)
  const [pollError, setPollError] = useState<string | null>(null)
  const [reloadNonce, setReloadNonce] = useState(0)
  const [notice, setNotice] = useState<string | null>(null)
  const [qr, setQr] = useState('')
  const [alias, setAlias] = useState('')
  const [replace, setReplace] = useState(false)
  const [selectedKey, setSelectedKey] = useState<string | null>(null)
  const [threadSelection, setThreadSelection] = useState<{
    signingKey: string | null
    thread: ChatThreadRef | null
  }>({
    signingKey: null,
    thread: navigation?.thread ?? null,
  })
  const [pendingThread, setPendingThread] = useState<ChatThreadRef | null>(
    navigation?.thread ?? null,
  )
  const [magnetDraft, setMagnetDraft] = useState<ChatMagnetCardType | null>(
    navigation?.magnetDraft ?? null,
  )
  const [threadsState, setThreadsState] = useState<{
    signingKey: string | null
    items: ChatThreadSummary[]
  }>({ signingKey: null, items: [] })
  const [draftState, setDraftState] = useState<{
    signingKey: string | null
    value: string
  }>({ signingKey: null, value: '' })
  const [messageState, setMessageState] = useState<{
    signingKey: string | null
    threadKey: string
    items: ChatMessage[]
  }>({ signingKey: null, threadKey: 'main', items: [] })
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000))
  const [unreadByContact, setUnreadByContact] = useState<Record<string, number>>({})
  const [unreadNotice, setUnreadNotice] = useState<{
    signingKey: string
    text: string
  } | null>(null)
  const [proofAddress, setProofAddress] = useState('')
  const [proofPreview, setProofPreview] = useState<{
    contactSigningKey: string
    address: string
    preview: AddressProofPreview
  } | null>(null)
  const profileRef = useRef<ChatProfile | null>(null)
  const statusFailedRef = useRef(false)
  const selectedKeyRef = useRef<string | null>(null)
  const pendingThreadRef = useRef<ChatThreadRef | null>(pendingThread)
  useEffect(() => {
    profileRef.current = profile
  }, [profile])
  useEffect(() => {
    selectedKeyRef.current = selectedKey
  }, [selectedKey])
  useEffect(() => {
    pendingThreadRef.current = pendingThread
  }, [pendingThread])
  useEffect(() => {
    if (location.state == null) return
    navigate(`${location.pathname}${location.search}${location.hash}`, {
      replace: true,
      state: null,
    })
  }, [location.hash, location.pathname, location.search, location.state, navigate])

  const clearChatContent = useCallback(() => {
    setProfile(null)
    setMessageState({ signingKey: null, threadKey: 'main', items: [] })
    setSelectedKey(null)
    setThreadSelection({ signingKey: null, thread: null })
    setPendingThread(null)
    setMagnetDraft(null)
    setThreadsState({ signingKey: null, items: [] })
    setDraftState({ signingKey: null, value: '' })
    setProofPreview(null)
    setUnreadByContact({})
    setUnreadNotice(null)
    setProfileError(null)
    setPollError(null)
  }, [])

  const chatEnabled = status?.state === 'enabled'

  useChatEvents(
    {
      onUnread: event => {
        const contact = profileRef.current?.contacts.find(
          item => item.signingKey === event.contactSigningKey,
        )
        if (!contact || contact.muted) return
        setUnreadByContact(current => ({
          ...current,
          [event.contactSigningKey]: (current[event.contactSigningKey] ?? 0) + event.count,
        }))
        setUnreadNotice({
          signingKey: event.contactSigningKey,
          text: `New message from ${contact.alias || shortKey(contact.signingKey)}`,
        })
      },
      onAddressProof: event => {
        setProfile(current =>
          current
            ? {
                ...current,
                contacts: current.contacts.map(contact =>
                  contact.signingKey === event.contactSigningKey
                    ? {
                        ...contact,
                        verifiedAddress: event.address,
                        verifiedAt: event.verifiedAt,
                      }
                    : contact,
                ),
              }
            : current,
        )
      },
    },
    chatEnabled,
  )

  useEffect(() => {
    let cancelled = false
    const refreshStatus = async () => {
      try {
        const next = await fetchChatStatus()
        if (cancelled) return
        if (statusFailedRef.current) {
          statusFailedRef.current = false
          setError(null)
        }
        setStatus(next)
        if (next.state !== 'enabled') {
          clearChatContent()
        }
      } catch (event) {
        if (cancelled) return
        statusFailedRef.current = true
        clearChatContent()
        setStatus(null)
        setError(describeError(event, 'Could not load chat'))
      } finally {
        if (!cancelled) setLoading(false)
      }
    }
    void refreshStatus()
    const interval = window.setInterval(() => {
      void refreshStatus()
    }, STATUS_POLL_MS)
    return () => {
      cancelled = true
      window.clearInterval(interval)
    }
  }, [clearChatContent, reloadNonce])

  const selectedContact =
    profile?.contacts.find(contact => contact.signingKey === selectedKey) ??
    (navigation ? null : profile?.contacts[0]) ??
    null
  const selectedSigningKey = selectedContact?.signingKey ?? null
  const selectedThread =
    threadSelection.signingKey === selectedSigningKey
      ? threadSelection.thread
      : pendingThread ?? null
  const chatReady = chatEnabled && profile !== null
  const activeThreadKey = selectedThread ? threadKey(selectedThread) : 'main'
  const messages =
    messageState.signingKey === selectedSigningKey &&
    messageState.threadKey === activeThreadKey
      ? messageState.items
      : []
  const draft = draftState.signingKey === selectedSigningKey ? draftState.value : ''
  const threads = threadsState.signingKey === selectedSigningKey ? threadsState.items : []
  const threadChips = mergeThreadChips(threads, pendingThread)
  const selectionRef = useRef({
    signingKey: selectedSigningKey,
    threadKey: activeThreadKey,
  })
  const clearDraft = () => setDraftState({ signingKey: null, value: '' })

  useEffect(() => {
    selectionRef.current = {
      signingKey: selectedSigningKey,
      threadKey: activeThreadKey,
    }
  }, [selectedSigningKey, activeThreadKey])

  useEffect(() => {
    if (!chatEnabled) return
    let cancelled = false
    let inFlight = false
    const refreshProfile = async () => {
      if (cancelled || inFlight) return
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return
      inFlight = true
      try {
        const next = await fetchChatProfile()
        if (!cancelled) {
          const nextSelectedKey =
            next.contacts.find(contact => contact.signingKey === selectedKeyRef.current)
              ?.signingKey ??
            (navigation ? null : next.contacts[0]?.signingKey ?? null)
          if (nextSelectedKey !== selectionRef.current.signingKey) {
            setThreadSelection({
              signingKey: nextSelectedKey,
              thread: pendingThreadRef.current ?? null,
            })
            setThreadsState({ signingKey: nextSelectedKey, items: [] })
          }
          setProfile(next)
          setProfileError(null)
        }
      } catch (event) {
        if (!cancelled) {
          clearChatContent()
          setProfileError(describeError(event, 'Could not load chat profile'))
        }
      } finally {
        inFlight = false
      }
    }
    void refreshProfile()
    const interval = window.setInterval(() => {
      setNowSec(Math.floor(Date.now() / 1000))
      void refreshProfile()
    }, PROFILE_POLL_MS)
    return () => {
      cancelled = true
      window.clearInterval(interval)
    }
  }, [chatEnabled, clearChatContent, navigation, reloadNonce])

  useEffect(() => {
    if (!chatReady || !selectedSigningKey) return
    let cancelled = false
    let inFlight = false
    const targetSigningKey = selectedSigningKey
    const targetThread = selectedThread
    const targetThreadKey = targetThread ? threadKey(targetThread) : 'main'
    const threadFilter: ChatThreadFilter = targetThread
      ? { scope: 'thread', thread: targetThread }
      : { scope: 'main' }
    const matchesTarget = () =>
      selectionRef.current.signingKey === targetSigningKey &&
      selectionRef.current.threadKey === targetThreadKey
    const loadMessages = async () => {
      if (cancelled || inFlight) return
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return
      inFlight = true
      try {
        const [next, nextThreads] = await Promise.all([
          listChatMessages(targetSigningKey, 50, null, threadFilter),
          listChatThreads(targetSigningKey),
        ])
        if (cancelled || !matchesTarget()) return
        setMessageState({
          signingKey: targetSigningKey,
          threadKey: targetThreadKey,
          items: next,
        })
        setThreadsState({ signingKey: targetSigningKey, items: nextThreads })
        setPollError(null)
      } catch (event) {
        if (cancelled || !matchesTarget()) return
        setMessageState({
          signingKey: targetSigningKey,
          threadKey: targetThreadKey,
          items: [],
        })
        setThreadsState({ signingKey: targetSigningKey, items: [] })
        setPollError(describeError(event, 'Could not load messages'))
      } finally {
        inFlight = false
      }
    }
    void loadMessages()
    const interval = window.setInterval(() => {
      void loadMessages()
    }, 1000)
    const onFocus = () => {
      if (document.visibilityState === 'visible') void loadMessages()
    }
    const onVisibility = () => {
      if (document.visibilityState === 'visible') void loadMessages()
    }
    window.addEventListener('focus', onFocus)
    document.addEventListener('visibilitychange', onVisibility)
    return () => {
      cancelled = true
      window.clearInterval(interval)
      window.removeEventListener('focus', onFocus)
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [chatReady, selectedSigningKey, selectedThread])

  const handleRetry = () => {
    setLoading(true)
    setError(null)
    setProfileError(null)
    setPollError(null)
    setReloadNonce(current => current + 1)
  }

  const run = async (action: () => Promise<void>) => {
    setBusy(true)
    setError(null)
    setNotice(null)
    try {
      await action()
    } catch (event) {
      setError(describeError(event, 'Chat action failed'))
    } finally {
      setBusy(false)
    }
  }

  const handleEnable = () =>
    run(async () => {
      const next = await enableChat()
      setProfile(next)
      setStatus(current =>
        current ? { ...current, state: 'enabled', message: 'Chat is enabled.' } : current,
      )
    })

  const handleDisable = () =>
    run(async () => {
      await disableChat()
      clearChatContent()
      setNotice(null)
      setStatus(current =>
        current
          ? { ...current, state: 'disabled', message: 'Chat is not enabled.', restoreRequired: false }
          : {
              state: 'disabled',
              message: 'Chat is not enabled.',
              requiredSats: 0,
              balanceSats: 0,
              restoreRequired: false,
            },
      )
    })

  const handleRotate = () =>
    run(async () => {
      setProfile(await rotateChatInvitation())
    })

  const handleImport = () =>
    run(async () => {
      const next = await importChatContact(qr, alias || null, replace)
      setProfile(next)
      setQr('')
      setAlias('')
      setReplace(false)
    })

  const handleConfirmEndpoint = (signingKey: string) =>
    run(async () => {
      setProfile(await confirmChatContactEndpoint(signingKey))
    })

  const handleRemove = (signingKey: string) =>
    run(async () => {
      const next = await removeChatContact(signingKey)
      if (signingKey === selectedSigningKey) {
        clearDraft()
        setThreadsState({ signingKey: null, items: [] })
        setThreadSelection({ signingKey: null, thread: pendingThread ?? null })
      }
      setProfile(next)
    })

  const handleBlock = (signingKey: string) =>
    run(async () => {
      const next = await blockChatIdentity(signingKey)
      if (signingKey === selectedSigningKey) {
        clearDraft()
        setThreadsState({ signingKey: null, items: [] })
        setThreadSelection({ signingKey: null, thread: pendingThread ?? null })
      }
      setProfile(next)
    })

  const handleUnblock = (signingKey: string) =>
    run(async () => {
      setProfile(await unblockChatIdentity(signingKey))
    })

  const handleRequest = (signingKey: string) =>
    run(async () => {
      setProfile(await requestChatContact(signingKey))
    })

  const handleAccept = (signingKey: string) =>
    run(async () => {
      setProfile(await acceptChatRequest(signingKey))
    })

  const handleDecline = (signingKey: string) =>
    run(async () => {
      setProfile(await declineChatRequest(signingKey))
    })

  const handleMute = (contact: ChatContact) =>
    run(async () => {
      setProfile(await muteChatContact(contact.signingKey, !contact.muted))
    })

  const handlePresence = (contact: ChatContact) =>
    run(async () => {
      setProfile(await setChatPresenceEnabled(contact.signingKey, !contact.presenceEnabled))
    })

  const handlePrepareProof = () =>
    run(async () => {
      if (!selectedContact) return
      const address = proofAddress.trim()
      if (!address) return
      const preview = await prepareChatAddressProof(selectedContact.signingKey, address)
      setProofPreview({
        contactSigningKey: selectedContact.signingKey,
        address,
        preview,
      })
    })

  const handleConfirmProof = () =>
    run(async () => {
      if (!proofPreview) return
      const { contactSigningKey, address, preview } = proofPreview
      await sendChatAddressProof(
        contactSigningKey,
        address,
        preview.challengeHex,
        preview.issuedAt,
        preview.expiresAt,
      )
      setProofPreview(null)
      setProfile(await fetchChatProfile())
      setNotice('Wallet address verified.')
    })

  const handleCancelProof = () => {
    setProofPreview(null)
  }

  const handleSelectContact = (signingKey: string) => {
    if (signingKey !== selectedSigningKey) {
      setThreadsState({ signingKey, items: [] })
      setThreadSelection({ signingKey, thread: pendingThread ?? null })
    }
    setSelectedKey(signingKey)
    clearDraft()
    setProofPreview(null)
    setUnreadByContact(current => {
      if (!(signingKey in current)) return current
      const next = { ...current }
      delete next[signingKey]
      return next
    })
    setUnreadNotice(current => (current?.signingKey === signingKey ? null : current))
  }

  const handleSend = () =>
    run(async () => {
      if (!selectedContact) return
      const signingKey = selectedContact.signingKey
      const body = draft.trim()
      const targetMagnet = magnetDraft
      if (!body && !targetMagnet) return
      const targetThread = selectedThread
      const targetThreadKey = targetThread ? threadKey(targetThread) : 'main'
      const sent =
        targetMagnet !== null
          ? await sendChatMessage(signingKey, body, {
              thread: targetThread,
              magnet: targetMagnet,
            })
          : targetThread
            ? await sendChatMessage(signingKey, body, { thread: targetThread })
            : await sendChatMessage(signingKey, body)
      clearDraft()
      setMagnetDraft(null)
      if (
        selectionRef.current.signingKey === signingKey &&
        selectionRef.current.threadKey === targetThreadKey
      ) {
        setMessageState(current => ({
          signingKey,
          threadKey: targetThreadKey,
          items: [
            sent,
            ...(current.signingKey === signingKey && current.threadKey === targetThreadKey
              ? current.items.filter(message => message.messageId !== sent.messageId)
              : []),
          ],
        }))
      }
      listChatThreads(signingKey)
        .then(nextThreads => {
          if (selectionRef.current.signingKey === signingKey) {
            setThreadsState({ signingKey, items: nextThreads })
          }
        })
        .catch(() => {})
    })

  const handleCopy = () =>
    run(async () => {
      if (!profile?.qr) return
      if (!navigator.clipboard) throw new Error('Clipboard is not available')
      await navigator.clipboard.writeText(profile.qr)
      setNotice('Contact code copied.')
    })

  const orphaned = status?.restoreRequired ?? false
  const shownError = error ?? profileError ?? pollError
  const routeAvailable = profile?.overlayNodeId != null
  const endpointReady =
    selectedContact === null ||
    selectedContact.endpoint === null ||
    selectedContact.endpointConfirmed
  const messagingAllowed =
    selectedContact !== null &&
    routeAvailable &&
    selectedContact.overlayNodeId !== null &&
    endpointReady &&
    contactCanSend(selectedContact)
  const orderedMessages = [...messages].sort((left, right) => {
    if (left.timestamp !== right.timestamp) return left.timestamp - right.timestamp
    return left.messageId.localeCompare(right.messageId)
  })
  const draftPreview = magnetDraft ? (
    <section
      data-testid="chat-magnet-draft"
      className="space-y-2 rounded-lg border border-navy-700 bg-navy-950/60 p-3 text-xs text-gray-300"
    >
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <ClaimedMagnetMetadata
            heading="Claimed torrent draft"
            name={magnetDraft.name}
            totalSize={magnetDraft.totalSize}
            infoHash={magnetDraft.infoHash}
          />
        </div>
        <button
          type="button"
          data-testid="chat-magnet-draft-remove"
          onClick={() => setMagnetDraft(null)}
          className="shrink-0 rounded-lg border border-navy-700 px-2.5 py-1.5 text-xs text-gray-300"
        >
          Remove
        </button>
      </div>
    </section>
  ) : null

  return (
    <div className="p-6 space-y-6">
      <header>
        <h1 className="text-2xl font-semibold text-white">Chat</h1>
        <p className="text-sm text-gray-400">
          Private messages over the vTorrent overlay. Messages are encrypted end to end.
        </p>
      </header>

      {shownError && (
        <div
          data-testid="chat-error"
          className="rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-300"
        >
          <p>{shownError}</p>
          <button
            data-testid="chat-retry"
            type="button"
            onClick={handleRetry}
            className="mt-2 rounded-lg border border-red-400/40 px-3 py-1.5 text-xs font-medium text-red-200"
          >
            Retry
          </button>
        </div>
      )}
      {notice && (
        <div className="rounded-lg border border-emerald-500/30 bg-emerald-500/10 px-4 py-3 text-sm text-emerald-300">
          {notice}
        </div>
      )}
      {unreadNotice && (
        <div
          data-testid="chat-unread-notice"
          className="rounded-lg border border-sky-500/30 bg-sky-500/10 px-4 py-3 text-sm text-sky-200"
        >
          {unreadNotice.text}
        </div>
      )}

      {loading && !status && (
        <p data-testid="chat-loading" className="text-sm text-gray-400">
          Checking chat access...
        </p>

      )}

      {!loading && status && status.state !== 'enabled' && (
        <section className="rounded-xl border border-navy-700 bg-navy-900/60 p-5 space-y-4">
          {(status.state === 'locked' ||
            status.state === 'offline' ||
            status.state === 'ineligible') && (
            <p data-testid="chat-notice" className="text-sm text-amber-300">
              {status.message}
            </p>
          )}

          {status.state === 'ineligible' && (
            <button
              data-testid="chat-disable-ineligible"
              type="button"
              disabled={busy}
              onClick={handleDisable}
              className="rounded-lg border border-red-500/30 px-3 py-1.5 text-xs font-medium text-red-300 disabled:opacity-50"
            >
              Disable chat
            </button>
          )}

          {status.state === 'disabled' && orphaned && (
            <p data-testid="chat-orphaned" className="text-sm text-amber-300">
              {status.message}
            </p>
          )}

          {status.state === 'disabled' && !orphaned && (
            <>
              <p className="text-sm text-gray-300">
                Chat is disabled. Enabling it creates an independent chat identity and a private
                invitation code in this wallet.
              </p>
              <button
                data-testid="chat-enable"
                type="button"
                disabled={busy}
                onClick={handleEnable}
                className="btn-primary px-4 py-2 text-sm font-medium"
              >
                Enable chat
              </button>
            </>
          )}
        </section>
      )}

      {status?.state === 'enabled' && !profile && !loading && !shownError && (
        <p className="text-sm text-gray-400">Loading chat profile...</p>
      )}

      {status?.state === 'enabled' && profile && (
        <>
          <section className="grid gap-4 lg:grid-cols-2">
            <div className="rounded-xl border border-navy-700 bg-navy-900/60 p-5 space-y-4">
              <div className="flex items-start justify-between gap-3">
                <div>
                  <h2 className="text-lg font-medium text-white">Your contact code</h2>
                  <p className="text-xs text-gray-400">
                    Fingerprint{' '}
                    <code data-testid="chat-fingerprint" className="font-mono">
                      {profile.fingerprint}
                    </code>
                  </p>
                </div>
                <button
                  data-testid="chat-disable"
                  type="button"
                  disabled={busy}
                  onClick={handleDisable}
                  className="rounded-lg border border-red-500/30 px-3 py-1.5 text-xs font-medium text-red-300 disabled:opacity-50"
                >
                  Disable chat
                </button>
              </div>

              {profile.qr ? (
                <div className="flex flex-col items-center gap-3">
                  <div className="rounded-lg bg-white p-3">
                    <QRCodeSVG value={profile.qr} size={176} />
                  </div>
                  <code
                    data-testid="chat-qr-value"
                    className="max-w-full break-all text-center text-xs text-gray-300"
                  >
                    {profile.qr}
                  </code>
                  <p className="text-xs text-gray-400">
                    Expires {formatExpiry(profile.qrExpiresAt)}. Share it privately.
                  </p>
                  <div className="flex gap-2">
                    <button
                      data-testid="chat-copy"
                      type="button"
                      disabled={busy}
                      onClick={handleCopy}
                      className="inline-flex items-center gap-1.5 rounded-lg border border-navy-700 px-3 py-1.5 text-xs text-gray-200 disabled:opacity-50"
                    >
                      <Copy size={13} /> Copy
                    </button>
                    <button
                      data-testid="chat-rotate"
                      type="button"
                      disabled={busy}
                      onClick={handleRotate}
                      className="inline-flex items-center gap-1.5 rounded-lg border border-navy-700 px-3 py-1.5 text-xs text-gray-200 disabled:opacity-50"
                    >
                      <RefreshCw size={13} /> New code
                    </button>
                  </div>
                </div>
              ) : (
                <p className="text-sm text-gray-400">No active invitation.</p>
              )}

              <div
                data-testid="chat-route"
                className="w-full rounded-lg border border-navy-800 bg-navy-950/60 px-3 py-2 text-xs text-gray-400"
              >
                {profile.overlayNodeId ? (
                  <div className="space-y-1">
                    <p>
                      Overlay node{' '}
                      <code
                        data-testid="chat-overlay-node-id"
                        className="break-all font-mono text-gray-300"
                      >
                        {profile.overlayNodeId}
                      </code>
                    </p>
                    {profile.endpoint && (
                      <p>
                        Endpoint{' '}
                        <code data-testid="chat-endpoint" className="font-mono text-gray-300">
                          {profile.endpoint}
                        </code>
                      </p>
                    )}
                  </div>
                ) : (
                  <p data-testid="chat-offline" className="text-amber-300">
                    Chat networking is offline: no overlay route is available.
                  </p>
                )}
              </div>
            </div>

            <div className="rounded-xl border border-navy-700 bg-navy-900/60 p-5 space-y-3">
              <h2 className="text-lg font-medium text-white">Add a contact</h2>
              <p className="text-xs text-gray-400">
                Paste a contact code you received privately. Saving it does not start messaging.
              </p>
              <textarea
                data-testid="chat-import-qr"
                aria-label="Contact code"
                value={qr}
                onChange={event => setQr(event.target.value)}
                rows={4}
                placeholder="vtrchat1:..."
                className="w-full rounded-lg border border-navy-700 bg-navy-950 px-3 py-2 font-mono text-xs text-gray-200"
              />
              <input
                data-testid="chat-import-alias"
                aria-label="Local name (optional)"
                value={alias}
                onChange={event => setAlias(event.target.value)}
                maxLength={64}
                placeholder="Local name (optional)"
                className="w-full rounded-lg border border-navy-700 bg-navy-950 px-3 py-2 text-sm text-gray-200"
              />
              <label className="flex items-start gap-2 text-xs text-gray-400">
                <input
                  data-testid="chat-import-replace"
                  type="checkbox"
                  checked={replace}
                  onChange={event => setReplace(event.target.checked)}
                  className="mt-0.5"
                />
                Replace the saved key if this identity already exists with a different key.
              </label>
              <button
                data-testid="chat-import-submit"
                type="button"
                disabled={busy || !qr.trim()}
                onClick={handleImport}
                className="btn-primary px-4 py-2 text-sm font-medium"
              >
                Save contact
              </button>
            </div>
          </section>

          <section className="grid gap-4 lg:grid-cols-[minmax(0,1fr)_minmax(0,1.6fr)]">
            <div className="rounded-xl border border-navy-700 bg-navy-900/60 p-5 space-y-4">
              <h2 className="text-lg font-medium text-white">Contacts</h2>
              {profile.contacts.length === 0 ? (
                <p className="text-sm text-gray-400">No saved contacts.</p>
              ) : (
                <ul className="divide-y divide-navy-800">
                  {profile.contacts.map(contact => {
                    const selected = contact.signingKey === selectedContact?.signingKey
                    const unreadCount = unreadByContact[contact.signingKey] ?? 0
                    return (
                      <li
                        key={contact.signingKey}
                        data-testid="chat-contact"
                        className={`flex flex-wrap items-center justify-between gap-3 py-3 ${
                          selected ? 'rounded-lg bg-navy-800/40 px-2' : ''
                        }`}
                      >
                        <button
                          type="button"
                          data-testid={`chat-select-${contact.signingKey}`}
                          aria-pressed={selected}
                          onClick={() => handleSelectContact(contact.signingKey)}
                          className="min-w-0 flex-1 text-left"
                        >
                          <p className="flex items-center gap-2 text-sm text-gray-200">
                            {isOnline(contact, nowSec) && (
                              <span
                                data-testid={`chat-online-${contact.signingKey}`}
                                title="Online"
                                className="inline-block h-2 w-2 rounded-full bg-emerald-400"
                              />
                            )}
                            <span>{contact.alias || shortKey(contact.signingKey)}</span>
                            {unreadCount > 0 && (
                              <span
                                data-testid={`chat-unread-${contact.signingKey}`}
                                className="rounded-full bg-vtorrent-500 px-1.5 py-0.5 text-[10px] font-medium text-[color:rgb(var(--btn-fg))]"
                              >
                                {unreadCount}
                              </span>
                            )}
                          </p>
                          <p className="font-mono text-xs text-gray-400">
                            {shortKey(contact.signingKey)}
                          </p>
                          {contact.endpoint && (
                            <p
                              data-testid={`chat-contact-endpoint-${contact.signingKey}`}
                              className="font-mono text-xs text-gray-400"
                            >
                              {contact.endpoint}
                            </p>
                          )}
                          <span
                            data-testid={`chat-contact-status-${contact.signingKey}`}
                            className="mt-1 inline-block rounded border border-navy-700 px-1.5 py-0.5 text-[10px] uppercase tracking-wide text-gray-400"
                          >
                            {contactStatusLabel(contact)}
                          </span>
                          {contact.muted && (
                            <span
                              data-testid={`chat-muted-${contact.signingKey}`}
                              className="mt-1 ml-1 inline-block rounded border border-amber-500/30 px-1.5 py-0.5 text-[10px] uppercase tracking-wide text-amber-300"
                            >
                              Muted
                            </span>
                          )}
                        </button>
                        <div className="flex gap-2">
                          <button
                            data-testid={`chat-mute-${contact.signingKey}`}
                            type="button"
                            disabled={busy}
                            onClick={() => handleMute(contact)}
                            className="inline-flex items-center gap-1 rounded-lg border border-navy-700 px-2.5 py-1.5 text-xs text-gray-300 disabled:opacity-50"
                          >
                            {contact.muted ? <Volume2 size={12} /> : <VolumeX size={12} />}
                            {contact.muted ? 'Unmute' : 'Mute'}
                          </button>
                          <button
                            data-testid={`chat-remove-${contact.signingKey}`}
                            type="button"
                            disabled={busy}
                            onClick={() => handleRemove(contact.signingKey)}
                            className="inline-flex items-center gap-1 rounded-lg border border-navy-700 px-2.5 py-1.5 text-xs text-gray-300 disabled:opacity-50"
                          >
                            <Trash2 size={12} /> Remove
                          </button>
                          <button
                            data-testid={`chat-block-${contact.signingKey}`}
                            type="button"
                            disabled={busy}
                            onClick={() => handleBlock(contact.signingKey)}
                            className="inline-flex items-center gap-1 rounded-lg border border-red-500/30 px-2.5 py-1.5 text-xs text-red-300 disabled:opacity-50"
                          >
                            <Ban size={12} /> Block
                          </button>
                        </div>
                        {contactCanSend(contact) && (
                          <label className="flex w-full items-center gap-1.5 text-xs text-gray-400">
                            <input
                              data-testid={`chat-presence-${contact.signingKey}`}
                              type="checkbox"
                              checked={contact.presenceEnabled}
                              disabled={busy}
                              onChange={() => void handlePresence(contact)}
                            />
                            Share online status
                          </label>
                        )}
                      </li>
                    )
                  })}
                </ul>
              )}
            </div>

            <div
              data-testid="chat-conversation"
              className="rounded-xl border border-navy-700 bg-navy-900/60 p-5 space-y-4"
            >
              {!selectedContact && draftPreview}
              {selectedContact ? (
                <>
                  <header className="space-y-1 border-b border-navy-800 pb-3">
                    <h2 className="flex items-center gap-2 text-lg font-medium text-white">
                      {isOnline(selectedContact, nowSec) && (
                        <span
                          data-testid="chat-contact-online"
                          title="Online"
                          className="inline-block h-2.5 w-2.5 rounded-full bg-emerald-400"
                        />
                      )}
                      <span>
                        {`${
                          selectedContact.alias || shortKey(selectedContact.signingKey)
                        } · ${shortKey(selectedContact.signingKey)}`}
                      </span>
                    </h2>
                    <p data-testid="chat-request-status" className="text-xs text-gray-400">
                      {contactStatusLabel(selectedContact)}
                    </p>
                    {selectedContact.endpoint && (
                      <p data-testid="chat-contact-endpoint" className="text-xs text-gray-400">
                        Endpoint{' '}
                        <code className="font-mono text-gray-400">
                          {selectedContact.endpoint}
                        </code>
                      </p>
                    )}
                    {selectedContact.verifiedAddress && (
                      <p data-testid="chat-verified-address" className="text-xs text-emerald-300">
                        Verified address{' '}
                        <code className="font-mono">{selectedContact.verifiedAddress}</code>
                      </p>
                    )}
                  </header>

                  <div
                    data-testid="chat-thread-bar"
                    className="flex flex-wrap items-center gap-2 border-b border-navy-800 pb-3"
                  >
                    <button
                      type="button"
                      data-testid="chat-thread-main"
                      aria-pressed={selectedThread === null}
                      onClick={() =>
                        setThreadSelection({ signingKey: selectedSigningKey, thread: null })
                      }
                      className={`rounded-lg border px-3 py-1.5 text-xs font-medium ${
                        selectedThread === null
                          ? 'border-vtorrent-500 bg-vtorrent-500/20 text-white'
                          : 'border-navy-700 text-gray-300'
                      }`}
                    >
                      Main
                    </button>
                    {threadChips.map(chip => {
                      const selected =
                        selectedThread !== null && threadKey(selectedThread) === chip.key
                      const kindLabel = chip.thread.kind === 'torrent' ? 'Torrent' : 'Trade'
                      return (
                        <button
                          key={chip.key}
                          type="button"
                          data-testid={`chat-thread-${chip.key}`}
                          data-thread-kind={chip.thread.kind}
                          aria-pressed={selected}
                          title={`${kindLabel} thread`}
                          onClick={() =>
                            setThreadSelection({ signingKey: selectedSigningKey, thread: chip.thread })
                          }
                          className={`inline-flex max-w-full items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs ${
                            selected
                              ? 'border-vtorrent-500 bg-vtorrent-500/20 text-white'
                              : 'border-navy-700 text-gray-300'
                          }`}
                        >
                          <span className="truncate">{shortThreadLabel(chip.thread)}</span>
                          <span className="rounded border border-navy-700 px-1 py-0.5 text-[10px] uppercase tracking-wide text-gray-400">
                            {kindLabel}
                          </span>
                        </button>
                      )
                    })}
                  </div>

                  {contactCanSend(selectedContact) && (
                    <section
                      data-testid="chat-proof"
                      className="space-y-3 rounded-lg border border-navy-700 bg-navy-950/60 p-3"
                    >
                      <div>
                        <h3 className="text-xs font-medium text-gray-200">Verify wallet address</h3>
                        <p className="text-[11px] text-gray-400">
                          Show that a VTR address belongs to your chat identity. Nothing is signed
                          or sent until you confirm the exact message.
                        </p>
                      </div>
                      <div className="flex flex-wrap gap-2">
                        <input
                          data-testid="chat-proof-address"
                          aria-label="Your VTR address"
                          value={proofAddress}
                          onChange={event => setProofAddress(event.target.value)}
                          placeholder="Your VTR address"
                          className="min-w-0 flex-1 rounded-lg border border-navy-700 bg-navy-950 px-3 py-1.5 font-mono text-xs text-gray-200"
                        />
                        <button
                          data-testid="chat-proof-prepare"
                          type="button"
                          disabled={busy || !proofAddress.trim()}
                          onClick={() => void handlePrepareProof()}
                          className="rounded-lg border border-navy-700 px-3 py-1.5 text-xs text-gray-200 disabled:opacity-50"
                        >
                          Verify wallet address
                        </button>
                      </div>
                      {proofPreview &&
                        proofPreview.contactSigningKey === selectedContact.signingKey && (
                          <div
                            data-testid="chat-proof-preview"
                            className="space-y-2 rounded-lg border border-navy-800 bg-navy-900/60 p-3"
                          >
                            <p className="text-xs text-gray-400">
                              Confirm the exact message your wallet will sign:
                            </p>
                            <pre
                              data-testid="chat-proof-message"
                              className="whitespace-pre-wrap break-all rounded bg-navy-950 p-2 font-mono text-[11px] text-gray-300"
                            >
                              {proofPreview.preview.message}
                            </pre>
                            <div className="flex gap-2">
                              <button
                                data-testid="chat-proof-confirm"
                                type="button"
                                disabled={busy}
                                onClick={() => void handleConfirmProof()}
                                className="btn-primary px-3 py-1.5 text-xs font-medium"
                              >
                                Confirm
                              </button>
                              <button
                                data-testid="chat-proof-cancel"
                                type="button"
                                disabled={busy}
                                onClick={handleCancelProof}
                                className="rounded-lg border border-navy-700 px-3 py-1.5 text-xs text-gray-300 disabled:opacity-50"
                              >
                                Cancel
                              </button>
                            </div>
                          </div>
                        )}
                    </section>
                  )}

                  {!selectedContact.overlayNodeId && (
                    <p
                      data-testid="chat-reimport"
                      className="rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-200"
                    >
                      Re-import contact code
                    </p>
                  )}

                  {selectedContact.endpoint && !selectedContact.endpointConfirmed && (
                    <div
                      data-testid="chat-local-endpoint-notice"
                      className="space-y-2 rounded-lg border border-amber-500/30 bg-amber-500/10 p-3"
                    >
                      <p className="text-xs font-medium text-amber-200">Local network endpoint</p>
                      <p className="text-xs text-amber-100/80">
                        This contact uses a local network endpoint ({selectedContact.endpoint}).
                        Confirm before the app connects to it.
                      </p>
                      <button
                        data-testid={`chat-confirm-endpoint-${selectedContact.signingKey}`}
                        type="button"
                        disabled={busy}
                        onClick={() => void handleConfirmEndpoint(selectedContact.signingKey)}
                        className="btn-primary px-3 py-1.5 text-xs font-medium"
                      >
                        Confirm
                      </button>
                    </div>
                  )}

                  {selectedContact.incomingRequest && !selectedContact.acceptedIncoming && (
                    <div className="flex flex-wrap items-center gap-2 rounded-lg border border-navy-700 bg-navy-950/60 p-3">
                      <p className="flex-1 text-xs text-gray-300">
                        This contact wants to connect.
                      </p>
                      <button
                        data-testid={`chat-accept-${selectedContact.signingKey}`}
                        type="button"
                        disabled={busy || !routeAvailable}
                        onClick={() => handleAccept(selectedContact.signingKey)}
                        className="btn-primary px-3 py-1.5 text-xs font-medium"
                      >
                        Accept
                      </button>
                      <button
                        data-testid={`chat-decline-${selectedContact.signingKey}`}
                        type="button"
                        disabled={busy || !routeAvailable}
                        onClick={() => handleDecline(selectedContact.signingKey)}
                        className="rounded-lg border border-navy-700 px-3 py-1.5 text-xs text-gray-300 disabled:opacity-50"
                      >
                        Decline
                      </button>
                    </div>
                  )}

                  {!selectedContact.outgoingRequest &&
                    !selectedContact.incomingRequest &&
                    selectedContact.overlayNodeId && (
                      <div className="flex flex-wrap items-center gap-2 rounded-lg border border-navy-700 bg-navy-950/60 p-3">
                        <p className="flex-1 text-xs text-gray-300">
                          Send a request to start messaging.
                        </p>
                        <button
                          data-testid={`chat-send-request-${selectedContact.signingKey}`}
                          type="button"
                          disabled={busy || !routeAvailable || !endpointReady}
                          onClick={() => handleRequest(selectedContact.signingKey)}
                          className="btn-primary px-3 py-1.5 text-xs font-medium"
                        >
                          Send request
                        </button>
                      </div>
                    )}

                  {selectedContact.outgoingRequest && !selectedContact.acceptedOutgoing && (
                    <p
                      data-testid="chat-outgoing-waiting"
                      className="rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-200"
                    >
                      Waiting for contact to accept your request.
                    </p>
                  )}

                  <div
                    data-testid="chat-messages"
                    role="region"
                    aria-label="Message history"
                    tabIndex={0}
                    className="max-h-80 space-y-3 overflow-y-auto rounded-lg border border-navy-800 bg-navy-950/40 p-3"
                  >
                    {orderedMessages.length === 0 ? (
                      <p className="text-xs text-gray-400">No messages yet.</p>
                    ) : (
                      orderedMessages.map(message => {
                        const outgoing = message.direction === 'outgoing'
                        return (
                          <div
                            key={message.messageId}
                            data-testid="chat-message"
                            className={`flex ${outgoing ? 'justify-end' : 'justify-start'}`}
                          >
                            <div
                              className={`max-w-[80%] rounded-lg px-3 py-2 text-sm ${
                                outgoing
                                  ? 'bg-vtorrent-500/20 text-gray-100'
                                  : 'bg-navy-800 text-gray-200'
                              }`}
                            >
                              {message.body.length > 0 && (
                                <p
                                  data-testid={`chat-message-body-${message.messageId}`}
                                  className="whitespace-pre-wrap break-words"
                                >
                                  {message.body}
                                </p>
                              )}
                              {message.magnet && (
                                <ChatMagnetCard
                                  messageId={message.messageId}
                                  card={message.magnet}
                                  walletAddress={defaultAddress}
                                />
                              )}
                              <div className="mt-1 flex items-center gap-2 text-[10px] text-gray-400">
                                <time
                                  dateTime={new Date(message.timestamp * 1000).toISOString()}
                                >
                                  {formatTimestamp(message.timestamp)}
                                </time>
                                {outgoing && (
                                  <span
                                    data-testid={`chat-message-state-${message.messageId}`}
                                  >
                                    {DELIVERY_LABELS[message.state]}
                                  </span>
                                )}
                              </div>
                            </div>
                          </div>
                        )
                      })
                    )}
                  </div>

                  {draftPreview}

                  {selectedContact.overlayNodeId && (
                    <form
                      data-testid="chat-send-form"
                      className="space-y-2"
                      onSubmit={event => {
                        event.preventDefault()
                        if (messagingAllowed && !busy && (draft.trim() || magnetDraft)) {
                          void handleSend()
                        }
                      }}
                    >
                      <textarea
                        data-testid="chat-message-input"
                        aria-label="Message"
                        value={draft}
                        onChange={event =>
                          setDraftState({
                            signingKey: selectedSigningKey,
                            value: event.target.value,
                          })
                        }
                        rows={2}
                        maxLength={8192}
                        disabled={busy || !messagingAllowed}
                        placeholder={
                          messagingAllowed
                            ? 'Write a message...'
                            : 'Messaging is not available for this contact'
                        }
                        className="w-full rounded-lg border border-navy-700 bg-navy-950 px-3 py-2 text-sm text-gray-200 disabled:opacity-60"
                      />
                      <button
                        data-testid="chat-send"
                        type="submit"
                        disabled={busy || !messagingAllowed || (!draft.trim() && !magnetDraft)}
                        className="btn-primary inline-flex items-center gap-1.5 px-4 py-2 text-sm font-medium"
                      >
                        <Send size={13} /> Send
                      </button>
                    </form>
                  )}
                </>
              ) : (
                <p className="text-sm text-gray-400">
                  Select a contact to view the conversation.
                </p>
              )}
            </div>
          </section>

          <section className="rounded-xl border border-navy-700 bg-navy-900/60 p-5 space-y-4">
            <div>
              <h2 className="text-lg font-medium text-white">Blocked</h2>
              {profile.blocks.length === 0 ? (
                <p className="text-sm text-gray-400">No blocked identities.</p>
              ) : (
                <ul className="mt-2 divide-y divide-navy-800">
                  {profile.blocks.map(block => (
                    <li
                      key={block.signingKey}
                      data-testid="chat-blocked"
                      className="flex items-center justify-between gap-3 py-3"
                    >
                      <code className="font-mono text-xs text-gray-400">
                        {shortKey(block.signingKey)}
                      </code>
                      <button
                        data-testid={`chat-unblock-${block.signingKey}`}
                        type="button"
                        disabled={busy}
                        onClick={() => handleUnblock(block.signingKey)}
                        className="rounded-lg border border-navy-700 px-2.5 py-1.5 text-xs text-gray-300 disabled:opacity-50"
                      >
                        Unblock
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </section>
        </>
      )}
    </div>
  )
}
