/* global describe, it, browser, $ */
import fs from 'node:fs'
import { selectTestnetForCreation } from './desktop-network.js'

const statusPath = process.env.VTORRENT_E2E_FIXTURE_STATUS
const passphrase = 'discovery-webdriver-pass'

function readStatus() {
  try {
    return JSON.parse(fs.readFileSync(statusPath, 'utf8'))
  } catch {
    return null
  }
}

async function waitStatus(predicate, timeout, message) {
  await browser.waitUntil(() => {
    const status = readStatus()
    return !!status && predicate(status)
  }, { timeout, timeoutMsg: message })
}

async function enableDiscovery(labelText) {
  await browser.waitUntil(async () => browser.execute(text => {
    const label = [...document.querySelectorAll('label')].find(node => node.textContent.includes(text))
    return !!label?.querySelector('input[type="checkbox"]')
  }, labelText), { timeout: 30000, timeoutMsg: `discovery checkbox not found: ${labelText}` })
  const changed = await browser.execute(text => {
    const label = [...document.querySelectorAll('label')].find(node => node.textContent.includes(text))
    const input = label?.querySelector('input[type="checkbox"]')
    if (!input) return false
    if (!input.checked) input.click()
    return true
  }, labelText)
  if (!changed) throw new Error(`discovery checkbox not found: ${labelText}`)
}

describe('vTorrent installed discovery publisher journey', () => {
  it('announces a public seed, enables sharing and serves a synthetic receiver', async () => {
    await selectTestnetForCreation()
    await $('#wallet-passphrase').setValue(passphrase)
    await $('#wallet-passphrase-confirm').setValue(passphrase)
    await $('button[type="submit"]').click()
    const statusCard = await $('[data-testid="testnet-status-card"]')
    await statusCard.waitForDisplayed({ timeout: 90000 })
    await waitStatus(status => status.phase === 'ready' || status.phase === 'error', 30000, 'publisher fixture did not initialize')
    const initial = readStatus()
    if (initial.error) throw new Error(`fixture error: ${initial.error}`)
    const name = initial.expectedFile
    if (!name) throw new Error('publisher fixture did not prepare a torrent')

    await browser.execute(() => document.querySelector('a[href="/torrents/tools"]')?.click())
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
    await waitStatus(status => status.listings?.[0]?.txid, 30000, 'announcement was not mined into the catalog')

    await browser.execute(() => document.querySelector('a[href="/torrents"]')?.click())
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
    await waitStatus(status => status.phase === 'complete', 90000, 'publisher transfer did not complete')
    const done = readStatus()
    if (!done.roundDone || !done.receiverExact || !done.receiverSeeding) {
      throw new Error('publisher did not prove exact receiver bytes and reseeding')
    }
    console.log(`installed publisher served ${done.expectedFile} to ${done.receiverSessionId}`)
  })
})
