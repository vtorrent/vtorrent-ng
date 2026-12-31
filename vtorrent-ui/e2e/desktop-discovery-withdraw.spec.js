/* global describe, it, browser, $ */
import {
  createTestnetWallet,
  enableDiscovery,
  navigate,
  passphrase,
  readStatus,
  roundReadyPath,
  setDiscoveryKib,
  sleep,
  waitFixtureReady,
  waitForFile,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent installed discovery withdrawal journey', () => {
  it('cancels a pending metadata round when sharing is withdrawn', async () => {
    await createTestnetWallet()
    const initial = await waitFixtureReady()
    const name = initial.expectedFile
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
    if (!option) throw new Error('withdrawal fixture torrent not offered in catalog panel')
    const preview = await $('[data-testid="torrent-catalog-preview"]')
    await preview.waitForDisplayed({ timeout: 30000 })
    await $('[data-testid="torrent-catalog-passphrase"]').setValue(passphrase)
    await $('[data-testid="torrent-catalog-announce"]').click()
    await (await $('[data-testid="torrent-catalog-result"]')).waitForDisplayed({ timeout: 30000 })
    await waitStatus(status => status.listings?.[0]?.txid, 30000, 'withdrawal announcement was not mined')

    await navigate('/torrents')
    await (await $('[data-testid="torrent-seeding-toggle"]')).waitForDisplayed({ timeout: 30000 })
    await setDiscoveryKib(1)
    await waitStatus(status => status.settingsKib === 1, 30000, 'fixture did not observe 1 KiB/s setting')
    await enableDiscovery('Share public seed availability')
    await browser.waitUntil(async () => (await $('button=Share this seed')).isDisplayed(),
      { timeout: 30000, timeoutMsg: 'per-seed sharing consent was not offered' })
    await $('button=Share this seed').click()
    await browser.waitUntil(async () => (await $('button=Stop sharing this seed')).isDisplayed(),
      { timeout: 30000, timeoutMsg: 'per-seed sharing consent did not enable' })
    await waitForFile(roundReadyPath, 30000)
    await $('button=Stop sharing this seed').click()
    await waitStatus(status => status.withdrawalVerified && status.roundCancelled,
      30000, 'withdrawal did not cancel the pending round')
    await sleep(500)
    const done = readStatus()
    if (done.sharedSeeds !== 0 || done.sessionCount !== 0 || done.verifiedTxids.length) {
      throw new Error('withdrawal left sharing active, evidence, or a session')
    }
    console.log(`installed withdrawal cancelled pending round: ${done.phase}`)
  })
})
