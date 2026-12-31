/* global describe, it, browser, $ */
import {
  navigate,
  openTestnetWallet,
  readStatus,
  sleep,
  waitEntryText,
  waitFixtureReady,
} from './desktop-discovery.js'

describe('vTorrent installed discovery restore journey', () => {
  it('restores paused Discover sessions without automatic overlay lookup', async () => {
    await openTestnetWallet()
    const initial = await waitFixtureReady()
    const expected = Number(process.env.VTORRENT_E2E_EXPECTED_SESSIONS || '0')
    if (expected && initial.sessions.length !== expected) {
      throw new Error(`expected ${expected} restored sessions, found ${initial.sessions.length}`)
    }
    if (initial.sessions.some(row => row.state !== 'paused')) {
      throw new Error(`restored sessions were not paused: ${JSON.stringify(initial.sessions)}`)
    }
    if (initial.roundDone || initial.verifiedTxids.length || initial.sent !== 0 ||
        initial.received !== 0 || initial.receiverSeeding) {
      throw new Error('restored discovery performed automatic lookup or received evidence')
    }
    await sleep(1200)
    const after = readStatus()
    if (JSON.stringify(after.sessions) !== JSON.stringify(initial.sessions) ||
        after.roundDone || after.verifiedTxids.length || after.sent !== 0) {
      throw new Error('restored discovery changed after startup without user action')
    }
    await navigate('/torrents')
    const page = await $('[data-testid="torrent-seeding-toggle"]')
    await page.waitForDisplayed({ timeout: 30000 })
    await browser.waitUntil(() => browser.execute(() => (document.body.textContent || '').includes('Paused')),
      { timeout: 30000, timeoutMsg: 'Torrents page did not show paused restored sessions' })
    await navigate('/discover')
    for (const session of initial.sessions) {
      const listing = initial.listings.find(row => row.infoHash === session.infoHash)
      if (!listing) throw new Error(`restored session ${session.id} has no catalog listing`)
      await waitEntryText(listing.name, 'paused')
    }
    console.log(`installed restore kept ${after.sessions.length} paused Discover sessions`)
  })
})
