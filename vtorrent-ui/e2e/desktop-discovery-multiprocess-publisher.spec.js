/* global describe, it, browser, $ */
import {
  announceSeed,
  createTestnetWallet,
  enableDiscovery,
  finishRole,
  navigate,
  readStatus,
  signalStage,
  waitProofRelease,
  waitStage,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent coordinator-free publisher journey', () => {
  it('announces, shares and serves independent desktops', async () => {
    await createTestnetWallet()
    await waitStage('listing.ready', 90000)
    await waitStatus(status => status.listing?.name, 30000, 'publisher listing is unavailable')
    const name = readStatus().listing.name
    await announceSeed(name)
    await navigate('/torrents')
    await (await $('[data-testid="torrent-seeding-toggle"]')).waitForDisplayed({ timeout: 30000 })
    await enableDiscovery('Share public seed availability')
    await browser.waitUntil(async () => (await $('button=Share this seed')).isDisplayed(),
      { timeout: 30000, timeoutMsg: 'per-seed sharing consent was not offered' })
    await $('button=Share this seed').click()
    await browser.waitUntil(async () => (await $('button=Stop sharing this seed')).isDisplayed(),
      { timeout: 30000, timeoutMsg: 'per-seed sharing consent was not enabled' })
    await waitStatus(status => status.seeds?.some(seed => seed.enabled), 30000,
      'publisher did not enable per-seed consent')
    signalStage('publisher-ready')
    await waitProofRelease(180000)
    await finishRole()
  })
})
