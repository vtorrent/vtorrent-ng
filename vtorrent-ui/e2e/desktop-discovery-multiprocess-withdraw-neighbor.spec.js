/* global describe, it, browser */
import {
  createTestnetWallet,
  enableDiscovery,
  finishRole,
  navigate,
  signalStage,
  waitProofRelease,
  waitStage,
  waitStatus,
} from './desktop-discovery.js'

describe('vTorrent coordinator-free withdrawal neighbor journey', () => {
  it('keeps only help enabled during the withdrawal proof', async () => {
    await createTestnetWallet()
    await waitStage('chain.ready', 90000)
    await navigate('/torrents')
    await enableDiscovery('Help other peers find seeds')
    await waitStatus(status => status.settings?.help, 30000,
      'neighbor did not enable help')
    signalStage('neighbor-ready')
    await waitProofRelease(90000)
    await finishRole()
  })
})
