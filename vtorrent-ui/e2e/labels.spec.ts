// Every form control must have an accessible name that survives typing.
//
// axe's `label` rule accepts a placeholder as a fallback, so inputs whose only
// name is `placeholder="bc1q destination"` pass the scan — and then lose that
// name the moment a user types. This test checks the stronger property: each
// control has a real label, aria-label, or aria-labelledby.

import { expect, test, type Page } from '@playwright/test'

const PUBLIC = ['/', '/create', '/import', '/restore']

const PROTECTED = [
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

type Offender = { screen: string; tag: string; type: string; hint: string }

async function unlabelledControls(page: Page, screen: string): Promise<Offender[]> {
  return page.evaluate((screenName) => {
    const controls = Array.from(
      document.querySelectorAll<HTMLElement>('input, select, textarea')
    ).filter(el => {
      const input = el as HTMLInputElement
      if (input.type === 'hidden') return false
      // Buttons-as-inputs carry their own value-based name.
      if (input.type === 'submit' || input.type === 'button' || input.type === 'reset') return false
      const rect = el.getBoundingClientRect()
      return rect.width > 0 && rect.height > 0
    })

    const offenders: Offender[] = []
    for (const el of controls) {
      const input = el as HTMLInputElement
      const labelled =
        (input.labels && input.labels.length > 0) ||
        !!(el.getAttribute('aria-label') ?? '').trim() ||
        !!(el.getAttribute('aria-labelledby') ?? '').trim() ||
        !!(el.getAttribute('title') ?? '').trim()
      if (labelled) continue
      offenders.push({
        screen: screenName,
        tag: el.tagName.toLowerCase(),
        type: input.type ?? '',
        hint:
          (el.getAttribute('placeholder') ?? '') ||
          (el.getAttribute('data-testid') ?? '') ||
          (el.textContent ?? '').trim().slice(0, 40) ||
          '(no hint)',
      })
    }
    return offenders
  }, screen)
}

async function createWallet(page: Page) {
  await page.goto('/')
  await page.getByText('Create New Wallet').click()
  const pass = page.locator('input[type="password"]')
  await expect(pass.first()).toBeVisible()
  await pass.nth(0).fill('label-test-passphrase')
  if (await pass.count() > 1) await pass.nth(1).fill('label-test-passphrase')
  await page.getByRole('button', { name: /create|continue/i }).last().click()
  await page.waitForURL(/\/dashboard/, { timeout: 20_000 })
}

test('every form control has a name that survives typing', async ({ page }) => {
  const offenders: Offender[] = []

  for (const route of PUBLIC) {
    await page.goto(route)
    await page.waitForTimeout(400)
    offenders.push(...(await unlabelledControls(page, route)))
  }

  await createWallet(page)
  for (const label of PROTECTED) {
    const link = page.getByRole('link', { name: label, exact: true })
    await expect(link, `sidebar is missing "${label}"`).toBeVisible()
    await link.click()
    await page.waitForTimeout(700)
    offenders.push(...(await unlabelledControls(page, label)))
  }

  if (offenders.length > 0) {
    console.log(
      '[labels] unlabelled controls:\n' +
        offenders
          .map(o => `  ${o.screen}: <${o.tag}${o.type ? ` type="${o.type}"` : ''}> ${o.hint}`)
          .join('\n')
    )
  }
  expect(offenders, `${offenders.length} control(s) rely on a placeholder for their name`).toEqual([])
})
