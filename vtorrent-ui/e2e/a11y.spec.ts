// Accessibility smoke checks across every screen. Not a substitute for a full
// audit: it catches the failures that are mechanical and unambiguous — an icon
// button with no name, a link with no text, an image with no alt.
//
//   pnpm exec playwright test e2e/a11y.spec.ts
//
// Runs against the browser mock, the same way the journey spec does.

import { expect, test, type Page } from '@playwright/test'

const NAV = [
  'Dashboard',
  'Activity',
  'Bitcoin',
  'Claim VTR',
  'Staking',
  'Torrents',
  'Earnings',
  'P2P Trade',
  'Governance',
  'Security',
  'Settings',
]

async function createWallet(page: Page) {
  await page.goto('/')
  await page.getByText('Create New Wallet').click()
  const pass = page.locator('input[type="password"]')
  await expect(pass.first()).toBeVisible()
  await pass.nth(0).fill('a11y-test-passphrase')
  if (await pass.count() > 1) await pass.nth(1).fill('a11y-test-passphrase')
  await page.getByRole('button', { name: /create|continue/i }).last().click()
  await page.waitForURL(/\/dashboard/, { timeout: 20_000 })
  await page.waitForTimeout(1200)
}

async function assertAccessibleNames(page: Page, screen: string) {
  const buttons = page.locator('button:visible')
  for (let i = 0; i < await buttons.count(); i++) {
    await expect(
      buttons.nth(i),
      `${screen}: button ${i} has no accessible name`
    ).toHaveAccessibleName(/\S+/)
  }

  const links = page.locator('a:visible')
  for (let i = 0; i < await links.count(); i++) {
    await expect(
      links.nth(i),
      `${screen}: link ${i} has no accessible name`
    ).toHaveAccessibleName(/\S+/)
  }

  const images = page.locator('img:visible')
  for (let i = 0; i < await images.count(); i++) {
    const alt = await images.nth(i).getAttribute('alt')
    expect(alt, `${screen}: image ${i} has no alt attribute`).not.toBeNull()
  }

  // A screen with almost no named controls would make this test vacuous.
  expect(
    await buttons.count(),
    `${screen}: too few buttons to be a meaningful check`
  ).toBeGreaterThanOrEqual(3)
  expect(
    await links.count(),
    `${screen}: too few links to be a meaningful check`
  ).toBeGreaterThanOrEqual(3)
}

test('every screen exposes names for its controls', async ({ page }) => {
  const pageErrors: string[] = []
  page.on('pageerror', e => pageErrors.push(e.message))

  await createWallet(page)
  await assertAccessibleNames(page, 'Dashboard')

  for (const label of NAV) {
    const link = page.getByRole('link', { name: label, exact: true })
    await expect(link, `sidebar is missing "${label}"`).toBeVisible()
    await link.click()
    await page.waitForTimeout(1000)
    await assertAccessibleNames(page, label)
  }

  expect(pageErrors, `page errors: ${pageErrors.join('; ')}`).toEqual([])
})
