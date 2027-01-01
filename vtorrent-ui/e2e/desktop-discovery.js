/* global browser, $, $$ */
import fs from 'node:fs'
import path from 'node:path'
import { requireTestnet, selectTestnetForCreation } from './desktop-network.js'

export const passphrase = 'discovery-webdriver-pass'
export const statusPath = process.env.VTORRENT_E2E_FIXTURE_STATUS
export const fixtureName = 'desktop-discovery-one.bin'
export const stageDir = process.env.VTORRENT_E2E_STAGE_DIR ||
  path.dirname(path.dirname(statusPath))
export const roundReadyPath = statusPath.replace(/status\.json$/, 'status.round-active')
export const fixtureDir = role => path.join(stageDir, role)
export const barrierPath = (role, name) => path.join(fixtureDir(role), 'barrier', name)
export const signalBarrier = (role, name) => fs.writeFileSync(
  barrierPath(role, name), '', { flag: 'wx', mode: 0o600 })
export const waitBarrier = (role, name, timeout = 60000) =>
  waitForFile(barrierPath(role, name), timeout)
export const stageFile = name => path.join(stageDir, name)
export const signalStage = name => fs.writeFileSync(
  stageFile(name), '', { flag: 'wx', mode: 0o600 })
export const waitStage = (name, timeout = 60000) => waitForFile(stageFile(name), timeout)
export const waitReady = async (timeout = 90000) => {
  await waitStatus(status => status?.available && status?.walletUnlocked &&
    status?.walletAddress && status?.chainHeight >= 3, timeout,
  'app profile did not become ready')
  return readStatus()
}

export function readStatus() {
  try {
    return JSON.parse(fs.readFileSync(statusPath, 'utf8'))
  } catch {
    return null
  }
}

export function sleep(ms) {
  return new Promise(resolve => setTimeout(resolve, ms))
}

export async function pollStatus(predicate, timeout = 30000, interval = 200) {
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    const status = readStatus()
    if (status && predicate(status)) return status
    await sleep(interval)
  }
  throw new Error(`fixture status condition timed out after ${timeout}ms`)
}

export async function waitForFile(path, timeout = 30000) {
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    if (fs.existsSync(path)) return
    await sleep(100)
  }
  throw new Error(`fixture marker did not appear: ${path}`)
}

export async function waitStatus(predicate, timeout, message) {
  await browser.waitUntil(() => {
    const status = readStatus()
    return !!status && predicate(status)
  }, { timeout, timeoutMsg: message })
}

export async function createTestnetWallet() {
  await selectTestnetForCreation()
  await $('#wallet-passphrase').setValue(passphrase)
  await $('#wallet-passphrase-confirm').setValue(passphrase)
  await $('button[type="submit"]').click()
  const statusCard = await $('[data-testid="testnet-status-card"]')
  await statusCard.waitForDisplayed({ timeout: 90000 })
}

export async function openTestnetWallet() {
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
  const statusCard = await $('[data-testid="testnet-status-card"]')
  await statusCard.waitForDisplayed({ timeout: 90000 })
}

export async function announceSeed(name) {
  await navigate('/torrents/tools')
  await (await $('[data-testid="torrent-catalog-panel"]')).waitForDisplayed({ timeout: 30000 })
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
  await (await $('[data-testid="torrent-catalog-preview"]')).waitForDisplayed({ timeout: 30000 })
  await $('[data-testid="torrent-catalog-passphrase"]').setValue(passphrase)
  await $('[data-testid="torrent-catalog-announce"]').click()
  await (await $('[data-testid="torrent-catalog-result"]')).waitForDisplayed({ timeout: 30000 })
  await waitStatus(status => status.listing?.infoHash &&
    status.seeds?.some(seed => seed.listing?.infoHash === status.listing.infoHash &&
      seed.listing?.txid), 60000,
  'announcement was not mined into the shared fixture chain')
}

export async function waitFixtureReady() {
  await waitStatus(status => ['ready', 'active', 'error'].includes(status.phase),
    30000, 'fixture did not start cleanly')
  const initial = readStatus()
  if (initial.error) throw new Error(`fixture error: ${initial.error}`)
  return initial
}

export async function navigate(path) {
  await browser.execute(link => document.querySelector(`a[href="${link}"]`)?.click(), path)
}

export async function textOf(element) {
  return (await browser.execute(node => node?.textContent ?? '', element)).trim()
}

