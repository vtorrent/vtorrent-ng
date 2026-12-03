// Contrast and focus behaviour in interactive states.
//
// axe checks the resting DOM. A button can pass at rest and fail on hover — the
// primary button did exactly that: white on teal was 2.9:1 and the old hover
// made it lighter still. This drives the real states and measures them.
//
//   pnpm exec playwright test e2e/states.spec.ts

import { expect, test, type Page } from '@playwright/test'

const PUBLIC = ['/', '/create', '/import', '/restore']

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

type Offender = { screen: string; state: string; text: string; ratio: number; needed: number }

/** Runs in the page against one element. */
function contrastOf(el: Element): { ratio: number; needed: number } {
  const parse = (value: string): [number, number, number, number] => {
    const m = value.match(/rgba?\(([^)]+)\)/)
    if (!m) return [0, 0, 0, 0]
    const parts = m[1].split(/[ ,/]+/).filter(Boolean).map(Number)
    return [parts[0], parts[1], parts[2], parts.length > 3 ? parts[3] : 1]
  }
  const channel = (v: number) => {
    const c = v / 255
    return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4)
  }
  const luminance = ([r, g, b]: [number, number, number, number]) =>
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)

  const style = getComputedStyle(el)
  const fg = parse(style.color)
  let node: Element | null = el
  let bg: [number, number, number, number] = [0, 0, 0, 1]
  while (node) {
    const [r, g, b, a] = parse(getComputedStyle(node).backgroundColor)
    if (a > 0.95) {
      bg = [r, g, b, a]
      break
    }
    node = node.parentElement
  }
  const [hi, lo] = [luminance(fg), luminance(bg)].sort((x, y) => y - x)
  const px = parseFloat(style.fontSize)
  const bold = Number(style.fontWeight) >= 700
  return {
    ratio: Number(((hi + 0.05) / (lo + 0.05)).toFixed(2)),
    // WCAG AA: large text is 3:1, everything else 4.5:1.
    needed: px >= 24 || (bold && px >= 18.66) ? 3 : 4.5,
  }
}

async function hoverContrast(page: Page, screen: string): Promise<Offender[]> {
  const handles = await page.locator('button:not([disabled]), a[href]').all()
  const offenders: Offender[] = []
  for (const handle of handles) {
    if (!(await handle.isVisible())) continue
    const text = (await handle.innerText().catch(() => '')).trim()
    if (!text) continue
    await handle.hover({ timeout: 2000 }).catch(() => {})
    const measured = await handle.evaluate(contrastOf).catch(() => null)
    if (measured && measured.ratio + 0.05 < measured.needed) {
      offenders.push({ screen, state: 'hover', text, ratio: measured.ratio, needed: measured.needed })
    }
  }
  await page.mouse.move(0, 0)
  return offenders
}

async function focusRing(page: Page, screen: string): Promise<string[]> {
  // Focus is walked with the Tab key, not element.focus(): :focus-visible only
  // matches keyboard focus, so a programmatic focus would either miss the ring
  // or pass vacuously depending on the browser's last-interaction heuristic.
  const problems: string[] = []
  await page.mouse.move(0, 0)
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur())

  for (let i = 0; i < 45; i++) {
    await page.keyboard.press('Tab')
    const state = await page.evaluate(() => {
      const el = document.activeElement as HTMLElement | null
      if (!el || el === document.body) return null
      const s = getComputedStyle(el)
      return {
        label:
          (el.innerText ?? '').trim().slice(0, 40) ||
          el.getAttribute('aria-label') ||
          el.getAttribute('placeholder') ||
          el.getAttribute('name') ||
          el.tagName.toLowerCase(),
        style: s.outlineStyle,
        width: parseFloat(s.outlineWidth || '0'),
        shadow: s.boxShadow,
        ring: s.getPropertyValue('--tw-ring-color'),
      }
    })
    if (!state) break
    const visible =
      (state.style !== 'none' && state.width >= 2) ||
      (state.shadow !== 'none' && state.shadow !== '')
    if (!visible) {
      problems.push(`${screen}: no visible focus indicator on "${state.label}"`)
    }
  }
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
  test(`hover contrast and focus rings hold (${theme} theme)`, async ({ page }) => {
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
      offenders.push(...(await hoverContrast(page, `${route} (${theme})`)))
      focus.push(...(await focusRing(page, `${route} (${theme})`)))
    }

    await page.goto('/')
    await createWallet(page)
    for (const label of NAV) {
      const link = page.getByRole('link', { name: label, exact: true })
      await expect(link).toBeVisible()
      await link.click()
      await page.waitForTimeout(800)
      offenders.push(...(await hoverContrast(page, `${label} (${theme})`)))
      focus.push(...(await focusRing(page, `${label} (${theme})`)))
    }

    if (offenders.length > 0) {
      console.log(
        '[states] hover contrast:\n' +
          offenders.map(o => `  ${o.screen}: "${o.text}" ${o.ratio}:1 (needs ${o.needed}:1)`).join('\n')
      )
    }
    if (focus.length > 0) {
      console.log('[states] focus:\n' + focus.map(f => `  ${f}`).join('\n'))
    }

    expect(offenders, 'hover states below the contrast floor').toEqual([])
    expect(focus, 'controls without a visible focus indicator').toEqual([])
  })
}
