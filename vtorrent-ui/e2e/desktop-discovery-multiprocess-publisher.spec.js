/* global describe, it, browser, $ */
import {
  announceSeed,
  createTestnetWallet,
  enableDiscovery,
  navigate,
  readStatus,
  waitProofRelease,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent multi-process discovery publisher journey', () => {
  it('announces, shares and serves a separate receiver process', async () => {
    await createTestnetWallet()
    await waitStatus(status => status.phase === 'ready' && status.listings?.[0]?.name,
      90000, 'coordinator did not prepare the publisher listing')
    const initial = readStatus()
    const name = initial.listings[0].name

    await announceSeed(name)

    await navigate('/torrents')
    const seeding = await $('[data-testid="torrent-seeding-toggle"]')
    await seeding.waitForDisplayed({ timeout: 30000 })
    await enableDiscovery('Share public seed availability')
    await browser.waitUntil(async () => {
      const button = await $('button=Share this seed')
      return button.isDisplayed()
    }, { timeout: 30000, timeoutMsg: 'per-seed sharing consent was not offered' })
    await $('button=Share this seed').click()
    await browser.waitUntil(async () => {
      const button = await $('button=Stop sharing this seed')
      return button.isDisplayed()
    }, { timeout: 30000, timeoutMsg: 'per-seed sharing consent was not enabled' })
    await waitStatus(status => status.metadataRoundCompleted && status.metadataHops === 2,
      60000, 'cross-process metadata round did not complete')
    await waitStatus(status => status.phase === 'complete' && status.settlementConfirmed,
      180000, 'cross-process transfer and settlement did not complete')
    const done = readStatus()
    if (!done.receiverExact || !done.receiverSeeding || !done.settlementTxid) {
      throw new Error('publisher process did not observe exact receiver bytes and settlement')
    }
    console.log(`multi-process publisher ${done.publisherPid} served ${done.expectedFile} to receiver ${done.receiverPid}`)
    await waitProofRelease()
  })
})