export async function waitDiscoveryIdle() {
  await browser.waitUntil(() => browser.execute(() => {
    const fieldset = [...document.querySelectorAll('fieldset')]
      .find(node => node.textContent.includes('Experimental discovery'))
    const select = fieldset?.querySelector('select')
    return !!fieldset && !fieldset.disabled && !!select && !select.disabled
  }), { timeout: 30000, timeoutMsg: 'discovery settings did not become ready' })
}

export async function waitTorrentSettingsIdle() {
  await browser.waitUntil(() => browser.execute(() => {
    const save = document.querySelector('[data-testid="torrent-settings-save"]')
    return !!save && !save.disabled
  }), { timeout: 30000, timeoutMsg: 'torrent settings did not become ready' })
}

export async function enableDiscovery(labelText) {
  await waitDiscoveryIdle()
  await browser.waitUntil(async () => browser.execute(text => {
    const label = [...document.querySelectorAll('label')].find(node => node.textContent.includes(text))
    const input = label?.querySelector('input[type="checkbox"]')
    return !!input && !input.disabled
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

export async function ensureInboundSeeding() {
  const toggle = await $('[data-testid="torrent-seeding-toggle"]')
  await toggle.waitForDisplayed({ timeout: 30000 })
  await browser.waitUntil(() => browser.execute(() => {
    const button = document.querySelector('[data-testid="torrent-seeding-toggle"]')
    return !!button && !button.disabled &&
      /Enable inbound seeding|Disable inbound seeding/.test(button.textContent || '')
  }), { timeout: 30000, timeoutMsg: 'inbound seeding control did not settle' })
  const label = await textOf(toggle)
  if (label.includes('Enable inbound seeding')) {
    await browser.execute(() => {
      document.querySelector('[data-testid="torrent-seeding-toggle"]')?.click()
    })
  }
  await browser.waitUntil(async () => {
    const current = await textOf(toggle)
    return current.includes('Disable inbound seeding')
  }, { timeout: 30000, timeoutMsg: 'inbound seeding did not enable' })
}

export async function findEntry(name) {
  const entries = await $$('[data-testid="discover-entry"]')
  for (const entry of entries) {
    const text = await textOf(entry)
    if (text.includes(name)) return entry
  }
  return null
}

export async function waitEntryText(name, text, timeout = 30000) {
  await browser.waitUntil(async () => {
    const entry = await findEntry(name)
    return !!entry && (await textOf(entry)).includes(text)
  }, { timeout, timeoutMsg: `entry ${name} did not show ${text}` })
}

export async function waitEntryButton(name, label, timeout = 30000) {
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

export async function clickEntryButton(entry, label) {
  const ok = await browser.execute((node, text) => {
    const button = [...node.querySelectorAll('button')].find(item => item.textContent.trim() === text)
    if (!button || button.disabled) return false
    button.click()
    return true
  }, entry, label)
  if (!ok) throw new Error(`enabled button not found: ${label}`)
}

export async function setDiscoveryKib(value) {
  await waitDiscoveryIdle()
  const changed = await browser.execute(kib => {
    const label = [...document.querySelectorAll('label')]
      .find(node => node.textContent.includes('Additional discovery traffic'))
    const select = label?.querySelector('select')
    if (!select || select.disabled) return false
    const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set
    setter.call(select, String(kib))
    select.dispatchEvent(new Event('change', { bubbles: true }))
    return true
  }, value)
  if (!changed) throw new Error('discovery traffic select not found')
}

export async function waitTrackerReview() {
  await browser.waitUntil(() => browser.execute(() => {
    const input = document.querySelector('input[placeholder="https://tracker.example/announce"]')
    return !!input && document.body.textContent.includes('Add without tracker')
  }), { timeout: 30000, timeoutMsg: 'tracker review did not open' })
}

export async function lockWallet() {
  const lock = await $('[aria-label="Lock Wallet"]')
  await lock.waitForDisplayed({ timeout: 30000 })
  await lock.click()
  await (await $('#card-open')).waitForDisplayed({ timeout: 60000 })
}

export async function finishRole() {
  await lockWallet()
  const role = process.env.VTORRENT_E2E_ROLE
  if (role) signalStage(role + '-finished')
}

export async function waitProofRelease(timeout = 60000) {
  const path = process.env.VTORRENT_E2E_PROOF_RELEASE
  if (!path) return
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    if (fs.existsSync(path)) return
    await sleep(100)
  }
  throw new Error('multi-process proof release did not arrive')
}
