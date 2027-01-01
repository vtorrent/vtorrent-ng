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
  waitStatus,
  waitProofRelease,
  waitTrackerReview,
} from './desktop-discovery.js'

describe('vTorrent multi-process discovery withdrawal receiver journey', () => {
  it('fails closed after the publisher cancels the cross-process round', async () => {
    await createTestnetWallet()
    await waitStatus(status => ['ready', 'sharing'].includes(status.phase) &&
      status.listings?.[0]?.name, 90000, 'coordinator did not prepare the withdrawal listing')
    const initial = readStatus()
    const name = initial.listings[0].name
    await navigate('/torrents')
    await enableDiscovery('Find peers for trackerless Discover downloads')
    await ensureInboundSeeding()
    await waitStatus(status => status.inboundSeeding, 30000,
      'receiver process did not observe inbound seeding')
    await waitStatus(status => status.listings?.[0]?.txid, 60000,
      'withdrawal listing was not mined into the shared chain')
    await navigate('/discover')
    await waitEntryText(name, 'Waiting for verified metadata', 30000)
    await waitStatus(status => status.withdrawalVerified && status.roundCancelled &&
      status.phase === 'withdrawn', 30000,
      'publisher withdrawal did not cancel the cross-process round')
    await waitEntryText(name, 'Waiting for verified metadata')
    const entry = await findEntry(name)
    if (!entry) throw new Error('withdrawn fixture entry disappeared')
    await clickEntryButton(entry, 'Add')
    await waitTrackerReview()
    await sleep(1000)
    const after = readStatus()
    if (after.sessionCount !== 0 || after.receiverSessionId !== null ||
        after.verifiedTxids.length) {
      throw new Error('withdrawn evidence initiated lookup or created a session')
    }
    console.log(`multi-process receiver failed closed after withdrawal: ${after.phase}`)
    await waitProofRelease()
  })
})
