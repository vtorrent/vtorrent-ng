/* global describe, it, browser, $ */
import {
  announceSeed,
  createTestnetWallet,
  enableDiscovery,
  navigate,
  readStatus,
  roundReadyPath,
  setDiscoveryKib,
  sleep,
  waitForFile,
  waitProofRelease,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent multi-process discovery withdrawal journey', () => {
  it('cancels a pending cross-process metadata round when the publisher withdraws sharing', async () => {
    await createTestnetWallet()
    await waitStatus(status => status.phase === 'ready' && status.listings?.[0]?.name,
      90000, 'coordinator did not prepare the withdrawal listing')
    const initial = readStatus()
    const name = initial.listings[0].name
    await announceSeed(name)
    await navigate('/torrents')
    await (await $('[data-testid="torrent-seeding-toggle"]')).waitForDisplayed({ timeout: 30000 })
    await setDiscoveryKib(1)
    await waitStatus(status => status.publisherSettingsKib === 1, 30000,
      'coordinator did not observe the 1 KiB/s setting')
    await enableDiscovery('Share public seed availability')
    await browser.waitUntil(async () => (await $('button=Share this seed')).isDisplayed(),
      { timeout: 30000, timeoutMsg: 'per-seed sharing consent was not offered' })
    await $('button=Share this seed').click()
    await browser.waitUntil(async () => (await $('button=Stop sharing this seed')).isDisplayed(),
      { timeout: 30000, timeoutMsg: 'per-seed sharing consent did not enable' })
    await waitForFile(roundReadyPath, 30000)
    await $('button=Stop sharing this seed').click()
    await waitStatus(status => status.withdrawalVerified && status.roundCancelled &&
      status.phase === 'withdrawn', 30000, 'withdrawal did not cancel the pending round')
    await sleep(500)
    const done = readStatus()
    if (done.sharedSeeds !== 0 || done.sessionCount !== 0 ||
        done.verifiedTxids.length || done.roundDone !== true) {
      throw new Error('withdrawal left sharing active, evidence, or a session')
    }
    console.log(`multi-process withdrawal cancelled pending round: ${done.phase}`)
    await waitProofRelease()
  })
})
