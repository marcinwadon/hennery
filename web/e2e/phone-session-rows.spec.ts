// The phone's session rows (feat/phone-session-rows): two lines of about
// 52 px with the agent and the model, no "Parked, resumes…" in every row,
// tap targets of 44 px that do not overlap, no sideways scroll, and the
// desktop's DOM as it was. Synthetic API fixtures only: Claude, Codex and
// Grok; running, parked, waiting, failed, host offline and unseen rows; a
// long title with Polish letters, a long model id, two projects of one
// name and a project across two hosts. `HENNERY_PHONE_ROWS_CAPTURES` saves
// screenshots (the "captures" tests alone, against any binary).
import { expect, test, type Page, type Route } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { resolve } from 'node:path'
import { startCollector, type Collector } from './collector'
import { deriveAccent } from '../src/lib/accent'
import type { SessionSummary } from '../src/generated/view'

let collector: Collector
const captures = process.env.HENNERY_PHONE_ROWS_CAPTURES
const ts = '2026-10-21T04:00:00Z'
const CLOCK = '2026-10-21T12:00:00Z'
const base: SessionSummary = { session_id: 'claude-run', title: 'Review parser boundaries', host_id: 'one', hat_id: 'personal', agent: 'claude', model: 'claude-opus-4-5-20251101', cwd: '/srv/alpha/parser/src', project_root: '/srv/alpha/parser', lifecycle: 'active', activity: 'running', presumed_parked: false, question_waits: false, operator_attention: 0, parent_handled_questions: 0, created_at: '2026-10-21T10:00:00Z', last_event_at: '2026-10-21T11:59:30Z' }
const other = { cwd: '/srv/other/src', project_root: '/srv/other' }
const childOf = (parent: string) => ({ revision: 1, parent: { session_id: parent, agent: 'claude' }, children: [], child_counts: { total: 0, active: 0, waiting: 0 }, attention: 0 })
const rows: SessionSummary[] = [
  base,
  { ...base, session_id: 'codex-parked', title: 'Zażółć gęślą jaźń: bardzo długi tytuł sesji, który nie mieści się w jednej linii telefonu', agent: 'codex', model: 'gpt-5.2-codex-extra-high-reasoning-preview-build', lifecycle: 'parked', activity: undefined, host_id: 'two', created_at: '2026-10-21T09:00:00Z', last_event_at: '2026-10-21T11:00:00Z' },
  { ...base, session_id: 'grok-unseen', title: 'Grok reads the logs', agent: 'grok', model: 'grok-4-fast', activity: 'idle', unseen: { event_id: 7 }, created_at: '2026-10-21T08:00:00Z', last_event_at: '2026-10-21T06:00:00Z' },
  { ...base, session_id: 'offline', title: 'Host went quiet', agent: 'codex', model: 'gpt-5.2-codex', lifecycle: 'parked', activity: undefined, presumed_parked: true, cwd: '/srv/beta/parser/src', project_root: '/srv/beta/parser', created_at: '2026-10-21T07:00:00Z', last_event_at: '2026-10-20T06:00:00Z' },
  { ...base, ...other, session_id: 'failed', title: 'Could not start', model: 'claude-haiku-4-5-20251001', lifecycle: 'failed', activity: undefined, failure_reason: 'agent_not_logged_in', created_at: '2026-10-21T06:00:00Z', last_event_at: '2026-10-19T06:00:00Z' },
  { ...base, ...other, session_id: 'asks', title: 'Needs an answer', agent: 'grok', model: 'grok-4', activity: 'idle', operator_attention: 1, question_waits: true, created_at: '2026-10-21T05:00:00Z', last_event_at: '2026-10-21T11:30:00Z' },
  { ...base, ...other, session_id: 'parent', title: 'Coordinator', activity: 'idle', created_at: ts, last_event_at: '2026-10-21T10:00:00Z', family: { revision: 1, children: [{ session_id: 'child-a', agent: 'codex' }, { session_id: 'child-b', agent: 'claude' }], child_counts: { total: 2, active: 2, waiting: 0 }, attention: 0 } },
  { ...base, ...other, session_id: 'child-a', title: 'Worker A', agent: 'codex', model: 'gpt-5.2-codex', created_at: '2026-10-21T04:30:00Z', last_event_at: '2026-10-21T11:50:00Z', family: childOf('parent') },
  { ...base, ...other, session_id: 'child-b', title: 'Worker B', activity: 'idle', created_at: '2026-10-21T04:40:00Z', last_event_at: '2026-10-21T11:40:00Z', family: childOf('parent') },
]

