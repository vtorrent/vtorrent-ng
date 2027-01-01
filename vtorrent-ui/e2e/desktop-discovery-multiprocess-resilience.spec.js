/* global describe, it, browser, $ */
import fs from 'node:fs'
import path from 'node:path'
import {
  announceSeed, clickEntryButton, createTestnetWallet, enableDiscovery, ensureInboundSeeding,
  navigate, openTestnetWallet, pollStatus, statusPath, waitEntryButton, waitEntryText,
  waitForFile, waitProofRelease,
} from './desktop-discovery.js'

const role = process.env.VTORRENT_E2E_ROLE
const fault = process.env.VTORRENT_E2E_FAULT
const recovering = process.env.VTORRENT_E2E_STAGE === 'recover'
const withdrawing = fault === 'consent'
const points = ['forward', 'dispatch', 'candidate', 'confirmed', 'fallback', 'payload']
const file = name => path.join(path.dirname(statusPath), name)
const signal = name => fs.writeFileSync(file(name), '', { flag: 'wx', mode: 0o600 })
const wait = (name, ms = 60000) => waitForFile(file(name), ms)

async function share(enabled) {
  const labels = ['Share this seed', 'Stop sharing this seed']
  const before = labels[enabled ? 0 : 1]
  const after = labels[enabled ? 1 : 0]
  await browser.waitUntil(() => browser.execute(label => {
    const button = [...document.querySelectorAll('button')].find(node => node.textContent.trim() === label)
    if (!button || button.disabled) return false
    button.click()
    return true
  }, before), { interval: 50, timeout: 15000, timeoutMsg: `Could not click ${before}` })
  await browser.waitUntil(() => browser.execute(label => [...document.querySelectorAll('button')]
    .some(node => node.textContent.trim() === label && !node.disabled), after),
  { interval: 50, timeout: 15000, timeoutMsg: `Did not see ${after}` })
}

async function publisher(name) {
  if (!recovering) await announceSeed(name)
  await navigate('/torrents')
  await enableDiscovery('Share public seed availability')
  await share(true)
  signal('publisher-ready')
  if (!withdrawing) return

  for (const point of points) {
    await wait(`${point}.waiting`)
    await share(false)
    if (point !== 'confirmed') await share(true)
    signal(`${point}.release`)
    if (point === 'confirmed') {
      await wait('confirmed.paused')
      await share(true)
    }
    signal(`${point}.shared`)
  }
  await pollStatus(s => s.receiverBytes > 0 && s.receiverBytes < 524288, 30000, 50)
  await share(false)
  await pollStatus(s => !s.sharedSeeds && s.receiverBytes > 0 && s.receiverBytes < 524288, 10000, 50)
  signal('withdrawn-in-flight')
}

async function receiver(name) {
  if (recovering) {
    await navigate('/discover')
    await waitEntryText(name, 'paused')
    const button = await $('button=Try again')
    await button.waitForDisplayed({ timeout: 30000 })
    if (await button.isEnabled()) throw new Error('restored retry enabled before fresh evidence')
  }
  await navigate('/torrents')
  await enableDiscovery('Find peers for trackerless Discover downloads')
  await ensureInboundSeeding()
  await pollStatus(s => s.metadataRoundCompleted && s.verifiedTxids.includes(s.listings[0].txid), 60000)
  await navigate('/discover')
  await waitEntryText(name, 'Verified for lookup')
  const start = recovering ? 'Try again' : 'Add'
  await waitEntryButton(name, start)
  signal('receiver-ready')
  await wait('start')
  await clickEntryButton(await waitEntryButton(name, start), start)
  if (!withdrawing) return

  for (const point of points) {
    await wait(`${point}.paused`)
    await waitEntryButton(name, 'Try again')
    signal(`${point}.ready`)
    await wait(`${point}.retry`)
    await clickEntryButton(await waitEntryButton(name, 'Try again'), 'Try again')
  }
}

async function lockWallet() {
  const lock = await $('[aria-label="Lock Wallet"]')
  await lock.waitForDisplayed({ timeout: 30000 })
  await lock.click()
  await (await $('#card-open')).waitForDisplayed({ timeout: 60000 })
}

async function interruptReceiver(name) {
  if (fault === 'lock') {
    await lockWallet()
    signal('locked')
    await wait('unlock')
    await openTestnetWallet()
    await navigate('/discover')
    await waitEntryText(name, 'paused')
    signal('unlocked')
  } else if (fault === 'coordinator') {
    await clickEntryButton(await waitEntryButton(name, 'Cancel'), 'Cancel')
    await waitEntryText(name, 'paused')
    await clickEntryButton(await waitEntryButton(name, 'Try again'), 'Try again')
    await waitEntryText(name, 'Discovery exchange failed')
    signal('retry-rejected')
  } else if (fault === 'publisher') {
    await waitEntryButton(name, 'Try again')
    signal('publisher-lost')
  }
}

describe('Packaged discovery withdrawal and recovery', () => {
  it(`${role} observes ${fault} ${recovering ? 'recovery' : 'during transfer'}`, async () => {
    if (recovering) await openTestnetWallet()
    else await createTestnetWallet()
    const initial = await pollStatus(s => s.listings?.[0]?.name, 90000)
    const name = initial.listings[0].name
    await wait('opt-in')
    if (role === 'publisher') await publisher(name)
    else await receiver(name)
    if (withdrawing || recovering) {
      const done = await pollStatus(s => s.phase === 'complete' && s.settlementConfirmed, 150000)
      if (!done.receiverExact || !done.receiverSeeding || done.sessionCount !== 1 ||
        done.ledgerEmittedTotal !== (recovering ? 23651 : 24414)) {
        throw new Error('unexpected recovered transfer or payment')
      }
    } else {
      signal(`${role}-armed`)
      await wait('interrupted')
      if (role === 'receiver') await interruptReceiver(name)
    }
    signal(`${role}-observed`)
    await waitProofRelease(90000)
    if (recovering || role !== fault) await lockWallet()
    signal(`${role}-finished`)
  })
})
