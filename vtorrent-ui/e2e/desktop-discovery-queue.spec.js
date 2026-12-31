/* global describe, it, browser, $ */
import {
  clickEntryButton,
  createTestnetWallet,
  enableDiscovery,
  findEntry,
  navigate,
  readStatus,
  setDiscoveryKib,
  sleep,
  waitEntryText,
  waitFixtureReady,
  waitStatus,
  waitTorrentSettingsIdle,
} from './desktop-discovery.js'

describe('vTorrent installed discovery queue and limits journey', () => {
  it('reports capped discovery rates, queues a second add and locks the wallet', async () => {
    await createTestnetWallet()
    const initial = await waitFixtureReady()
    const names = initial.listings.map(row => row.name)
    if (names.length !== 2) throw new Error('queue fixture did not publish two listings')
    await navigate('/torrents')
    await (await $('[data-testid="torrent-seeding-toggle"]')).waitForDisplayed({ timeout: 30000 })

    for (const kib of [1, 8, 32]) {
      await setDiscoveryKib(kib)
      await waitStatus(status => status.settingsKib === kib &&
        status.effectiveDownloadRate === kib * 1024 &&
        status.effectiveUploadRate === kib * 1024, 30000, `discovery rate ${kib} KiB/s not reported`)
    }
    await $('[data-testid="torrent-download-limit"]').setValue('1')
    await $('[data-testid="torrent-upload-limit"]').setValue('1')
    await $('[data-testid="torrent-settings-save"]').click()
    await waitStatus(status => status.settingsKib === 32 &&
      status.effectiveDownloadRate === 1024 &&
      status.effectiveUploadRate === 1024, 30000, 'finite torrent limits did not cap discovery rates')
    await waitTorrentSettingsIdle()
    await $('[data-testid="torrent-download-limit"]').setValue('0')
    await $('[data-testid="torrent-upload-limit"]').setValue('0')
    await $('[data-testid="torrent-settings-save"]').click()
    await waitStatus(status => status.effectiveDownloadRate === 32768 &&
      status.effectiveUploadRate === 32768, 30000, 'zero torrent limits did not restore discovery cap')
    await waitTorrentSettingsIdle()

    await enableDiscovery('Find peers for trackerless Discover downloads')
    await navigate('/discover')
    await waitStatus(status => status.roundDone && status.verifiedTxids.length === 2,
      30000, 'queue metadata round did not verify both listings')
    await waitEntryText(names[0], 'Verified for lookup')
    await waitEntryText(names[1], 'Verified for lookup')
    const first = await findEntry(names[0])
    await clickEntryButton(first, 'Add')
    await waitStatus(status => status.sessions?.some(row => row.bytes > 0),
      30000, 'first queue transfer did not start')
    const second = await findEntry(names[1])
    await clickEntryButton(second, 'Add')
    await waitStatus(status => status.sessions?.length === 2 &&
      status.sessions.some(row => row.state === 'waiting' && row.bytes === 0),
      30000, 'second verified add did not remain queued')
    await waitEntryText(names[1], 'queued')
    const queued = readStatus()
    if (!queued.sessions.some(row => row.state === 'waiting' && row.bytes === 0)) {
      throw new Error('queued session was not blocked behind the single slot')
    }
    const lock = await $('[aria-label="Lock Wallet"]')
    await lock.waitForDisplayed({ timeout: 30000 })
    await lock.click()
    await (await $('#card-open')).waitForDisplayed({ timeout: 60000 })
    await sleep(500)
    const after = readStatus()
    if (after.sessions.length !== 2 || after.sessions.filter(row => row.state === 'waiting' && row.bytes === 0).length !== 1) {
      throw new Error(`wallet lock changed queued state unexpectedly: ${JSON.stringify(after.sessions)}`)
    }
    console.log(`installed queue preserved ${after.sessions.length} sessions across wallet lock`)
  })
})
