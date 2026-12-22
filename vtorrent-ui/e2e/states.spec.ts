// Contrast and focus behaviour in interactive states.
//
// axe checks the resting DOM. A button can pass at rest and fail on hover — the
// primary button did exactly that: white on teal was 2.9:1 and the old hover
// made it lighter still. This drives the real states and measures them.
//
//   pnpm exec playwright test e2e/states.spec.ts

import { expect, test, type Locator, type Page } from '@playwright/test'
import { createAddressChoices, NAV, openClaimReview, PUBLIC } from './screens'

type State = 'hover' | 'placeholder' | 'value' | 'focus'
type Offender = { screen: string; state: State; text: string; ratio: number; needed: number }

function measure(control: Locator, state: State) {
  return control.evaluate(contrastOf, state)
}

/** Runs in the page against one element. */
function contrastOf(el: Element, state: State) {
  const parse = (value: string): [number, number, number, number] => {
    const m = value.match(/rgba?\(([^)]+)\)/)
    if (!m) throw new Error(`Unsupported CSS color: ${value}`)
    const parts = m[1].split(/[ ,/]+/).filter(Boolean).map(Number)
    return [parts[0], parts[1], parts[2], parts.length > 3 ? parts[3] : 1]
  }
  const channel = (v: number) => {
    const c = v / 255
    return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4)
  }
  const luminance = ([r, g, b]: [number, number, number, number]) =>
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)

  for (const animation of el.getAnimations()) {
    if (animation instanceof CSSTransition) animation.finish()
  }
  const style = getComputedStyle(el, state === 'placeholder' ? '::placeholder' : null)
  let fg = parse(style.color)
  if (state === 'focus') {
    fg = parse(style.outlineColor)
    if (style.outlineStyle === 'none' || parseFloat(style.outlineWidth) < 2 || !fg[3]) {
      // Chromium serializes Tailwind rings as zero-offset, unblurred shadows.
      const rings = style.boxShadow.matchAll(/(rgba?\([^)]+\)) 0px 0px 0px ([\d.]+)px/g)
      const outer = [...rings].filter(match => Number(match[2]) >= 2).at(-1)
      fg = outer ? parse(outer[1]) : [0, 0, 0, 0]
    }
  }
  let node: Element | null = state === 'focus' ? el.parentElement : el
  const bg: [number, number, number, number] = [0, 0, 0, 1]
  let remaining = 1
  while (node && remaining > 0) {
    const [r, g, b, a] = parse(getComputedStyle(node).backgroundColor)
    bg[0] += remaining * a * r
    bg[1] += remaining * a * g
    bg[2] += remaining * a * b
    remaining *= 1 - a
    node = node.parentElement
  }
  const alpha = fg[3] * Number(style.opacity)
  for (let i = 0; i < 3; i++) fg[i] = alpha * fg[i] + (1 - alpha) * bg[i]
  const [hi, lo] = [luminance(fg), luminance(bg)].sort((x, y) => y - x)
  const px = parseFloat(style.fontSize)
  const bold = Number(style.fontWeight) >= 700
  return {
    ratio: (hi + 0.05) / (lo + 0.05),
    // WCAG AA: large text is 3:1, everything else 4.5:1.
    needed: state === 'focus' || px >= 24 || (bold && px >= 18.66) ? 3 : 4.5,
  }
}

async function effectiveBackground(control: Locator): Promise<[number, number, number, number]> {
  return control.evaluate(el => {
    const parse = (value: string): [number, number, number, number] => {
      const match = value.match(/rgba?\(([^)]+)\)/)
      if (!match) throw new Error(`Unsupported CSS color: ${value}`)
      const parts = match[1].split(/[ ,/]+/).filter(Boolean).map(Number)
      return [parts[0], parts[1], parts[2], parts.length > 3 ? parts[3] : 1]
    }
    const layers: [number, number, number, number][] = []
    let node: Element | null = el
    while (node) {
      const color = parse(getComputedStyle(node).backgroundColor)
      if (color[3] > 0) layers.push(color)
      node = node.parentElement
    }
    const out: [number, number, number, number] = [0, 0, 0, 0]
    for (const [r, g, b, a] of layers.reverse()) {
      const alpha = a + out[3] * (1 - a)
      if (alpha === 0) continue
      out[0] = (r * a + out[0] * out[3] * (1 - a)) / alpha
      out[1] = (g * a + out[1] * out[3] * (1 - a)) / alpha
      out[2] = (b * a + out[2] * out[3] * (1 - a)) / alpha
      out[3] = alpha
    }
    return out
  })
}

