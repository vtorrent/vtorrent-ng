/* global describe, it, browser, $ */
describe('vTorrent desktop restart journey', () => {
  it('unlocks the persisted wallet and reaches the dashboard', async () => {
    const openCard = await $('#card-open')
    await openCard.waitForDisplayed({ timeout: 30000 })
    await openCard.click()

    const pass = await $('input[placeholder="Enter your wallet passphrase"]')
    await pass.waitForDisplayed({ timeout: 30000 })
    await pass.setValue('journey-webdriver-pass')
    await $('button[type="submit"]').click()

    const statusCard = await $('[data-testid="testnet-status-card"]')
    await statusCard.waitForDisplayed({ timeout: 90000 })
    await browser.waitUntil(async () => {
      const text = await statusCard.getText()
      const match = text.match(/height (\d+)/)
      return match ? Number(match[1]) > 1 : false
    }, {
      timeout: 120000,
      timeoutMsg: 'restarted desktop node did not advance past height 1',
    })
    console.log('restart journey: persisted wallet unlocked, node syncing, dashboard reached')
  })
})
