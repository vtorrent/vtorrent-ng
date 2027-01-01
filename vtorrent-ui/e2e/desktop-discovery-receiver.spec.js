/* global describe, it, browser, $, $$ */
import fs from 'node:fs'
import { requireTestnet, selectTestnetForCreation } from './desktop-network.js'

const statusPath = process.env.VTORRENT_E2E_FIXTURE_STATUS
const stage = Number(process.env.VTORRENT_E2E_STAGE || '1')
const passphrase = 'discovery-webdriver-pass'

function readStatus() {
  try {
    return JSON.parse(fs.readFileSync(statusPath, 'utf8'))
  } catch {
    return null
  }
}

async function waitStatus(predicate, timeout, message) {
  const observed = await browser.waitUntil(() => {
    const status = readStatus()
    return status && (status.phase === 'error' || predicate(status)) ? status : false
  }, { timeout, timeoutMsg: message })
  if (observed.phase === 'error') throw new Error(`fixture error: ${observed.error}`)
  return observed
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

async function textOf(element) {
  return (await browser.execute(node => node?.textContent ?? '', element)).trim()
}

async function ensureInboundSeeding() {
  const toggle = await $('[data-testid="torrent-seeding-toggle"]')
  await toggle.waitForDisplayed({ timeout: 30000 })
  const label = await textOf(toggle)
  if (label.includes('Enable inbound seeding')) {
    await toggle.click()
  }
  await browser.waitUntil(async () => {
    const current = await textOf(toggle)
    return current.includes('Disable inbound seeding')
  }, { timeout: 30000, timeoutMsg: 'inbound seeding did not enable' })
}

async function findEntry(name) {
  const entries = await $$('[data-testid="discover-entry"]')
  for (const entry of entries) {
    const text = await textOf(entry)
    if (text.includes(name)) return entry
  }
  return null
}

async function waitEntryButton(name, label, timeout = 30000) {
  await browser.waitUntil(async () => {
    const entry = await findEntry(name)
    if (!entry) return false
    return browser.execute((node, text) => {
      const button = [...node.querySelectorAll('button')].find(item => item.textContent.trim() === text)
      return !!button && !button.disabled
    }, entry, label)
  }, { timeout, timeoutMsg: `enabled ${label} button did not appear for ${name}` })
  return findEntry(name)
}

async function clickEntryButton(entry, label) {
  const ok = await browser.execute((node, text) => {
    const button = [...node.querySelectorAll('button')].find(item => item.textContent.trim() === text)
    if (!button || button.disabled) return false
    button.click()
    return true
  }, entry, label)
  if (!ok) throw new Error(`enabled button not found: ${label}`)
}

describe('vTorrent installed discovery receiver journey', () => {
  it(stage === 1 ? 'creates a wallet, finds verified metadata, pauses, then restarts and settles' : 'restarts, retries the paused session and settles', async () => {
    if (stage === 1) {
      await selectTestnetForCreation()
      await $('#wallet-passphrase').setValue(passphrase)
      await $('#wallet-passphrase-confirm').setValue(passphrase)
      await $('button[type="submit"]').click()
    } else {
      const openCard = await $('#card-open')
      await openCard.waitForDisplayed({ timeout: 30000 })
      await requireTestnet()
      try {
        await openCard.click()
      } catch {
        await browser.execute(() => document.getElementById('card-open')?.click())
      }
      const pass = await $('input[placeholder="Enter your wallet passphrase"]')
      await pass.waitForDisplayed({ timeout: 30000 })
      await pass.setValue(passphrase)
      await $('button[type="submit"]').click()
    }
    const statusCard = await $('[data-testid="testnet-status-card"]')
    await statusCard.waitForDisplayed({ timeout: 90000 })
    const initial = await waitStatus(status => ['ready', 'active'].includes(status.phase),
      30000, 'fixture did not start cleanly')
    if (initial.error) throw new Error(`fixture error: ${initial.error}`)
    const name = initial.listings?.[0]?.name
    if (!name) throw new Error('fixture did not publish a listing')

    await browser.execute(() => document.querySelector('a[href="/torrents"]')?.click())
    await enableDiscovery('Find peers for trackerless Discover downloads')
    await ensureInboundSeeding()
    await waitStatus(status => status.inboundSeeding, 30000, 'fixture did not observe inbound seeding')
    await browser.execute(() => document.querySelector('a[href="/discover"]')?.click())
    await browser.waitUntil(async () => {
      const entries = await $$('[data-testid="discover-entry"]')
      return entries.length > 0
    }, { timeout: 30000, timeoutMsg: 'Discover did not list the fixture torrent' })
    await waitStatus(status => status.roundDone, 30000, 'fixture metadata round did not complete')
    await browser.waitUntil(async () => {
      const entry = await findEntry(name)
      return !!entry && (await textOf(entry)).includes('Verified for lookup')
    }, { timeout: 30000, timeoutMsg: 'verified discovery metadata not shown' })

    const entry = await findEntry(name)
    if (!entry) throw new Error('fixture entry disappeared')
    if (stage === 1) {
      await clickEntryButton(entry, 'Add')
      await waitStatus(status => status.receiverBytes > 0 && !status.receiverSeeding,
        30000, 'download did not start')
      const active = await waitEntryButton(name, 'Cancel')
      await clickEntryButton(active, 'Cancel')
      const paused = await waitStatus(status => status.receiverState === 'paused', 30000, 'Discover session did not pause')
      if (paused.receiverBytes !== 16384 || paused.receiptObserved || paused.ledgerEmittedTotal !== 0) {
        throw new Error('expected a pause after one piece and before the first receipt')
      }
      console.log(`installed receiver paused at ${paused.receiverBytes} bytes`)
      return
    }

    let target = null
    await browser.waitUntil(async () => {
      for (const row of await $$('[data-testid="discover-entry"]')) {
        const text = await textOf(row)
        if (!text.includes(name) || !text.includes('Verified for lookup')) continue
        const enabled = await browser.execute(node => {
          const button = [...node.querySelectorAll('button')].find(item => item.textContent.trim() === 'Try again')
          return !!button && !button.disabled
        }, row)
        if (enabled) {
          target = row
          return true
        }
      }
      return false
    }, { timeout: 30000, timeoutMsg: 'verified retry entry not found after restart' })
    await clickEntryButton(target, 'Try again')
    await waitStatus(status => status.receiverSessionId && !status.error, 30000, 'retry did not create a live session')
    const done = await waitStatus(status => status.phase === 'complete', 120000, 'retry did not complete with settlement')
    if (done.sessionCount !== 1) throw new Error(`expected one reused session, found ${done.sessionCount}`)
    if (!done.receiverExact || !done.receiverSeeding) throw new Error('downloaded file or reseeding was not verified')
    if (done.restoredFileBytes !== 16384 || done.seedUploadedBytes !== 507904 ||
        !done.receiptObserved || done.settledBytes !== done.seedUploadedBytes ||
        !done.settlementConfirmed || !done.settlementTxid || done.expectedCharge !== 23651 ||
        done.ledgerEmittedTotal !== done.expectedCharge) {
      throw new Error('incentive settlement was not confirmed or matched the expected charge')
    }
    console.log(`installed receiver settled ${done.settlementTxid} with ${done.ledgerEmittedTotal} base units`)
  })
})
