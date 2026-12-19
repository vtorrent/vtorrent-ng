// Every form control must have an accessible name that survives typing.
//
// axe's `label` rule accepts a placeholder as a fallback, so inputs whose only
// name is `placeholder="bc1q destination"` pass the scan — and then lose that
// name the moment a user types. This test checks the stronger property: each
// control has a real label, aria-label, or aria-labelledby.

import { expect, test, type Page } from '@playwright/test'
import { NAV, PUBLIC } from './screens'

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

test('wallet setup and unlock fields have persistent names', async ({ page }) => {
  const offenders: Offender[] = []

  for (const route of PUBLIC) {
    await page.goto(route)
    await page.waitForTimeout(400)
    offenders.push(...(await unlabelledControls(page, route)))
    if (route === '/') {
      await page.getByText('Open Wallet', { exact: true }).click()
      await expect(page.getByRole('button', { name: 'Unlock', exact: true })).toBeVisible()
      offenders.push(...(await unlabelledControls(page, 'Unlock')))
    }
    if (route === '/create') {
      await page.getByTestId('network-testnet').click()
      await page.getByRole('button', { name: /Custom seed peers/ }).click()
      await expect(page.getByRole('button', { name: 'Detect local' })).toBeVisible()
      offenders.push(...(await unlabelledControls(page, 'Testnet peers')))
    }
    if (route === '/import') {
      await page.locator('input[type=file]').setInputFiles({
        name: 'example.dat', mimeType: 'application/octet-stream', buffer: Buffer.from('fixture'),
      })
      await page.getByRole('button', { name: 'Continue' }).click()
      await expect(page.getByText('New Wallet Passphrase', { exact: true })).toBeVisible()
      offenders.push(...(await unlabelledControls(page, 'Import wallet')))
    }
  }
  expect(offenders).toEqual([])
})

test('every form control has a name that survives typing', async ({ page }) => {
  const offenders: Offender[] = []
  await createWallet(page)
  for (const label of NAV) {
    const link = page.getByRole('link', { name: label, exact: true })
    await expect(link, `sidebar is missing "${label}"`).toBeVisible()
    await link.click()
    await page.waitForTimeout(700)
    offenders.push(...(await unlabelledControls(page, label)))
    if (label === 'Dashboard') {
      await page.getByRole('button', { name: 'Send VTR', exact: true }).click()
      const close = page.getByRole('button', { name: 'Close send dialog' })
      await expect(close).toBeVisible()
      offenders.push(...(await unlabelledControls(page, 'Send VTR')))
      await close.click()
      const newAddress = page.getByRole('button', { name: 'New Address' })
      await newAddress.click()
      await newAddress.click()
      await expect(page.getByRole('button', { name: /^Copy address / })).toHaveCount(2)
    }
    if (label === 'Claim VTR') {
      await page.route('**/api/v1/claim/check', route => route.fulfill({
        json: { address: 'test-address', claimable_satoshis: 1, already_claimed: false },
      }))
      await page.getByLabel('Legacy VTR Address').fill('test-address')
      await page.getByRole('button', { name: 'Check Balance' }).click()
      await page.getByRole('button', { name: 'Proceed to Claim' }).click()
      await expect(page.getByRole('button', { name: 'Submit Claim' })).toBeDisabled()
      await expect(page.getByRole('combobox')).toBeVisible()
      offenders.push(...(await unlabelledControls(page, 'Review claim')))
    }
    if (label === 'Torrents') {
      await page.getByRole('button', { name: 'Add Torrent' }).click()
      await expect(page.getByRole('button', { name: 'Add & Start' })).toBeVisible()
      offenders.push(...(await unlabelledControls(page, 'Add Torrent')))
    }
    if (label === 'P2P Trade') {
      await page.getByRole('button', { name: 'Create Order' }).click()
      await expect(page.getByRole('button', { name: 'Place Sell Order' })).toBeDisabled()
      offenders.push(...(await unlabelledControls(page, 'Create Order')))
      await page.getByRole('button', { name: 'Swap', exact: true }).click()
      await page.getByText('Import a match from another node').click()
      await page.getByText('Advanced swap controls').click()
      await expect(page.getByPlaceholder('Hex order ID')).toBeVisible()
      offenders.push(...(await unlabelledControls(page, 'Swap')))
    }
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
