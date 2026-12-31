/* global describe, it, browser, $ */
import {
  clickEntryButton,
  enableDiscovery,
  ensureInboundSeeding,
  findEntry,
  navigate,
  openTestnetWallet,
  readStatus,
  waitEntryText,
  waitFixtureReady,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent installed discovery fallback journey', () => {
  it('completes the same paused session through a local tracker', async () => {
    await openTestnetWallet()
    const initial = await waitFixtureReady()
    const name = initial.expectedFile
    if (!initial.trackerUrl) throw new Error('fixture did not publish a tracker URL')

    await navigate('/torrents')
    await ensureInboundSeeding()
    await enableDiscovery('Find peers for trackerless Discover downloads')
    await navigate('/discover')
    await waitEntryText(name, 'Waiting for verified metadata')
    await waitEntryText(name, 'Use a tracker')
    if (readStatus().roundDone || readStatus().verifiedTxids.length) {
      throw new Error('fallback fixture must not provide verified discovery metadata')
    }
    const entry = await findEntry(name)
    await clickEntryButton(entry, 'Use a tracker')
    const tracker = await $('input[placeholder="https://tracker.example/announce"]')
    await tracker.waitForDisplayed({ timeout: 30000 })
    await tracker.setValue(initial.trackerUrl)
    await $('button=Add with tracker').click()
    await waitStatus(status => status.phase === 'complete', 120000,
      'tracker fallback did not complete')
    const done = readStatus()
    if (!done.receiverExact || !done.receiverSeeding || done.sessionCount !== 1) {
      throw new Error('tracker fallback did not verify exact bytes and reseeding')
    }
    if (done.roundDone || done.verifiedTxids.length || done.trackerRequests < 1) {
      throw new Error('tracker fallback used discovery or never contacted the tracker')
    }
    console.log(`installed fallback completed ${done.receiverSessionId} through ${initial.trackerUrl}`)
  })
})