async function open(page: Page, width: number, theme: 'light' | 'dark', streams: Route[], unmatched: string[]) {
  await page.context().route('**/api/**', route => {
    const url = new URL(route.request().url()), path = url.pathname
    const json = (value: unknown) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(value) })
    if (/^\/api\/sessions\/[^/]+\/files$/.test(path) && route.request().method() === 'GET') return json({ artifacts: [], next_cursor: null, attachments: [], attachments_truncated: false })
    if (path === '/api/capabilities') return json({ mode: 'full', features: [] })
    if (path === '/api/hosts') return json(['one', 'two'].map(host_id => ({ host_id, name: `dev-${host_id}`, connected: true, capabilities: [] })))
    if (path === '/api/hats') return json([{ id: 'personal', name: 'Personal', colour: '#8050d0', created_at: ts, purging: false, default_for_new_hosts: false }])
    if (path === '/api/view/sessions') return json({ sessions: rows, epoch: 'list', revision: 1, waiting: 1 })
    if (path.startsWith('/api/stream/')) { streams.push(route); return }
    if (path === '/api/usage/accounts') return json({ accounts: [], hats: [], hosts_without_quota: [], generated_at: '2026-01-01T00:00:00Z' })
    if (path === '/api/delegation/attention' || path === '/api/push/subscriptions') return json([])
    const session = rows.find(row => path === `/api/sessions/${row.session_id}`)
    if (session) return json({ ...session, pending: [] })
    if (rows.some(row => path === `/api/sessions/${row.session_id}/usage`)) return route.fulfill({ status: 404, body: '{"code":"not_found"}' })
    const catalog = rows.find(row => path === `/api/sessions/${row.session_id}/catalog`)
    if (catalog) return json({ session_id: catalog.session_id, config_options: [], commands: [] })
    const family = rows.find(row => path === `/api/view/sessions/${row.session_id}/family`)
    if (family) return json({ summary: family, children: rows.filter(row => row.family?.parent?.session_id === family.session_id).map(summary => ({ summary, operations: [], questions: [], routing: 'active' })), questions: [] })
    if (path.endsWith('/scheduled-turns')) return json([])
    if (rows.some(row => path === `/api/sessions/${row.session_id}/queue`)) return json([])
    if (rows.some(row => path === `/api/view/sessions/${row.session_id}`)) return json({ items: [], epoch: 'items', revision: 1, older: false })
    unmatched.push(path); return route.fulfill({ status: 404, contentType: 'application/json', body: '{"code":"not_found"}' })
  })
  await page.clock.setFixedTime(new Date(CLOCK))
  await page.goto(collector.origin + '/sessions')
  await expect(page.getByRole('heading', { name: 'Sessions', exact: true })).toBeVisible()
  await expect(page.locator('[data-session-link]')).toHaveCount(7)
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
  void width
}

function context(browser: import('@playwright/test').Browser, width: number, theme: 'light' | 'dark') {
  return browser.newContext({ viewport: { width, height: width < 768 ? 844 : 900 }, colorScheme: theme, reducedMotion: 'reduce' }).then(async context => {
    await context.addInitScript(({ theme, palette }) => { localStorage.setItem('hennery.theme', JSON.stringify({ version: 1, preference: theme, ...palette })) }, { theme, palette: deriveAccent('#8050d0') })
    return context
  })
}

async function capture(page: Page, name: string) {
  if (!captures) return
  await page.evaluate(async () => { await document.fonts.load('500 16px Roboto'); await document.fonts.load('400 12px Inter'); await document.fonts.ready })
  mkdirSync(captures, { recursive: true })
  await page.screenshot({ path: resolve(captures, `${name}.png`), fullPage: false })
}