function luminance([r, g, b]: [number, number, number, number]): number {
  const channel = (value: number) => {
    const c = value / 255
    return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4)
  }
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

function backgroundRatio(
  first: [number, number, number, number],
  second: [number, number, number, number],
): number {
  const [hi, lo] = [luminance(first), luminance(second)].sort((a, b) => b - a)
  return (hi + 0.05) / (lo + 0.05)
}

async function fieldContrast(page: Page, screen: string): Promise<Offender[]> {
  const offenders: Offender[] = []
  for (const field of await page.locator(':placeholder-shown:enabled:visible').all()) {
    const text = await field.getAttribute('placeholder')
    if (!text?.trim()) continue
    for (const state of ['placeholder', 'value'] as const) {
      const { ratio, needed } = await measure(field, state)
      if (ratio < needed) offenders.push({ screen, state, text, ratio, needed })
    }
  }
  return offenders
}

async function controlContrast(page: Page, screen: string): Promise<Offender[]> {
  const handles = await page.locator('button:not([disabled]), a[href]').all()
  const offenders = await fieldContrast(page, screen)
  for (const handle of handles) {
    if (!(await handle.isVisible())) continue
    const text = (await handle.innerText().catch(() => '')).trim()
    if (!text) continue
    await handle.hover({ timeout: 2000 })
    const measured = await measure(handle, 'hover')
    if (measured.ratio < measured.needed) {
      offenders.push({ screen, state: 'hover', text, ratio: measured.ratio, needed: measured.needed })
    }
  }
  await page.mouse.move(0, 0)
  return offenders
}

async function focusRing(page: Page, screen: string, required: string[] = []): Promise<string[]> {
  // Focus is walked with the Tab key, not element.focus(): :focus-visible only
  // matches keyboard focus, so a programmatic focus would either miss the ring
  // or pass vacuously depending on the browser's last-interaction heuristic.
  const problems: string[] = []
  const missing = new Set(required)
  await page.mouse.move(0, 0)
  await page.evaluate(() => {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur()
  })

  for (let i = 0; i < 45; i++) {
    await page.keyboard.press('Tab')
    const active = page.locator(':focus')
    if (!(await active.count())) break
    if (missing.size) missing.delete(await active.getAttribute('id') ?? '')
    const { ratio, needed } = await measure(active, 'focus')
    if (ratio < needed) {
      const label = await active.evaluate(el => el.getAttribute('aria-label') ||
        el.getAttribute('placeholder') || el.id || el.tagName.toLowerCase())
      problems.push(`${screen}: focus on "${label}" ${ratio.toFixed(2)}:1 (needs ${needed}:1)`)
    }
  }
  for (const id of missing) problems.push(`${screen}: Tab did not reach #${id}`)
  return problems
}

async function createWallet(page: Page) {
  await page.goto('/')
  await page.getByText('Create New Wallet').click()
  const pass = page.locator('input[type="password"]')
  await expect(pass.first()).toBeVisible()
  await pass.nth(0).fill('state-test-passphrase')
  if (await pass.count() > 1) await pass.nth(1).fill('state-test-passphrase')
  await page.getByRole('button', { name: /create|continue/i }).last().click()
  await page.waitForURL(/\/dashboard/, { timeout: 20_000 })
  await page.waitForTimeout(1000)
}

