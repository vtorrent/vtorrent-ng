/* global describe, it, browser, $ */
describe('vTorrent desktop restart journey', () => {
  it('unlocks the persisted wallet and reaches the dashboard', async () => {
    const openCard = await $('#card-open')
    await openCard.waitForDisplayed({ timeout: 30000 })

    const pass = await $('input[placeholder="Enter your wallet passphrase"]')
    // A real pointer click can be dropped while the webview is still being
    // mapped under Xvfb. Fall back to a DOM click so the journey tests the
    // unlock flow instead of the window-manager timing.
    await openCard.click()
    if (!(await pass.isDisplayed())) {
      await browser.execute(() => {
        document.getElementById('card-open')?.click()
      })
    }
    try {
      await pass.waitForDisplayed({ timeout: 30000 })
    } catch (error) {
      console.log(`restart url: ${await browser.getUrl()}`)
      console.log(`restart source: ${(await browser.getPageSource()).slice(0, 4000)}`)
      await browser.saveScreenshot(
        '/home/pnoch/Development/vtorrent-ng/target/desktop-e2e/restart-failure.png',
      )
      throw error
    }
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
    // The protected Torrent Tools route also proves the unlock survived the
    // navigation and that the new adopt/catalog panels render.
    await browser.execute(() => {
      document.querySelector('a[href="/torrents/tools"]')?.click()
    })
    const catalog = await $('[data-testid="torrent-catalog-panel"]')
    await catalog.waitForDisplayed({ timeout: 30000 })
    const adopt = await $('[data-testid="adopt-torrent-path"]')
    await adopt.waitForDisplayed({ timeout: 30000 })
    console.log('restart journey: persisted wallet unlocked, node syncing, torrent tools reached')
  })
})
