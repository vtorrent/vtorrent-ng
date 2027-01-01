/* global describe, it, browser, $$ */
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
  waitEntryButton,
  waitEntryText,
  waitProofRelease,
  waitStage,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent coordinator-free receiver journey', () => {
  it('finds verified metadata through the neighbor and settles with the publisher', async () => {
    await createTestnetWallet()
    await waitStage('chain.ready', 90000)
    await navigate('/torrents')
    await enableDiscovery('Find peers for trackerless Discover downloads')
    await ensureInboundSeeding()
    await waitStatus(status => status.inboundSeeding, 30000,
      'receiver did not enable inbound seeding')
    signalStage('receiver-ready')
    await navigate('/discover')
    await browser.waitUntil(async () => (await $$('[data-testid="discover-entry"]')).length > 0,
      { timeout: 30000, timeoutMsg: 'Discover did not list the fixture torrent' })
    await waitEntryText(fixtureName, 'Verified for lookup', 90000)
    await waitStage('lookup-ready', 60000)
    const entry = await findEntry(fixtureName)
    if (!entry) throw new Error('verified fixture entry disappeared')
    await clickEntryButton(entry, 'Add')
    await waitStatus(status => status.sessions?.length === 1, 30000,
      'receiver did not create a Discover session')
    signalStage('receiver-added')
    await waitProofRelease(180000)
    await finishRole()
  })
})
