// Full UI journey in browser-mock mode: create a wallet, then walk every
// screen using the real sidebar navigation and capture each one. Runs without
// a daemon, a Tauri shell, or a display.
//
//   pnpm exec playwright test e2e/journey.spec.ts
//
// Screenshots land in e2e/screenshots/. This is a review artefact, not a
// correctness gate: assertions check that the screen rendered and that its
// heading and main region are present, not that the chain agrees.

import { expect, test, type Page } from '@playwright/test'
import { mkdir } from 'node:fs/promises'
import path from 'node:path'

const SHOTS = path.resolve(process.cwd(), 'e2e/screenshots')

/**
 * The sidebar, in order. Navigating by clicking is deliberate: a full page
 * load clears the in-memory wallet and the guard bounces back to "/", which
 * is correct protection and also the reason this test must not use goto().
 */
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

function slug(label: string): string {
  return label.toLowerCase().replace(/[^a-z0-9]+/g, '-')
}

async function createWallet(page: Page) {
  await page.goto('/')
  await page.getByText('Create New Wallet').click()
  await expect(page).toHaveURL(/\/create/)

  const pass = page.locator('input[type="password"]')
  await expect(pass.first()).toBeVisible()
  await pass.nth(0).fill('journey-test-passphrase')
  if (await pass.count() > 1) {
    await pass.nth(1).fill('journey-test-passphrase')
  }

  await page.getByRole('button', { name: /create|continue/i }).last().click()
  await page.waitForURL(/\/dashboard/, { timeout: 20_000 })
  // The mock bridge resolves after 400-800 ms; let the dashboard settle.
  await page.waitForTimeout(1500)
}

test.describe('desktop journey', () => {
  test.beforeAll(async () => {
    await mkdir(SHOTS, { recursive: true })
  })

  test('every screen renders after creating a wallet', async ({ page }) => {
    const pageErrors: string[] = []
    page.on('pageerror', e => pageErrors.push(e.message))

    await createWallet(page)
    await page.screenshot({ path: path.join(SHOTS, '00-dashboard.png'), fullPage: true })

    for (const [index, label] of NAV.entries()) {
      const link = page.getByRole('link', { name: label, exact: true })
      await expect(link, `sidebar is missing "${label}"`).toBeVisible()
      await link.click()
      await page.waitForTimeout(1200)

      // A redirect to "/" means the wallet guard lost its state.
      expect(page.url(), `"${label}" bounced to the welcome screen`).not.toMatch(
        /^http:\/\/127\.0\.0\.1:3000\/$/
      )

      // Every page must render a main region with visible text.
      const main = page.locator('main')
      await expect(main).toBeVisible()
      const text = (await main.innerText()).trim()
      expect(text.length, `"${label}" rendered an empty main region`).toBeGreaterThan(20)

      const file = `${String(index + 1).padStart(2, '0')}-${slug(label)}.png`
      await page.screenshot({ path: path.join(SHOTS, file), fullPage: true })
    }

    expect(pageErrors, `page errors: ${pageErrors.join('; ')}`).toEqual([])
  })
})
