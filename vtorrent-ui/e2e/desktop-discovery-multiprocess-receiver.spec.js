/* global describe, it, browser, $$ */
import {
  clickEntryButton,
  createTestnetWallet,
  enableDiscovery,
  ensureInboundSeeding,
  findEntry,
  navigate,
  readStatus,
  sleep,
  waitEntryText,
  waitProofRelease,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent multi-process discovery receiver journey', () => {
  it('finds verified metadata through the separate coordinator and settles with the publisher process', async () => {
    await createTestnetWallet()
    await waitStatus(status => ['ready', 'sharing', 'active'].includes(status.phase) &&
      status.listings?.[0]?.name, 90000, 'coordinator did not prepare the receiver listing')
    const initial = readStatus()
    const name = initial.listings[0].name

    await navigate('/torrents')
    await enableDiscovery('Find peers for trackerless Discover downloads')
    await ensureInboundSeeding()
    await waitStatus(status => status.inboundSeeding, 30000,
      'receiver process did not observe inbound seeding')
    await waitStatus(status => status.listings?.[0]?.txid, 60000,
      'publisher listing was not mined into the shared chain')
    await navigate('/discover')
    await browser.waitUntil(async () => {
      const entries = await $$('[data-testid="discover-entry"]')
      return entries.length > 0
    }, { timeout: 30000, timeoutMsg: 'Discover did not list the fixture torrent' })
    await waitStatus(status => status.roundDone && status.listings?.[0]?.txid &&
      status.verifiedTxids?.includes(status.listings[0].txid),
      60000, 'cross-process metadata round did not verify evidence')
    await waitEntryText(name, 'Verified for lookup', 30000)
    const entry = await findEntry(name)
    if (!entry) throw new Error('verified fixture entry disappeared')
    await clickEntryButton(entry, 'Add')
    await waitStatus(status => status.receiverSessionId && status.receiverBytes > 0,
      60000, 'cross-process download did not start')
    await waitStatus(status => status.phase === 'complete' && status.settlementConfirmed,
      180000, 'cross-process transfer and settlement did not complete')
    await sleep(300)
    const done = readStatus()
    if (!done.receiverExact || !done.receiverSeeding || done.sessionCount !== 1) {
      throw new Error('receiver did not verify exact bytes and reseeding in one session')
    }
    if (!done.settlementConfirmed || !done.settlementTxid ||
        done.expectedCharge !== 24414 || done.ledgerEmittedTotal !== done.expectedCharge) {
      throw new Error('receiver did not confirm the expected settlement and ledger total')
    }
    if (!done.metadataRoundCompleted || !done.introductionConfirmed || !done.directLinkObserved) {
      throw new Error('receiver did not prove cross-process metadata, introduction and direct link')
    }
    console.log(`multi-process receiver ${done.receiverPid} settled ${done.settlementTxid}`)
    await waitProofRelease()
  })
})
