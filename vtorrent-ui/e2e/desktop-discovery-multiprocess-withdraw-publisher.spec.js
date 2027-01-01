/* global describe, it, browser, $ */
import {
  announceSeed,
  createTestnetWallet,
  enableDiscovery,
  finishRole,
  navigate,
  readStatus,
  setDiscoveryKib,
  signalStage,
  waitBarrier,
  waitProofRelease,
  waitStage,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent coordinator-free withdrawal publisher journey', () => {
  it('cancels a pending metadata round when the publisher withdraws sharing', async () => {
    await createTestnetWallet()
    await waitStage('listing.ready', 90000)
    await waitStatus(status => status.listing?.name, 30000, 'publisher listing is unavailable')
    const name = readStatus().listing.name
    await announceSeed(name)
    await navigate('/torrents')
    await (await $('[data-testid="torrent-seeding-toggle"]')).waitForDisplayed({ timeout: 30000 })
    await setDiscoveryKib(1)
    await waitStatus(status => status.settings?.kib === 1, 30000,
      'publisher did not apply the 1 KiB/s setting')
    await enableDiscovery('Share public seed availability')
    await browser.waitUntil(async () => (await $('button=Share this seed')).isDisplayed(),
      { timeout: 30000, timeoutMsg: 'per-seed sharing consent was not offered' })
    await $('button=Share this seed').click()
    await browser.waitUntil(async () => (await $('button=Stop sharing this seed')).isDisplayed(),
      { timeout: 30000, timeoutMsg: 'per-seed sharing consent was not enabled' })
    await waitStatus(status => status.seeds?.some(seed => seed.enabled), 30000,
      'publisher did not enable per-seed consent')
    signalStage('publisher-ready')
    await waitBarrier('publisher', 'withdraw-round.waiting', 60000)
    await $('button=Stop sharing this seed').click()
    await waitStatus(status => status.seeds?.every(seed => !seed.enabled), 30000,
      'publisher sharing did not stop')
    signalStage('withdraw-stopped')
    await waitProofRelease(90000)
    await finishRole()
  })
})
