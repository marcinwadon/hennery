// A turn of thousands of entries in a real browser, against the real
// binary (redesign 2026-12 §5.1): the scripted agent makes 3,000 entries
// in one turn (a tool call and a message, 1,500 times over), then the
// final answer. The session opens at its end with the answer in view, the
// strip names the turn, older entries load on scrolling up while the rows
// on screen stay where they are (through a later change of height above
// them too, which jsdom cannot see), the strip goes to the message that
// started the turn loading what lies between, new entries while scrolled
// up show "Latest" and leave the view, and the hat's limit puts its card
// in place of the button.
import { expect, test, type Page } from '@playwright/test'
import { existsSync, mkdirSync, realpathSync } from 'node:fs'
import { join } from 'node:path'
import { startCollector, type Collector } from './collector'
import { FAKE_ACP, fakeAgent, testHost, type TestHost } from './host'

const PASSWORD = 'correct horse battery staple'
const PROMPT = 'Address the review comments on #854 and get CI green. Keep the public API as it is.'
const ROUNDS = 1500
const ANSWER = 'All done: CI is green and the review comments are addressed.'
const SCRIPT = {
  prompt_updates: [
    { sessionUpdate: 'tool_call', toolCallId: 'run-{n}', title: 'Ran command {n}', kind: 'execute', status: 'completed' },
    { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'Step {n}: checked the build output and moved on.' } },
  ],
  prompt_updates_repeat: ROUNDS,
  chunks: [`\n\n${ANSWER}\n`],
  chunk_delay_ms: 0,
}

/** The row at the top of the transcript's view, and where its top is. */
async function anchor(page: Page): Promise<{ id: string; top: number }> {
  return page.evaluate(() => {
    const el = document.querySelector<HTMLElement>('.transcript')!
    const edge = el.getBoundingClientRect().top
    for (const row of el.querySelectorAll<HTMLElement>('.entry[data-item-id]')) {
      const box = row.getBoundingClientRect()
      if (box.bottom > edge + 1) return { id: row.dataset.itemId!, top: Math.round(box.top - edge) }
    }
    throw new Error('no row in view')
  })
}

async function topOf(page: Page, id: string): Promise<number> {
  return page.evaluate((id) => {
    const el = document.querySelector<HTMLElement>('.transcript')!
    const row = el.querySelector<HTMLElement>(`.entry[data-item-id="${id}"]`)!
    return Math.round(row.getBoundingClientRect().top - el.getBoundingClientRect().top)
  }, id)
}

