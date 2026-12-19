import { expect, type Page } from '@playwright/test'

export const PUBLIC = ['/', '/create', '/import', '/restore']

export const NAV = [
  'Dashboard',
  'Activity',
  'Bitcoin',
  'Claim VTR',
  'Staking',
  'Discover',
  'Torrents',
  'Torrent Tools',
  'Earnings',
  'Chat',
  'P2P Trade',
  'Governance',
  'Security',
  'Settings',
]

export async function createAddressChoices(page: Page) {
  const newAddress = page.getByRole('button', { name: 'New Address' })
  const addresses = page.getByRole('button', { name: /^Copy address / })
  await newAddress.click()
  await expect(addresses).toHaveCount(1)
  await newAddress.click()
  await expect(addresses).toHaveCount(2)
}

export async function openClaimReview(page: Page) {
  await page.route('**/api/v1/claim/check', route => route.fulfill({
    json: { address: 'test-address', claimable_satoshis: 1, already_claimed: false },
  }))
  await page.getByLabel('Legacy VTR Address').fill('test-address')
  await page.getByRole('button', { name: 'Check Balance' }).click()
  await page.getByRole('button', { name: 'Proceed to Claim' }).click()
  await expect(page.getByRole('button', { name: 'Submit Claim' })).toBeDisabled()
  await expect(page.getByRole('combobox', { name: /Recipient Address/ })).toBeVisible()
}
