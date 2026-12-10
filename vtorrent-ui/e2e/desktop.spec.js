/* global describe, it, browser, $ */
describe('vTorrent desktop testnet journey', () => {
  it('creates a wallet and drives the faucet button', async () => {
    const createCard = await $('#card-create')
    try {
      await createCard.waitForDisplayed({ timeout: 30000 })
    } catch (error) {
      console.log(`title: ${await browser.getTitle()}`)
      console.log(`url: ${await browser.getUrl()}`)
      console.log(`source: ${(await browser.getPageSource()).slice(0, 1200)}`)
      await browser.saveScreenshot(
        '/home/pnoch/Development/vtorrent-ng/target/desktop-e2e/failure.png',
      )
      throw error
    }
    await createCard.click()

    const testnet = await $('[data-testid="network-testnet"]')
    await testnet.waitForDisplayed({ timeout: 10000 })
    await testnet.click()

    await $('#wallet-passphrase').setValue('journey-webdriver-pass')
    await $('#wallet-passphrase-confirm').setValue('journey-webdriver-pass')
    await $('button[type="submit"]').click()

    const statusCard = await $('[data-testid="testnet-status-card"]')
    await statusCard.waitForDisplayed({ timeout: 90000 })

    try {
      await browser.waitUntil(async () => {
        const text = await statusCard.getText()
        const match = text.match(/height (\d+)/)
        return match ? Number(match[1]) > 100 : false
      }, {
        timeout: 120000,
        timeoutMsg: 'desktop node did not advance past height 1',
      })
    } catch (error) {
      console.log(`status: ${await statusCard.getText()}`)
      await browser.saveScreenshot(
        '/home/pnoch/Development/vtorrent-ng/target/desktop-e2e/failure-sync.png',
      )
      throw error
    }

    const claim = await $('[data-testid="testnet-faucet-claim"]')
    await claim.waitForEnabled({ timeout: 90000 })
    await claim.click()

    const result = await $('[data-testid="testnet-faucet-result"]')
    const error = await $('[data-testid="testnet-faucet-error"]')
    await browser.waitUntil(
      async () => (await result.isDisplayed()) || (await error.isDisplayed()),
      {
        timeout: 90000,
        timeoutMsg: 'faucet result or error did not appear',
      },
    )
    const text = (await result.isDisplayed())
      ? await result.getText()
      : await error.getText()
    console.log(`desktop faucet result: ${text}`)
  })
})