/** The boxes of what can be tapped in the list, by a selector: each clipped
 *  by its scrolling ancestors (a tab scrolled out of the strip is not a tap)
 *  unless `whole`, for a size that holds wherever the page is scrolled. */
const boxes = (page: Page, selector: string, whole = false) => page.evaluate(([selector, whole]) => [...document.querySelectorAll<HTMLElement>(selector)].map(el => {
  let { left, top, right, bottom } = el.getBoundingClientRect()
  for (let node = whole ? null : el.parentElement; node; node = node.parentElement) {
    const css = getComputedStyle(node)
    if (css.overflowX === 'visible' && css.overflowY === 'visible') continue
    const r = node.getBoundingClientRect()
    left = Math.max(left, r.left); top = Math.max(top, r.top); right = Math.min(right, r.right); bottom = Math.min(bottom, r.bottom)
  }
  return { x: left, y: top, w: right - left, h: bottom - top, label: el.getAttribute('aria-label') || el.textContent?.trim().slice(0, 30) || el.className }
}).filter(b => b.w > 0 && b.h > 0), [selector, whole] as const)
type Box = Awaited<ReturnType<typeof boxes>>[number]
const overlaps = (a: Box, b: Box) => a.x < b.x + b.w - 0.5 && b.x < a.x + a.w - 0.5 && a.y < b.y + b.h - 0.5 && b.y < a.y + a.h - 0.5

test.beforeAll(async () => { collector = await startCollector() })
test.afterAll(async () => { await collector?.stop() })