for (const theme of ['legacy', 'modern'] as const) {
  test(`placeholder and hover contrast and focus rings hold (${theme} theme)`, async ({ page }) => {
    test.setTimeout(180_000)
    await page.addInitScript((name) => {
      try {
        window.localStorage.setItem('vtr-theme', name)
      } catch {
        /* storage unavailable */
      }
    }, theme)

    const offenders: Offender[] = []
    const focus: string[] = []

    for (const route of PUBLIC) {
      await page.goto(route)
      await page.waitForTimeout(400)
      offenders.push(...(await controlContrast(page, `${route} (${theme})`)))
      focus.push(...(await focusRing(page, `${route} (${theme})`)))
    }

    await page.goto('/')
    await createWallet(page)
    for (const label of NAV) {
      const link = page.getByRole('link', { name: label, exact: true })
      await expect(link).toBeVisible()
      await link.click()
      await page.waitForTimeout(800)
      offenders.push(...(await controlContrast(page, `${label} (${theme})`)))
      const required = label === 'Staking' ? ['staking-address'] : []
      focus.push(...(await focusRing(page, `${label} (${theme})`, required)))
      if (label === 'Discover') {
        const combo = page.getByRole('combobox', { name: 'Category' })
        const widthBefore = (await combo.boundingBox())?.width ?? 0
        await combo.click()
        await expect(page.getByRole('listbox', { name: 'Category' })).toBeVisible()
        const activeOption = page.locator('[role="option"][data-active="true"]')
        await expect(activeOption).toHaveCount(1)
        expect(
          backgroundRatio(
            await effectiveBackground(activeOption),
            await effectiveBackground(page.getByRole('option', { name: 'movies' })),
          ),
          `Discover active option lacks a visible indicator (${theme})`,
        ).toBeGreaterThanOrEqual(3)
        const options = page.getByRole('option')
        for (let index = 0; index < await options.count(); index++) {
          const option = options.nth(index)
          await option.hover()
          const measured = await measure(option, 'value')
          if (measured.ratio < measured.needed) {
            offenders.push({
              screen: `Discover options (${theme})`,
              state: 'hover',
              text: (await option.innerText()).trim(),
              ratio: measured.ratio,
              needed: measured.needed,
            })
          }
        }
        await combo.focus()
        await combo.press('Escape')
        await expect(page.getByRole('listbox', { name: 'Category' })).toBeHidden()
        await combo.press('ArrowDown')
        await combo.press('ArrowDown')
        await expect(page.locator('[role="option"][data-active="true"]')).toHaveCount(1)
        expect(
          backgroundRatio(
            await effectiveBackground(page.locator('[role="option"][data-active="true"]')),
            await effectiveBackground(page.getByRole('option', { name: 'All categories' })),
          ),
          `Discover arrow-key option lacks a visible indicator (${theme})`,
        ).toBeGreaterThanOrEqual(3)
        await combo.press('Enter')
        await expect(combo).toContainText('other')
        const widthAfter = (await combo.boundingBox())?.width ?? 0
        expect(Math.abs(widthAfter - widthBefore), 'Discover category width shifted').toBeLessThanOrEqual(1)
        await combo.click()
        await combo.press('Home')
        await combo.press('Enter')
        await expect(combo).toContainText('All categories')
      }
      if (label === 'Dashboard') {
        await page.getByRole('button', { name: 'Send VTR', exact: true }).click()
        const close = page.getByRole('button', { name: 'Close send dialog' })
        await expect(close).toBeVisible()
        offenders.push(...(await fieldContrast(page, `Send VTR (${theme})`)))
        await close.focus()
        focus.push(...(await focusRing(page, `Send VTR (${theme})`, ['send-recipient', 'send-amount'])))
        await page.getByPlaceholder('V… or Q…').fill('VRecipient1234567890')
        await page.getByPlaceholder('0.00000000', { exact: true }).fill('1.5')
        await page.getByRole('button', { name: 'Review', exact: true }).click()
        await expect(page.getByRole('button', { name: 'Confirm & Send' })).toBeDisabled()
        offenders.push(...(await fieldContrast(page, `Send review (${theme})`)))
        await close.focus()
        focus.push(...(await focusRing(page, `Send review (${theme})`, ['send-passphrase'])))
        await close.click()
        await createAddressChoices(page)
      }
      if (label === 'Claim VTR') {
        await openClaimReview(page)
        offenders.push(...(await fieldContrast(page, `Claim review (${theme})`)))
        focus.push(...(await focusRing(page, `Claim review (${theme})`, ['legacy-wif', 'claim-recipient'])))
      }
    }

    if (offenders.length > 0) {
      console.log(
        '[states] control contrast:\n' +
          offenders.map(o => `  ${o.screen} ${o.state}: "${o.text}" ${o.ratio.toFixed(2)}:1 (needs ${o.needed}:1)`).join('\n')
      )
    }
    if (focus.length > 0) {
      console.log('[states] focus:\n' + focus.map(f => `  ${f}`).join('\n'))
    }

    expect(offenders, 'controls below the contrast floor').toEqual([])
    expect(focus, 'controls without a visible focus indicator').toEqual([])
  })
}
