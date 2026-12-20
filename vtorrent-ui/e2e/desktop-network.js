/* global browser, $ */
export async function requireTestnet() {
  const peers = await $('button*=Custom seed peers')
  await peers.waitForDisplayed({
    timeout: 5000,
    timeoutMsg: 'Testnet selection is not visible in the network picker',
  })
  await browser.waitUntil(
    () => browser.execute(() => localStorage.getItem('vtr-network') === 'testnet'),
    { timeout: 5000, timeoutMsg: 'Testnet selection was not saved' },
  )
}

export async function selectTestnetForCreation() {
  const createCard = await $('#card-create')
  await createCard.waitForDisplayed({ timeout: 30000 })
  await createCard.click()

  // The welcome page has the same picker as the creation form.
  await $('#wallet-passphrase').waitForDisplayed({ timeout: 10000 })
  await $('[data-testid="network-testnet"]').click()
  await requireTestnet()
}