for (const width of [390, 360]) for (const theme of ['light', 'dark'] as const) test(`two-line rows with the agent, 44 px taps and no sideways scroll at ${width}px ${theme}`, async ({ browser }) => {
  const ctx = await context(browser, width, theme)
  const streams: Route[] = [], unmatched: string[] = []
  try {
    const page = await ctx.newPage()
    await open(page, width, theme, streams, unmatched)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await expect(page.locator('.srow')).toHaveCount(7)
    await expect(page.locator('.srow-phone')).toHaveCount(7)
    // Every row at rest: at most 56 px.
    for (const box of await boxes(page, '.srow', true)) expect(box.h, box.label).toBeLessThanOrEqual(56)
    // 8-10 px between the state icon and the title (and the box before it when selecting); the unseen dot 6 px before its title.
    const gaps = () => page.evaluate(() => [...document.querySelectorAll<HTMLElement>('.srow')].map(row => {
      const edge = (selector: string, side: 'left' | 'right') => row.querySelector(selector)?.getBoundingClientRect()[side]
      return { id: row.dataset.sessionId!, iconToTitle: edge('.sess-row1', 'left')! - edge('.s-i', 'right')!, boxToIcon: row.querySelector('.srow-check input') ? edge('.s-i', 'left')! - edge('.srow-check input', 'right')! : undefined, dotToTitle: row.querySelector('.unseen-dot') ? edge('.sess-name', 'left')! - edge('.unseen-dot', 'right')! : undefined, dotFromIcon: row.querySelector('.unseen-dot') ? edge('.unseen-dot', 'left')! - edge('.s-i', 'right')! : undefined }
    }))
    const spaced = async (selecting: boolean) => { for (const gap of await gaps()) {
      expect(gap.iconToTitle, `${gap.id} icon to title`).toBeGreaterThanOrEqual(8); expect(gap.iconToTitle, `${gap.id} icon to title`).toBeLessThanOrEqual(10)
      if (selecting) { expect(gap.boxToIcon, `${gap.id} box to icon`).toBeGreaterThanOrEqual(8); expect(gap.boxToIcon, `${gap.id} box to icon`).toBeLessThanOrEqual(10) }
      if (gap.dotToTitle !== undefined) { expect(Math.abs(gap.dotToTitle - 6), `${gap.id} dot to title`).toBeLessThanOrEqual(1); expect(gap.dotFromIcon!, `${gap.id} dot from icon`).toBeGreaterThanOrEqual(8) }
    } }
    await spaced(false)
    // "Claude · Opus 4.5 · dev-one": the same space on both sides of the first dot (after the agent, a flex item of its own) as of the second.
    const dots = await page.locator('[data-session-id="claude-run"] .sess-meta').evaluate(el => {
      const words = [...el.querySelectorAll<HTMLElement>('.sess-meta-agent, .sess-meta-model, .sess-meta-host, .sess-meta-state')].map(w => w.getBoundingClientRect())
      return [...el.querySelectorAll<HTMLElement>('.sess-sep')].slice(0, 2).map((sep, i) => {
        const range = document.createRange(); range.setStart(sep.firstChild!, 1); range.setEnd(sep.firstChild!, 2)
        const dot = range.getBoundingClientRect()
        return { before: dot.left - words[i].right, after: words[i + 1].left - dot.right }
      })
    })
    expect(dots).toHaveLength(2)
    for (const dot of dots) { expect(dot.before).toBeGreaterThanOrEqual(2); expect(Math.abs(dot.before - dot.after)).toBeLessThanOrEqual(1) }
    expect(Math.abs(dots[0].before - dots[1].before)).toBeLessThanOrEqual(1)
    expect(Math.abs(dots[0].after - dots[1].after)).toBeLessThanOrEqual(1)
    // Line two: the agent, the model, the host where the project spans hosts, a state that says something.
    const meta = (id: string) => page.locator(`[data-session-id="${id}"] .sess-meta`)
    await expect(meta('claude-run')).toHaveText('Claude · Opus 4.5 · dev-one · Running')
    await expect(meta('codex-parked')).toHaveText('Codex · gpt-5.2-codex-extra-high-reasoning-preview-build · dev-two')
    await expect(meta('grok-unseen')).toHaveText('Grok · grok-4-fast · dev-one')
    await expect(meta('offline')).toHaveText('Codex · gpt-5.2-codex · Host offline')
    await expect(meta('failed')).toHaveText('Claude · Haiku 4.5 · Failed')
    await expect(page.locator('.s-ny [data-session-id="asks"] .sess-meta')).toHaveText('Grok · grok-4 · Waiting on you')
    await expect(page.getByText(/^(Parked, resumes when you write|Host offline, resumes when it returns)$/)).toHaveCount(0)
    await expect(page.getByText('Resume', { exact: true })).toHaveCount(0)
    await expect(page.locator('.sess-where')).toHaveCount(0)
    // Grouped by hat under the hat's heading: no letter beside the title.
    await expect(page.locator('.srow .ui-hat-letter')).toHaveCount(0)
    // Short times from the fixed clock.
    const time = (id: string) => page.locator(`[data-session-id="${id}"] .sess-time`)
    await expect(time('claude-run')).toHaveText('now')
    await expect(time('codex-parked')).toHaveText('1h')
    await expect(time('grok-unseen')).toHaveText('6h')
    await expect(time('offline')).toHaveText('1d')
    await expect(time('codex-parked')).toHaveAttribute('title', '1h ago')
    // The long title and the long model are cut with an ellipsis; the agent's name never is.
    const cut = (selector: string) => page.locator(selector).evaluate(el => { const css = getComputedStyle(el); return css.textOverflow === 'ellipsis' && el.scrollWidth > el.clientWidth })
    expect(await cut('[data-session-id="codex-parked"] .sess-name')).toBe(true)
    expect(await cut('[data-session-id="codex-parked"] .sess-meta-rest')).toBe(true)
    expect(await page.locator('[data-session-id="codex-parked"] .sess-meta-agent').evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true)
    // Unseen: the dot and the bold title.
    await expect(page.locator('[data-session-id="grok-unseen"] .unseen-dot')).toBeVisible()
    expect(await page.locator('[data-session-id="grok-unseen"] .sess-name').evaluate(el => Number(getComputedStyle(el).fontWeight))).toBeGreaterThanOrEqual(600)
    // The menu: 44 x 44 inside its row, centred, over no neighbour.
    const menus = await boxes(page, '.srow .session-menu-btn')
    expect(menus).toHaveLength(7)
    const rowBoxes = await boxes(page, '.srow')
    for (const menu of menus) {
      expect(menu.w).toBeGreaterThanOrEqual(44); expect(menu.h).toBeGreaterThanOrEqual(44)
      const row = rowBoxes.find(r => r.y <= menu.y + 1 && menu.y + menu.h <= r.y + r.h + 1)!
      expect(row, `a row around the menu at ${menu.y}`).toBeTruthy()
      expect(menu.x + menu.w).toBeLessThanOrEqual(row.x + row.w + 0.5)
      expect(Math.abs((menu.y + menu.h / 2) - (row.y + row.h / 2))).toBeLessThanOrEqual(1.5)
    }
    // Nothing tappable in the list overlaps anything else tappable.
    const taps = await boxes(page, '.slist button, .slist a[href], .slist input')
    for (let i = 0; i < taps.length; i++) for (let j = i + 1; j < taps.length; j++) expect(overlaps(taps[i], taps[j]), `${taps[i].label} over ${taps[j].label}`).toBe(false)
    // The hat bar and the tabs: 44 px taps in less chrome.
    for (const box of await boxes(page, '.list-hats .hsw-b')) expect(box.h).toBeGreaterThanOrEqual(44)
    expect((await page.locator('.list-hats').boundingBox())!.height).toBeLessThanOrEqual(52)
    for (const box of await boxes(page, '.ui-tab')) expect(box.h).toBeGreaterThanOrEqual(44)
    // Project headings: one line; the path only for the two "parser" projects, its end in view; the counts in few words.
    for (const box of await boxes(page, '.project-toggle', true)) expect(box.h).toBeLessThanOrEqual(36)
    await expect(page.locator('.grp-path')).toHaveCount(2)
    await expect(page.locator('.grp-path')).toHaveText(['/srv/alpha/', '/srv/beta/'])
    expect(await page.locator('.grp-path').evaluateAll(els => els.map(el => getComputedStyle(el).direction))).toEqual(['rtl', 'rtl'])
    await expect(page.locator('.grp-path').first()).toHaveAttribute('title', '/srv/alpha/parser')
    await expect(page.locator('.project-summary')).toHaveText(['1 running · 3', '1 running · 4', '1'])
    await expect(page.locator('.grp-count')).toHaveText('2 running · 8')
    await expect(page.locator('.grp-host')).toHaveCount(0)
    await capture(page, `after-sessions-${width}-${theme}`)
    // A family: the chip beside the title is a 44 px tap; its children open under it with the same two lines.
    const chip = page.getByRole('button', { name: '↳ 2 children', exact: true })
    await expect(chip).toHaveAttribute('aria-description', '1 running · 1 idle')
    expect((await chip.boundingBox())!.height).toBeGreaterThanOrEqual(44)
    await chip.click()
    await expect(page.locator('.sess-child')).toHaveCount(2)
    await expect(page.locator('[data-session-id="child-a"] .sess-meta')).toHaveText('Codex · gpt-5.2-codex · Running')
    await expect(page.locator('[data-session-id="child-a"] .sess-branch')).toHaveText('↳')
    for (const box of await boxes(page, '.sess-child', true)) expect(box.h).toBeLessThanOrEqual(56)
    await spaced(false)
    // Why it failed: a 44 px tap beside both lines; the reason opens under them and the row grows only then.
    const why = page.getByRole('button', { name: 'Why it failed', exact: true })
    expect((await why.boundingBox())!.height).toBeGreaterThanOrEqual(44)
    await why.click()
    await expect(page.locator('[data-session-id="failed"] .sess-reason')).toHaveText('agent_not_logged_in')
    expect((await page.locator('[data-session-id="failed"]').boundingBox())!.height).toBeGreaterThan(56)
    await expect(page).toHaveURL(collector.origin + '/sessions')
    await capture(page, `after-family-${width}-${theme}`)
    await why.click()
    // Selecting: the boxes take the menu's place; the rows keep their height.
    await page.getByRole('button', { name: 'Select sessions', exact: true }).click()
    await expect(page.locator('.srow.sel')).toHaveCount(9)
    for (const box of await boxes(page, '.srow', true)) expect(box.h, box.label).toBeLessThanOrEqual(56)
    for (const box of await boxes(page, '.srow-check', true)) expect(box.h).toBeGreaterThanOrEqual(44)
    await spaced(true)
    await page.getByRole('checkbox', { name: 'Select Coordinator', exact: true }).check()
    // The selection bar: one line within the viewport, 44 px taps, the full names kept.
    const bar = page.getByRole('group', { name: 'Selected session actions', exact: true })
    const barBox = (await bar.boundingBox())!
    expect(barBox.height).toBeLessThanOrEqual(60); expect(barBox.x).toBeGreaterThanOrEqual(0); expect(barBox.x + barBox.width).toBeLessThanOrEqual(width)
    for (const name of ['Close selected', 'Clear selection', 'Done']) expect((await bar.getByRole('button', { name, exact: true }).boundingBox())!.height).toBeGreaterThanOrEqual(44)
    await expect(page.locator('.srow.sel.on')).toHaveCount(0)
    await capture(page, `after-select-${width}-${theme}`)
    await page.getByRole('button', { name: 'Done', exact: true }).click()
    await expect(page.locator('.srow.sel')).toHaveCount(0)
    // The row opens its session; the list comes back as it was, with no sideways scroll.
    await page.locator('[data-session-id="claude-run"] [data-session-link]').click()
    await expect(page).toHaveURL(/\/sessions\/claude-run$/)
    await page.goBack()
    await expect(page.locator('[data-session-id="claude-run"] .sess-meta')).toHaveText('Claude · Opus 4.5 · dev-one · Running')
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    // Grouped by host, the hat letter comes back beside the title.
    await page.getByRole('button', { name: 'Filters', exact: true }).click()
    await page.getByRole('combobox', { name: 'Group', exact: true }).selectOption('host')
    await page.getByRole('button', { name: 'Close filters', exact: true }).click()
    await expect(page.locator('.srow .ui-hat-letter')).toHaveCount(9)
    for (const box of await boxes(page, '.srow', true)) expect(box.h, box.label).toBeLessThanOrEqual(56)
    expect(unmatched).toEqual([])
  } finally { for (const stream of streams) await stream.abort().catch(() => {}); await ctx.close() }
})