test.describe('a turn of thousands of entries', () => {
  test.describe.configure({ mode: 'serial' })
  let collector: Collector
  let host: TestHost
  let page: Page
  let project: string
  /** Errors the page threw (a render loop shows here, not in a locator). */
  const pageErrors: string[] = []

  test.beforeAll(async ({ browser }) => {
    if (!existsSync(FAKE_ACP)) throw new Error(`no ${FAKE_ACP}: cargo build -p hennery -p hennery-testkit --bins`)
    collector = await startCollector()
    host = testHost(fakeAgent('claude', SCRIPT))
    project = join(realpathSync(host.dir), 'platform')
    mkdirSync(project)
    const context = await browser.newContext({ baseURL: collector.origin, viewport: { width: 1280, height: 900 } })
    page = await context.newPage()
    page.on('pageerror', error => pageErrors.push(error.message))
  })

  test.afterAll(async () => {
    try { await page?.context().close() } finally {
      try { await host?.stop() } finally { await collector?.stop() }
    }
  })

  test('set up, sign in, pair the host', async () => {
    await page.goto(collector.setupLink)
    await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
    await page.getByLabel('Password again', { exact: true }).fill(PASSWORD)
    await page.getByRole('button', { name: 'Set up', exact: true }).click()
    await expect(page.getByRole('heading', { name: 'Hennery is ready', exact: true })).toBeVisible()
    await page.getByRole('button', { name: 'Skip for now', exact: true }).click()
    await expect(page).toHaveURL(`${collector.origin}/sessions`)
    await page.goto('/hosts')
    await page.getByRole('button', { name: 'Add host', exact: true }).click()
    const command = (await page.getByLabel('Pairing command', { exact: true }).textContent())!
    expect(await host.join(command, ['--name', 'e2e host', '--no-runtime'])).toBe(0)
    await expect(page.getByText('Paired: e2e host', { exact: true })).toBeVisible({ timeout: 15_000 })
    host.run()
    await expect(async () => {
      await page.reload()
      await expect(page.getByRole('listitem', { name: 'e2e host', exact: true }).getByText('Online', { exact: true })).toBeVisible({ timeout: 1000 })
    }).toPass({ timeout: 20_000 })
  })

  test('the session opens at the end of the turn, with the final answer, and the strip names the turn', async () => {
    test.setTimeout(180_000)
    await page.getByRole('link', { name: 'New session', exact: true }).click()
    const form = page.getByRole('form', { name: 'New session', exact: true })
    await form.getByRole('combobox').fill(project)
    await form.getByRole('textbox', { name: /^First message/ }).fill(PROMPT)
    await form.getByRole('button', { name: 'Start session', exact: true }).click()
    await expect(page).toHaveURL(new RegExp(`^${collector.origin}/sessions/[^/?#]+$`), { timeout: 45_000 })
    // The whole turn through the host and the collector.
    await expect(page.getByText(ANSWER, { exact: true })).toBeVisible({ timeout: 120_000 })
    await expect(page.locator('.session-head .badge')).toHaveText('Idle', { timeout: 30_000 })
    // Opened by entries, a page of them, not the turn's 3,000: the end in
    // view; two more pages come by themselves after it (the next test).
    const pages: string[] = []
    const onRequest = (request: import('@playwright/test').Request) => { const url = new URL(request.url()); if (/^\/api\/view\/sessions\/[^/]+$/.test(url.pathname) && url.searchParams.has('entries')) pages.push(url.search) }
    page.on('request', onRequest)
    await page.reload()
    await expect(page.getByText(ANSWER, { exact: true })).toBeInViewport({ timeout: 30_000 })
    expect(pages[0]).toBe('?entries=100')
    await expect.poll(() => pages.length, { timeout: 15_000 }).toBe(3)
    expect(pages.slice(1).every(query => query.startsWith('?entries=100&before='))).toBe(true)
    await expect.poll(() => page.locator('.entry').count()).toBeGreaterThan(140)
    expect(await page.locator('.entry').count()).toBeLessThan(340)
    page.off('request', onRequest)
    await expect(page.locator('.turn-strip-button')).toContainText('Address the review comments on #854')
    await expect(page.locator('.turn-strip-button .turn-strip-when')).toHaveText(/, (under a minute|\d+ min|\d+ h)/)
    await expect(page.getByRole('button', { name: 'Load older entries' })).toBeAttached()
    // The strip's message is not loaded: the first row is deep in the turn.
    await expect(page.locator('.bubble.user')).toHaveCount(0)
  })

  test('two older pages come by themselves once the first is shown, and the view stays where it is', async () => {
    test.setTimeout(120_000)
    const transcript = page.locator('.transcript')
    const rows = () => page.locator('.entry').count()
    const olderPages = /\/api\/view\/sessions\/[^/?]+\?.*before=/
    const asked: string[] = []
    const onRequest = (request: import('@playwright/test').Request) => { if (olderPages.test(request.url())) asked.push(request.url()) }
    page.on('request', onRequest)
    // Each older page takes a moment: long enough to look between them.
    await page.route(olderPages, async route => { await new Promise(r => setTimeout(r, 600)); await route.fallback() })
    try {
      // At the end: before, between the pages and after, the end is in
      // view, and nothing says a page is on its way.
      await page.reload()
      await expect(page.getByText(ANSWER, { exact: true })).toBeInViewport({ timeout: 30_000 })
      const first = await rows()
      const gap = () => transcript.evaluate(el => el.scrollHeight - el.scrollTop - el.clientHeight)
      expect(await gap()).toBeLessThanOrEqual(1)
      await expect.poll(() => asked.length, { timeout: 10_000 }).toBe(1)
      await expect(page.locator('.history-skeleton')).toHaveCount(0)
      await expect(page.getByRole('button', { name: 'Load older entries' })).toBeAttached()
      await expect(page.getByRole('button', { name: 'Load older entries' })).not.toHaveAttribute('aria-busy')
      await expect.poll(rows, { timeout: 30_000 }).toBeGreaterThan(first + 150)
      await expect.poll(() => asked.length, { timeout: 10_000 }).toBe(2)
      await page.evaluate(() => new Promise(requestAnimationFrame))
      expect(await gap()).toBeLessThanOrEqual(1)
      await expect(page.locator('.history-skeleton')).toHaveCount(0)
      // Two pages, and no third.
      await page.waitForTimeout(1500)
      expect(asked).toHaveLength(2)

      // Scrolled up before the pages come: the row at the top of the view
      // stays where it is, and so do the focus and the selection.
      asked.length = 0
      await page.reload()
      await expect(page.getByText(ANSWER, { exact: true })).toBeInViewport({ timeout: 30_000 })
      const before = await rows()
      // A way up, but not near the top (that would ask for the page itself).
      await transcript.evaluate(el => { el.scrollTop = el.scrollHeight - 2 * el.clientHeight })
      await page.locator('.composer textarea').focus()
      const was = await anchor(page)
      const selected = await page.evaluate((id) => {
        const row = document.querySelector<HTMLElement>(`.entry[data-item-id="${id}"]`)!
        document.getSelection()!.selectAllChildren(row)
        return document.getSelection()!.toString()
      }, was.id)
      expect(selected.length).toBeGreaterThan(0)
      await expect.poll(rows, { timeout: 30_000 }).toBeGreaterThan(before + 150)
      await page.evaluate(() => new Promise(requestAnimationFrame))
      expect(Math.abs((await topOf(page, was.id)) - was.top)).toBeLessThanOrEqual(1)
      expect(await page.evaluate(() => document.activeElement?.tagName)).toBe('TEXTAREA')
      expect(await page.evaluate(() => document.getSelection()!.toString())).toBe(selected)
      await page.waitForTimeout(1500)
      expect(asked).toHaveLength(2)
      // Back at the end, as the next test expects to find the view.
      await page.evaluate(() => document.getSelection()?.removeAllRanges())
      await transcript.evaluate(el => { el.scrollTop = el.scrollHeight })
      await expect.poll(gap).toBeLessThanOrEqual(1)
    } finally {
      page.off('request', onRequest)
      await page.unroute(olderPages)
    }
  })

  test('older entries load on scrolling up, and the rows on screen stay where they were', async () => {
    const transcript = page.locator('.transcript')
    const rows = () => page.locator('.entry').count()
    const before = await rows()
    // Near the top, not at it: the page before loads, the reader stays.
    // A change of size while the view is at the end (fonts, images) puts
    // it back at the end: scroll again until the load is under way.
    let was = { id: '', top: 0 }
    await expect.poll(async () => {
      const n = await rows()
      if (n > before) return n
      const atEnd = await transcript.evaluate(el => el.scrollTop + el.clientHeight >= el.scrollHeight - 1)
      if (atEnd) await transcript.evaluate(el => { el.scrollTop = 300 })
      was = await anchor(page)
      return n
    }, { timeout: 30_000 }).toBeGreaterThan(before + 50)
    expect(was.id).not.toBe('')
    // A frame for the layout after the rows went in.
    await page.evaluate(() => new Promise(requestAnimationFrame))
    expect(Math.abs((await topOf(page, was.id)) - was.top)).toBeLessThanOrEqual(1)
    // A change of height above the view after the fact (an image that
    // finished loading, a group opened): the row in view still does not move.
    await page.evaluate((id) => {
      const el = document.querySelector<HTMLElement>('.transcript')!
      const rows = [...el.querySelectorAll<HTMLElement>('.entry[data-item-id]')]
      const at = rows.findIndex(row => row.dataset.itemId === id)
      rows[Math.max(0, at - 3)].style.paddingTop = '420px'
    }, was.id)
    await page.evaluate(() => new Promise(requestAnimationFrame))
    await page.evaluate(() => new Promise(requestAnimationFrame))
    expect(Math.abs((await topOf(page, was.id)) - was.top)).toBeLessThanOrEqual(1)
    // A tool call above the view opened: the same.
    const above = page.locator('.entry').nth(0).locator('.tool-line').first()
    if (await above.count()) {
      await above.evaluate(el => (el as HTMLElement).click())
      await page.evaluate(() => new Promise(requestAnimationFrame))
      await page.evaluate(() => new Promise(requestAnimationFrame))
      expect(Math.abs((await topOf(page, was.id)) - was.top)).toBeLessThanOrEqual(1)
    }
  })

  test('the strip goes to the message that started the turn, loading what lies between', async () => {
    test.setTimeout(120_000)
    await page.locator('.turn-strip-button').click()
    await expect(page.locator('.bubble.user')).toHaveText(PROMPT, { timeout: 60_000 })
    await expect(page.locator('.bubble.user')).toBeInViewport()
    await expect(page.locator('.turn-strip-button')).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'Load older entries' })).toHaveCount(0)
    await expect(page.getByText(/^Session started, /)).toBeVisible()
  })

  test('new entries while scrolled up show “Latest” and leave the view where it is', async () => {
    test.setTimeout(180_000)
    const transcript = page.locator('.transcript')
    await transcript.evaluate(el => { el.scrollTop = 600 })
    // Scrolling past the prompt restores the turn strip on the next scroll
    // event. Its extra padding changes scrollTop while keeping the row still.
    // Measure the effect of incoming entries after that layout change.
    await expect(page.locator('.turn-strip-button')).toBeVisible()
    const before = await transcript.evaluate(el => el.scrollTop)
    const row = await anchor(page)
    await page.locator('.composer textarea').fill('Once more, please.')
    await page.getByRole('button', { name: 'Send', exact: true }).click()
    const pill = page.getByRole('button', { name: /^Latest/ })
    await expect(pill).toBeVisible({ timeout: 60_000 })
    await expect(pill).toContainText(/\d+ new entr/)
    expect(await transcript.evaluate(el => el.scrollTop)).toBe(before)
    expect(await anchor(page)).toEqual(row)
    await pill.click()
    await expect(pill).toHaveCount(0, { timeout: 10_000 })
    await expect.poll(() => transcript.evaluate(el => el.scrollHeight - el.scrollTop - el.clientHeight)).toBeLessThan(100)
    await expect(page.getByText(ANSWER, { exact: true }).last()).toBeVisible({ timeout: 120_000 })
    await expect(page.locator('.session-head .badge')).toHaveText('Idle', { timeout: 30_000 })
  })

  test('the hat’s limit puts its card in place of the button; “Load them anyway” lifts it here', async () => {
    const hats = await (await page.request.get('/api/hats')).json() as { id: string; name: string }[]
    const hat = hats[0]
    // The server wants `Origin` on a write (the browser sends it; the API context does not by itself).
    const headers = { Origin: collector.origin }
    expect((await page.request.post('/api/auth/step-up/password', { data: { password: PASSWORD }, headers })).ok()).toBe(true)
    const put = await page.request.put(`/api/hats/${encodeURIComponent(hat.id)}/history`, { data: { entries_per_turn: 100 }, headers })
    expect(put.status()).toBe(200)
    expect(await put.json()).toEqual({ entries_per_turn: 100 })
    await page.reload()
    await expect(page.getByText(ANSWER, { exact: true }).last()).toBeInViewport({ timeout: 30_000 })
    const card = page.getByRole('region', { name: 'History limit reached' })
    await page.locator('.transcript').evaluate(el => { el.scrollTop = 0 })
    await expect(card).toContainText(`Limit reached: 100 entries per turn in ${hat.name}`)
    await expect(card).toContainText(/[\d,]+ older entries of this turn are saved but not loaded\./)
    await expect(page.getByRole('button', { name: 'Load older entries' })).toHaveCount(0)
    await expect(card.getByRole('link', { name: 'Change the limit' })).toHaveAttribute('href', `/settings/hats/${encodeURIComponent(hat.id)}`)
    const rows = await page.locator('.entry').count()
    await card.getByRole('button', { name: 'Load them anyway' }).click()
    await expect(card).toHaveCount(0)
    await page.locator('.transcript').evaluate(el => { el.scrollTop = 0 })
    await expect.poll(() => page.locator('.entry').count(), { timeout: 30_000 }).toBeGreaterThan(rows)
    // The hat page shows the limit as set.
    await page.goto(`/settings/hats/${encodeURIComponent(hat.id)}`)
    const group = page.getByRole('region', { name: `Conversation history in ${hat.name}` })
    await expect(group.getByRole('switch', { name: 'Limit entries per turn' })).toBeChecked()
    await expect(group.getByRole('spinbutton', { name: 'Custom entries per turn' })).toHaveValue('100')
  })

  test('the page threw nothing on the way', async () => {
    // The strip's coming and going once moved the rows under it and so
    // the row at the top, and so the strip: React gave up with "Maximum
    // update depth exceeded" and the view went blank.
    expect(pageErrors).toEqual([])
  })
})
