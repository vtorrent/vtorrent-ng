// Accessibility scan with axe-core across every screen.
//
// Complements a11y.spec.ts: that test checks the mechanical things (names, alt
// text); axe checks contrast, roles, labels, and structure. It runs against the
// browser mock so no daemon or display is needed.
//
//   pnpm exec playwright test e2e/axe.spec.ts
//
// Fails on `serious` and `critical` findings and on unresolved `color-contrast`
// incomplete results. Other `moderate`/`minor` findings are printed but not
// gated, so the suite reports rather than blocks on judgement calls.

import { expect, test, type Page } from '@playwright/test'
import AxeBuilder from '@axe-core/playwright'
import { NAV, PUBLIC } from './screens'

async function createWallet(page: Page) {
  await page.goto('/')
  await page.getByText('Create New Wallet').click()
  const pass = page.locator('input[type="password"]')
  await expect(pass.first()).toBeVisible()
  await pass.nth(0).fill('axe-test-passphrase')
  if (await pass.count() > 1) await pass.nth(1).fill('axe-test-passphrase')
  await page.getByRole('button', { name: /create|continue/i }).last().click()
  await page.waitForURL(/\/dashboard/, { timeout: 20_000 })
  await page.waitForTimeout(1200)
}

async function scan(page: Page, screen: string) {
  const results = await new AxeBuilder({ page })
    .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa'])
    .analyze()

  const blocking = results.violations.filter(
    v => v.impact === 'serious' || v.impact === 'critical'
  )
  const unresolvedContrast = results.incomplete.filter(
    v => v.id === 'color-contrast'
  )

  if (results.incomplete.length > 0) {
    const summary = results.incomplete
      .map(v => `${v.id}: ${v.nodes.length} node(s)`)
      .join(', ')
    console.log(`[axe] ${screen} incomplete\n  ${summary}`)
  }

  if (results.violations.length > 0) {
    const summary = results.violations
      .map(v => {
        const nodes = v.nodes
          .slice(0, 4)
          .map(n => `${n.target.join(' ')} :: ${n.failureSummary?.replace(/\n/g, ' ') ?? ''}`)
          .join('\n      ')
        return `${v.impact ?? 'unknown'} ${v.id}: ${v.nodes.length} node(s)\n      ${nodes}`
      })
      .join('\n  ')
    console.log(`[axe] ${screen}\n  ${summary}`)
  }

  expect(
    blocking.map(v => `${screen}: ${v.id} (${v.nodes.length} nodes) — ${v.help}`),
    `${screen} has serious or critical accessibility violations`
  ).toEqual([])
  expect(
    unresolvedContrast.map(v => `${screen}: ${v.id} (${v.nodes.length} nodes) — ${v.help}`),
    `${screen} has unresolved color-contrast checks`
  ).toEqual([])
}

// Two palettes ship: the default espresso "legacy" theme and the modern teal
// one, which is opt-in (`vtr-theme=modern`). Contrast has to hold in both, and
// scanning only the default would leave whichever one is opt-in unmeasured.
for (const theme of ['legacy', 'modern'] as const) {
  test(`no serious accessibility violations on any screen (${theme} theme)`, async ({ page }) => {
    test.setTimeout(60_000)
    await page.addInitScript((name) => {
      try {
        window.localStorage.setItem('vtr-theme', name)
      } catch {
        /* storage unavailable */
      }
    }, theme)

    // Public screens too: they carry the same palette and their own buttons.
    for (const route of PUBLIC) {
      await page.goto(route)
      await page.waitForTimeout(500)
      await scan(page, `${route} (${theme})`)
    }

    await page.goto('/')
    await createWallet(page)

    for (const label of NAV) {
      const link = page.getByRole('link', { name: label, exact: true })
      await expect(link, `sidebar is missing "${label}"`).toBeVisible()
      await link.click()
      await page.waitForTimeout(900)
      await scan(page, `${label} (${theme})`)
    }
  })
}
