/* global browser, $ */
function selectedTestnet() {
  return browser.execute(() => {
    const button = document.querySelector('[data-testid="network-testnet"]')
    return button?.getAttribute('aria-pressed') === 'true'
      && localStorage.getItem('vtr-network') === 'testnet'
  })
}

export async function requireTestnet() {
  const testnet = await $('[data-testid="network-testnet"]')
  await testnet.waitForDisplayed({
    timeout: 5000,
    timeoutMsg: 'Testnet selection is not visible in the network picker',
  })
  await browser.waitUntil(
    () => selectedTestnet(),
    { timeout: 5000, timeoutMsg: 'Testnet selection was not saved' },
  )
  const peers = await $('button*=Custom seed peers')
  await peers.waitForDisplayed({
    timeout: 5000,
    timeoutMsg: 'Testnet selection is not visible in the network picker',
  })
}

export async function selectTestnetForCreation() {
  const createCard = await $('#card-create')
  await createCard.waitForDisplayed({ timeout: 30000 })
  try {
    await createCard.click()
  } catch {
    /* fall back to the DOM click below */
  }

  // The welcome page has the same picker as the creation form. As with the
  // open-wallet card, a real click can be dropped while WebKit is mapping the
  // window, so fall back to a DOM click before proceeding.
  const passphrase = await $('#wallet-passphrase')
  try {
    await passphrase.waitForDisplayed({ timeout: 1500 })
  } catch {
    await browser.execute(() => {
      document.getElementById('card-create')?.click()
    })
  }
  await passphrase.waitForDisplayed({ timeout: 10000 })

  const testnet = await $('[data-testid="network-testnet"]')
  await testnet.waitForDisplayed({ timeout: 5000 })
  try {
    await testnet.click()
  } catch {
    /* fall back to the DOM click below */
  }
  try {
    await browser.waitUntil(() => selectedTestnet(), { timeout: 1000 })
  } catch {
    await browser.execute(() => {
      document.querySelector('[data-testid="network-testnet"]')?.click()
    })
  }
  await requireTestnet()
  await $('#wallet-passphrase-confirm').waitForDisplayed({ timeout: 5000 })
}
