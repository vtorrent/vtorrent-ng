// Horizontal layout bounds at the narrow exploratory width, the minimum
// desktop width and the standard desktop width, in both themes.
//
//   pnpm exec playwright test e2e/layout.spec.ts

import { expect, test, type Page } from '@playwright/test'
import { NAV, PUBLIC } from './screens'

async function createWallet(page: Page) {
  await page.goto('/')
  await page.getByText('Create New Wallet').click()
  const pass = page.locator('input[type="password"]')
  await expect(pass.first()).toBeVisible()
  await pass.nth(0).fill('layout-test-passphrase')
  if (await pass.count() > 1) await pass.nth(1).fill('layout-test-passphrase')
  await page.getByRole('button', { name: /create|continue/i }).last().click()
  await page.waitForURL(/\/dashboard/, { timeout: 20_000 })
  await page.waitForTimeout(800)
}

async function expectNoOverflow(page: Page, screen: string) {
  const bounds = await page.evaluate(() => {
    const main = document.querySelector('main')
    const root = document.documentElement
    return {
      width: window.innerWidth,
      body: Math.max(
        root.scrollWidth - root.clientWidth,
        document.body.scrollWidth - document.body.clientWidth,
      ),
      main: main ? main.scrollWidth - main.clientWidth : 0,
    }
  })
  expect(bounds.body, `${screen} overflows the viewport at ${bounds.width}px`).toBeLessThanOrEqual(0)
  expect(bounds.main, `${screen} overflows the main region at ${bounds.width}px`).toBeLessThanOrEqual(0)
}

for (const theme of ['legacy', 'modern'] as const) {
  test(`screens fit without horizontal overflow (${theme} theme)`, async ({ page }) => {
    test.setTimeout(90_000)
    await page.addInitScript((name) => {
      try {
        window.localStorage.setItem('vtr-theme', name)
      } catch {
        /* storage unavailable */
      }
    }, theme)

    for (const width of [375, 900, 1200] as const) {
      await page.setViewportSize({ width, height: 850 })
      for (const route of PUBLIC) {
        await page.goto(route)
        await page.waitForTimeout(250)
        await expectNoOverflow(page, `${route} (${theme})`)
      }
    }

    await page.setViewportSize({ width: 375, height: 850 })
    await page.goto('/')
    await createWallet(page)
    for (const label of NAV) {
      const link = page.getByRole('link', { name: label, exact: true })
      await link.click()
      await page.waitForTimeout(450)
      await expectNoOverflow(page, `${label} 375 (${theme})`)
    }

    for (const width of [900, 1200] as const) {
      await page.setViewportSize({ width, height: 850 })
      for (const label of NAV) {
        const link = page.getByRole('link', { name: label, exact: true })
        await link.click()
        await page.waitForTimeout(450)
        await expectNoOverflow(page, `${label} ${width} (${theme})`)
      }
    }
  })
}
