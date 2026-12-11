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
    const claimed = await result.isDisplayed()
    const shown = claimed ? result : error
    // WebKitWebDriver's getText() can return a non-string for this element;
    // read textContent directly so the claim is both asserted and logged.
    const text = (await browser.execute(
      el => (el && el.textContent ? el.textContent : ''),
      shown,
    )).trim()
    if (!claimed) {
      // The public faucet keeps a per-IP cap/cooldown, and its producer can be
      // replaying after an image upgrade. A repeat journey from the same host
      // must still exercise the error path; a rate limit or an unavailable
      // faucet is an environment condition, while the paid path has its own
      // on-chain claim. Any other error fails the journey.
      if (
        !/cooldown|per-IP cap|global limit|unavailable|502|503|bad gateway|connection refused|timed out|failed to fetch|error sending request/i.test(
          text,
        )
      ) {
        throw new Error(`desktop faucet failed: ${text}`)
      }
      console.log(`desktop faucet result: ${text}`)
      return
    }
    if (!/^Claimed .+ · txid [0-9a-f]{64} · block \d+$/.test(text)) {
      throw new Error(`unexpected desktop faucet result: ${text}`)
    }
    console.log(`desktop faucet result: ${text}`)
  })
})