test('the desktop keeps its cells, its sentences and its Resume', async ({ browser }) => {
  const ctx = await context(browser, 1280, 'light')
  const streams: Route[] = [], unmatched: string[] = []
  try {
    const page = await ctx.newPage()
    await open(page, 1280, 'light', streams, unmatched)
    await expect(page.locator('.srow-phone')).toHaveCount(0)
    await expect(page.locator('.sess-meta')).toHaveCount(0)
    await expect(page.locator('[data-session-id="claude-run"] .sess-agent > bdi')).toHaveText('Claude')
    await expect(page.locator('[data-session-id="claude-run"] .sess-machine')).toHaveText('dev-one')
    await expect(page.locator('[data-session-id="claude-run"] .sess-time')).toHaveText('30s ago')
    await expect(page.locator('[data-session-id="codex-parked"] .s-d')).toHaveText('Parked, resumes when you writeResume')
    await expect(page.locator('.grp-path')).toHaveCount(3)
    await expect(page.locator('.grp-count')).toHaveText('2 running · 8 total')
    // Across hats, the desktop keeps a letter beside every title.
    await expect(page.locator('.srow .ui-hat-letter')).toHaveCount(7)
    expect(unmatched).toEqual([])
  } finally { for (const stream of streams) await stream.abort().catch(() => {}); await ctx.close() }
})

// Screenshots alone, for a before/after pair from two binaries (`HENNERY_BIN`).
for (const [width, theme] of [[390, 'light'], [390, 'dark'], [1280, 'light'], [1280, 'dark']] as const) test(`captures the list at ${width}px ${theme}`, async ({ browser }) => {
  test.skip(!captures, 'HENNERY_PHONE_ROWS_CAPTURES is unset')
  const ctx = await context(browser, width, theme)
  const streams: Route[] = []
  try {
    const page = await ctx.newPage()
    await open(page, width, theme, streams, [])
    await capture(page, `${process.env.HENNERY_PHONE_ROWS_LABEL ?? 'shot'}-sessions-${width}-${theme}`)
  } finally { for (const stream of streams) await stream.abort().catch(() => {}); await ctx.close() }
})
