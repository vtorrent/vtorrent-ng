/* global describe, it */
import {
  clickEntryButton,
  createTestnetWallet,
  enableDiscovery,
  findEntry,
  navigate,
  pollStatus,
  readStatus,
  sleep,
  waitEntryText,
  waitFixtureReady,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent installed discovery crash journey', () => {
  it('hard-kills the app mid-transfer after verified add', async () => {
    await createTestnetWallet()
    const initial = await waitFixtureReady()
    const name = initial.expectedFile
    await navigate('/torrents')
    await enableDiscovery('Find peers for trackerless Discover downloads')
    await navigate('/discover')
    await waitStatus(status => status.roundDone && status.verifiedTxids.length > 0,
      30000, 'crash fixture metadata round did not verify')
    await waitEntryText(name, 'Verified for lookup')
    const entry = await findEntry(name)
    await clickEntryButton(entry, 'Add')
    const crashed = await pollStatus(status => status.phase === 'crashed' && status.crashed, 30000)
    await sleep(500)
    if (crashed.downloadFileBytes === 0 || !crashed.receiverSessionId) {
      throw new Error('fixture crashed before any verified transfer progress')
    }
    console.log(`installed crash fixture aborted at ${crashed.downloadFileBytes} bytes`)
  })
})
