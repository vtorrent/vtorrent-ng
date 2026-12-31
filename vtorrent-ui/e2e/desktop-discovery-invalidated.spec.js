/* global describe, it, browser */
import {
  clickEntryButton,
  createTestnetWallet,
  enableDiscovery,
  findEntry,
  navigate,
  readStatus,
  sleep,
  waitEntryText,
  waitFixtureReady,
  waitStatus,
  waitTrackerReview,
} from './desktop-discovery.js'

describe('vTorrent installed discovery invalidated-evidence journey', () => {
  it('fails closed after evidence replacement or expiry', async () => {
    await createTestnetWallet()
    const initial = await waitFixtureReady()
    const name = initial.expectedFile
    const targetTxid = initial.listings[0].txid
    await navigate('/torrents')
    await enableDiscovery('Find peers for trackerless Discover downloads')
    await navigate('/discover')
    await waitStatus(status => status.roundDone && status.verifiedTxids.length > 0,
      30000, 'initial metadata round did not verify')
    await waitEntryText(name, 'Verified for lookup')
    await waitStatus(status => status.replacementTxid || status.evidenceExpired,
      30000, 'fixture did not invalidate evidence')
    await waitStatus(status => !status.verifiedTxids.includes(targetTxid),
      30000, 'replaced or expired evidence did not clear')
    await waitEntryText(name, 'Waiting for verified metadata')
    const before = readStatus()
    const entry = await findEntry(name)
    await clickEntryButton(entry, 'Add')
    await waitTrackerReview()
    await sleep(1000)
    const after = readStatus()
    if (after.sessionCount !== 0 || after.receiverSessionId !== null ||
        after.sent !== before.sent || after.received !== before.received) {
      throw new Error('invalidated evidence initiated lookup or a session')
    }
    console.log(`installed invalidated evidence stayed closed: ${after.replacementTxid ?? 'expired'}`)
  })
})
