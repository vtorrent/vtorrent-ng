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

describe('vTorrent installed discovery missing-evidence journey', () => {
  it('fails closed when verified metadata is absent', async () => {
    await createTestnetWallet()
    const initial = await waitFixtureReady()
    const name = initial.expectedFile
    await navigate('/torrents')
    await enableDiscovery('Find peers for trackerless Discover downloads')
    await navigate('/discover')
    await waitEntryText(name, 'Waiting for verified metadata')
    const entry = await findEntry(name)
    await clickEntryButton(entry, 'Add')
    await waitTrackerReview()
    await sleep(1000)
    const status = readStatus()
    if (status.roundDone || status.verifiedTxids.length || status.sessionCount !== 0 ||
        status.sent !== 0 || status.received !== 0) {
      throw new Error('missing evidence triggered discovery traffic or a session')
    }
    console.log('installed missing-evidence journey sent zero discovery bytes')
  })
})
