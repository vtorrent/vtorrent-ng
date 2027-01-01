/* global describe, it, browser, $ */
import {
  createTestnetWallet,
  enableDiscovery,
  finishRole,
  fixtureName,
  navigate,
  readStatus,
  signalStage,
  waitProofRelease,
  waitStage,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent coordinator-free neighbor journey', () => {
  it('helps other peers find seeds with its own profile and node', async () => {
    await createTestnetWallet()
    await waitStage('chain.ready', 90000)
    await navigate('/torrents')
    await enableDiscovery('Help other peers find seeds')
    await waitStatus(status => status.settings?.help, 30000,
      'neighbor did not enable help')
    const status = readStatus()
    if (status.settings.find || status.settings.share) {
      throw new Error('neighbor enabled an unrelated discovery role')
    }
    if (!fixtureName) throw new Error('fixture name missing')
    signalStage('neighbor-ready')
    await waitProofRelease(180000)
    await finishRole()
  })
})
