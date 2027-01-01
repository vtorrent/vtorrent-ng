/* global describe, it, browser, $ */
import {
  createTestnetWallet,
  enableDiscovery,
  navigate,
  passphrase,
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

    await navigate('/torrents/tools')
    const panel = await $('[data-testid="torrent-catalog-panel"]')
    await panel.waitForDisplayed({ timeout: 30000 })
    const session = await $('[data-testid="torrent-catalog-session"]')
    await session.waitForDisplayed({ timeout: 30000 })
    await session.click()
    const option = await browser.execute(text => {
      const selected = [...document.querySelectorAll('[role="option"]')].find(node => node.textContent.includes(text))
      if (!selected) return false
      selected.click()
      return true
    }, name)
    if (!option) throw new Error('publisher fixture torrent not offered in catalog panel')
    const preview = await $('[data-testid="torrent-catalog-preview"]')
    await preview.waitForDisplayed({ timeout: 30000 })
    await $('[data-testid="torrent-catalog-passphrase"]').setValue(passphrase)
    await $('[data-testid="torrent-catalog-announce"]').click()
    const result = await $('[data-testid="torrent-catalog-result"]')
    await result.waitForDisplayed({ timeout: 30000 })
    await waitStatus(status => status.listings?.[0]?.txid, 60000,
      'announcement was not mined into the shared fixture chain')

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
