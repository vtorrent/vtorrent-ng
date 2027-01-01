/* global describe, it, browser, $ */
import {
  announceSeed, clickEntryButton, createTestnetWallet, enableDiscovery, ensureInboundSeeding,
  finishRole, fixtureName, lockWallet, navigate, openTestnetWallet, pollStatus,
  signalBarrier, signalStage, waitBarrier, waitEntryButton, waitEntryText,
  waitProofRelease, waitStage, waitStatus,
} from './desktop-discovery.js'

const role = process.env.VTORRENT_E2E_ROLE
const fault = process.env.VTORRENT_E2E_FAULT
const recovering = process.env.VTORRENT_E2E_STAGE === 'recover'
const points = ['forward', 'dispatch', 'candidate', 'confirmed', 'fallback', 'payload']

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

async function publisher() {
  await waitStage('listing.ready', 90000)
  await waitStatus(status => status.listing?.infoHash, 30000, 'publisher listing is unavailable')
  if (!recovering) await announceSeed(fixtureName)
  await navigate('/torrents')
  await enableDiscovery('Share public seed availability')
  const ready = await $('button=Share this seed')
  await ready.waitForDisplayed({ timeout: 30000 })
  await share(true)
  signalStage('publisher-ready')
  if (!recovering && fault === 'consent') {
    for (const point of points) {
      const target = point === 'forward' ? 'neighbor' : point === 'dispatch' ? 'publisher' : 'receiver'
      await waitBarrier(target, point + '.waiting', 90000)
      await share(false)
      if (point === 'forward') {
        signalBarrier('neighbor', 'forward.release')
        await waitStage('forward.paused', 90000)
        await share(true)
        signalStage('forward.shared')
      } else if (point === 'confirmed') {
        signalBarrier('receiver', 'confirmed.release')
        await waitStage('confirmed.paused', 90000)
        await share(true)
        signalStage('confirmed.shared')
      } else {
        await share(true)
        signalBarrier(target, point + '.release')
        await waitStage(point + '.paused', 90000)
        signalStage(point + '.shared')
      }
      await waitStage(point + '.checked', 90000)
      signalStage(point + '.retry')
    }
    await pollStatus(status => status.sessions?.some(session =>
      session.bytesUploaded > 0 && session.bytesUploaded < 524288), 90000, 100)
    await share(false)
    await pollStatus(status => status.seeds?.every(seed => !seed.enabled), 30000, 100)
    signalStage('withdrawn-in-flight')
  }
  await waitProofRelease(180000)
  await finishRole()
}

async function neighbor() {
  await waitStage('chain.ready', 90000)
  await navigate('/torrents')
  await enableDiscovery('Help other peers find seeds')
  await waitStatus(status => status.settings?.help, 30000, 'neighbor did not enable help')
  signalStage('neighbor-ready')
  await waitProofRelease(180000)
  await finishRole()
}

async function receiver() {
  await waitStage('chain.ready', 90000)
  if (recovering) {
    await navigate('/discover')
    await waitEntryText(fixtureName, 'paused', 30000)
    const button = await $('button=Try again')
    await button.waitForDisplayed({ timeout: 30000 })
    if (await button.isEnabled()) throw new Error('restored retry enabled before fresh evidence')
  }
  await navigate('/torrents')
  await enableDiscovery('Find peers for trackerless Discover downloads')
  await ensureInboundSeeding()
  await waitStatus(status => status.inboundSeeding, 30000,
    'receiver did not enable inbound seeding')
  signalStage('receiver-ready')

  if (!recovering && fault === 'neighbor') {
    await pollStatus(status => status.roundDone && status.verified?.length > 0, 90000, 100)
    await navigate('/discover')
    await waitEntryText(fixtureName, 'Verified for lookup', 30000)
    await waitStage('neighbor-killed', 60000)
    const entry = await waitEntryButton(fixtureName, 'Add', 30000)
    await clickEntryButton(entry, 'Add')
    await waitEntryButton(fixtureName, 'Try again', 60000)
    signalStage('receiver-failed')
    await waitProofRelease(180000)
    await finishRole()
    return
  }

  await pollStatus(status => status.roundDone && status.verified?.some(row => row.infoHash), 90000, 100)
  await navigate('/discover')
  await waitEntryText(fixtureName, 'Verified for lookup', 30000)
  const start = recovering ? 'Try again' : 'Add'
  const entry = await waitEntryButton(fixtureName, start, 30000)
  await clickEntryButton(entry, start)
  signalStage('receiver-added')
  if (recovering) signalStage('receiver-retry-clicked')
  if (!recovering && fault === 'consent') {
    for (const point of points) {
      await waitEntryButton(fixtureName, 'Try again', 90000)
      signalStage(point + '.paused')
      await waitStage(point + '.retry', 90000)
      const retry = await waitEntryButton(fixtureName, 'Try again', 30000)
      await clickEntryButton(retry, 'Try again')
    }
  }
  if (!recovering && fault === 'lock') {
    await waitStage('lock-wallet', 90000)
    await lockWallet()
    signalStage('locked')
    await waitStage('unlock', 90000)
    await openTestnetWallet()
    await navigate('/discover')
    await waitEntryText(fixtureName, 'paused', 30000)
    signalStage('unlocked')
  }
  await waitProofRelease(180000)
  await finishRole()
}

describe('Packaged coordinator-free discovery withdrawal and recovery', () => {
  it(`${role} observes ${fault} ${recovering ? 'recovery' : 'run'}`, async () => {
    if (recovering) await openTestnetWallet()
    else await createTestnetWallet()
    if (role === 'publisher') await publisher()
    else if (role === 'neighbor') await neighbor()
    else await receiver()
  })
})
