/* global describe, it, browser, $, $$ */
import {
  clickEntryButton,
  createTestnetWallet,
  enableDiscovery,
  ensureInboundSeeding,
  findEntry,
  finishRole,
  fixtureName,
  navigate,
  readStatus,
  signalStage,
  waitEntryText,
  waitProofRelease,
  waitStage,
  waitStatus,
  waitTrackerReview,
} from './desktop-discovery.js'

describe('vTorrent coordinator-free withdrawal receiver journey', () => {
  it('fails closed after the publisher cancels the metadata round', async () => {
    await createTestnetWallet()
    await waitStage('chain.ready', 90000)
    await navigate('/torrents')
    await enableDiscovery('Find peers for trackerless Discover downloads')
    await ensureInboundSeeding()
    await waitStatus(status => status.inboundSeeding, 30000,
      'receiver did not enable inbound seeding')
    signalStage('receiver-ready')
    await navigate('/discover')
    await waitEntryText(fixtureName, 'Waiting for verified metadata', 30000)
    await waitStage('withdraw-stopped', 60000)
    await waitStatus(status => status.verified?.length === 0 &&
      status.sessions?.length === 0 && status.metadataReceived === 0, 30000,
    'receiver did not fail closed after the cancelled round')
    await waitEntryText(fixtureName, 'Waiting for verified metadata')
    const entry = await findEntry(fixtureName)
    if (!entry) throw new Error('withdrawn fixture entry disappeared')
    await clickEntryButton(entry, 'Add')
    await waitTrackerReview()
    await (await $('button=Cancel')).click()
    await (await $('input[placeholder="https://tracker.example/announce"]')).waitForExist({ reverse: true })
    const after = readStatus()
    if (after.sessions?.length || after.verified?.length) {
      throw new Error('withdrawn evidence initiated lookup or created a session')
    }
    signalStage('receiver-withdraw-reviewed')
    await waitProofRelease(90000)
    await finishRole()
  })
})
