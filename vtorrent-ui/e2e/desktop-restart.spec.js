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

  it('keeps the selected Discover category legible in the native dropdown', async () => {
    await browser.execute(() => document.querySelector('a[href="/discover"]').click())
    const category = await $('[data-testid="discover-category"]')
    await category.waitForDisplayed()

    // WebKitGTK can paint native controls over the computed background color.
    const png = await browser.takeElementScreenshot(category.elementId)
    const contrast = await browser.execute(async (image) => {
      const img = new Image()
      img.src = `data:image/png;base64,${image}`
      await img.decode()
      const canvas = document.createElement('canvas')
      canvas.width = img.width
      canvas.height = img.height
      const ctx = canvas.getContext('2d')
      ctx.drawImage(img, 0, 0)
      // Sample the label area, excluding the border and dropdown arrow.
      const { data } = ctx.getImageData(
        img.width * 0.1, img.height * 0.25, img.width * 0.55, img.height * 0.5,
      )
      const linear = (channel) => {
        const v = channel / 255
        return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4
      }
      const luminances = []
      for (let i = 0; i < data.length; i += 4) {
        luminances.push(
          0.2126 * linear(data[i]) + 0.7152 * linear(data[i + 1]) + 0.0722 * linear(data[i + 2]),
        )
      }
      // Require at least ten pixels of ink so a stray pixel cannot pass the test.
      luminances.sort((a, b) => a - b)
      return (luminances.at(-10) + 0.05) / (luminances[9] + 0.05)
    }, png)
    if (!(contrast >= 4.5)) {
      throw new Error(`Discover category contrast: ${contrast}:1, expected at least 4.5:1`)
    }
  })
})
