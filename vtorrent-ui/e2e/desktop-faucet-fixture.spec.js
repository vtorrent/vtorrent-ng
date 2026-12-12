/* global describe, it, browser, $ */
describe('vTorrent desktop faucet fixture', () => {
  it('claims from the deterministic local fixture', async () => {
    const createCard = await $('#card-create')
    await createCard.waitForDisplayed({ timeout: 30000 })
    await createCard.click()

    const testnet = await $('[data-testid="network-testnet"]')
    await testnet.waitForDisplayed({ timeout: 10000 })
    await testnet.click()

    await $('#wallet-passphrase').setValue('journey-webdriver-pass')
    await $('#wallet-passphrase-confirm').setValue('journey-webdriver-pass')
    await $('button[type="submit"]').click()

    const statusCard = await $('[data-testid="testnet-status-card"]')
    await statusCard.waitForDisplayed({ timeout: 90000 })

    const claim = await $('[data-testid="testnet-faucet-claim"]')
    await claim.waitForEnabled({ timeout: 90000 })
    await claim.click()

    const result = await $('[data-testid="testnet-faucet-result"]')
    await result.waitForDisplayed({ timeout: 30000 })
    const text = (await browser.execute(
      el => (el && el.textContent ? el.textContent : ''),
      result,
    )).trim()
    const expected =
      'Claimed 100 VTR · txid ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff · block 1'
    if (text !== expected) {
      throw new Error(`unexpected fixture claim: ${text}`)
    }
    console.log(`desktop faucet fixture result: ${text}`)
  })
})
