// The scheduler against the real binary, host and agent process: the hat's
// switch, the tool the agent gets, the block above the message field, and a
// turn that runs when its minute has passed.
import { expect, test } from '@playwright/test'
import { existsSync, mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { startCollector } from './collector'
import { fakeAgent, testHost } from './host'

const SOON = 'Check PR 214 again. If CI is green and a review approved it, merge it. If not, schedule the next look in 15 minutes.'

test('a session schedules its own turns and the operator edits, runs and cancels them', async ({ browser }, testInfo) => {
  test.setTimeout(240_000)
  const scratch = mkdtempSync(join(tmpdir(), 'hennery-scheduled-'))
  const receipt = join(scratch, 'adapter.jsonl')
  const collector = await startCollector()
  const host = testHost(fakeAgent('claude', { chunks: ['Not ready yet: one check still runs.'], session_log: receipt, log_prompts: true }))
  const context = await browser.newContext({ baseURL: collector.origin, viewport: { width: 1280, height: 860 }, deviceScaleFactor: 2 })
  try {
    const page = await context.newPage(), headers = { Origin: collector.origin }
    const records = () => existsSync(receipt) ? readFileSync(receipt, 'utf8').trim().split('\n').filter(Boolean).map(line => JSON.parse(line)) : []
    const prompts = (text: string) => records().filter(row => row.method === 'session/prompt' && JSON.stringify(row.params.prompt).includes(text)).length
    const shot = (name: string) => page.screenshot({ path: testInfo.outputPath(`${name}.png`) })
    expect((await page.request.post('/api/setup', { headers, data: { token: new URL(collector.setupLink).hash.slice(1), password: 'correct horse battery staple', public_url: collector.origin } })).status()).toBe(201)
    const pairing = await (await page.request.post('/api/hosts/pairing-codes', { headers })).json()
    expect(await host.join(`hennery host join ${collector.origin} ${pairing.code}`, ['--name', 'Workstation', '--no-runtime'])).toBe(0)
    host.run()
    let hostId = '', hatId = ''
    await expect(async () => {
      const [row] = await (await page.request.get('/api/hosts')).json()
      expect(row.connected).toBe(true); hostId = row.host_id; hatId = row.default_hat_id
    }).toPass({ timeout: 30_000 })
    const started = await page.request.post('/api/sessions', { headers, data: { host_id: hostId, agent: 'claude', cwd: realpathSync(host.dir) } })
    expect(started.status()).toBe(202)
    const session = (await started.json()).session_id
    await expect.poll(() => records().some(row => row.method === 'session/new')).toBe(true)
    const server = records().find(row => row.method === 'session/new').params.mcpServers.find((s: { name: string }) => s.name === 'hennery_schedule')
    const rpc = async (method: string, params: object) => {
      const response = await page.request.post(server.url, {
        headers: { Authorization: server.headers.find((h: { name: string }) => h.name.toLowerCase() === 'authorization').value, Accept: 'application/json' },
        data: { jsonrpc: '2.0', id: 1, method, params },
      })
      expect(response.status()).toBe(200)
      return (await response.json()).result
    }
    await rpc('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'agent', version: '1' } })
    const schedule = (prompt: string, in_minutes: number) => rpc('tools/call', { name: 'session_schedule_turn', arguments: { prompt, in_minutes } })

    // Off until the operator turns it on, on the hat's own page.
    expect(JSON.stringify(await schedule(SOON, 1))).toContain('scheduling_disabled')
    await page.goto(`/settings/hats/${hatId}`)
    const permit = page.getByRole('switch', { name: 'Sessions can schedule their own turns', exact: true })
    await expect(permit).not.toBeChecked()
    await permit.click()
    await expect(permit).toBeChecked()
    await permit.scrollIntoViewIfNeeded()
    await shot('hat')

    await page.goto(`/sessions/${session}`)
    const field = page.getByRole('textbox', { name: 'Prompt', exact: true })
    await field.fill('Look after PR 214 until it can be merged.')
    await page.getByRole('button', { name: 'Send', exact: true }).click()
    await expect(page.getByText('Not ready yet: one check still runs.', { exact: true })).toHaveCount(1)

    expect((await schedule(SOON, 1)).isError).toBe(false)
    const due = Date.now() + 60_000
    const list = page.getByRole('region', { name: 'Scheduled turns', exact: true })
    const blocks = list.locator('details.sched')
    await expect(blocks).toHaveCount(1)
    await expect(blocks.first()).not.toHaveAttribute('open')
    await expect(blocks.first().locator('.sched-start')).toHaveText(SOON)
    await shot('closed')
    expect((await schedule('Post the release notes.', 90)).isError).toBe(false)
    await expect(blocks).toHaveCount(2)
    await blocks.first().locator('summary').click()
    await shot('open')

    // On a phone nothing runs off the side.
    await page.setViewportSize({ width: 390, height: 844 })
    await expect(page.locator('.ui-status-sched')).toHaveCount(0)
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
    await blocks.first().locator('summary').click()
    await shot('phone')
    await page.setViewportSize({ width: 1280, height: 860 })
    await page.emulateMedia({ colorScheme: 'dark' })
    await shot('dark')
    await page.emulateMedia({ colorScheme: 'light' })

    // The later one: edited, then run at the operator's word.
    await blocks.nth(1).locator('summary').click()
    await blocks.nth(1).getByRole('button', { name: 'Edit', exact: true }).click()
    const editor = list.getByRole('form', { name: 'Edit scheduled turn', exact: true })
    await editor.getByRole('textbox', { name: 'Scheduled message', exact: true }).fill('Draft the release notes.')
    await shot('edit')
    await editor.getByRole('button', { name: 'Save', exact: true }).click()
    await expect(blocks.nth(1).locator('.sched-start')).toHaveText('Draft the release notes.')
    await blocks.nth(1).locator('summary').click()
    await blocks.nth(1).getByRole('button', { name: 'Run now', exact: true }).click()
    await expect.poll(() => prompts('Draft the release notes.')).toBe(1)
    expect(prompts('Post the release notes.')).toBe(0)

    // The first one: by itself, once, and not before its time.
    await expect(blocks).toHaveCount(1)
    if (Date.now() < due - 2000) expect(prompts('Check PR 214 again.')).toBe(0)
    await expect.poll(() => prompts('Check PR 214 again.'), { timeout: 90_000 }).toBe(1)
    expect(Date.now()).toBeGreaterThanOrEqual(due - 2000)
    await expect(list).toBeHidden()
    await expect(page.locator('details.sched-ran')).toHaveCount(2)
    await expect(page.getByText('Not ready yet: one check still runs.', { exact: true })).toHaveCount(3)
    await shot('ran')

    // Cancelled one by one, and all of them with the hat's switch.
    for (const minutes of [5, 10, 15]) expect((await schedule(`Look again (${minutes})`, minutes)).isError).toBe(false)
    await expect(blocks).toHaveCount(2)
    await list.getByRole('button', { name: /^1 more, / }).click()
    await expect(blocks).toHaveCount(3)
    await blocks.first().locator('summary').click()
    await blocks.first().getByRole('button', { name: 'Cancel this turn', exact: true }).click()
    await expect(blocks).toHaveCount(2)
    expect((await page.request.put(`/api/hats/${hatId}/scheduled-turns`, { headers, data: { enabled: false } })).ok()).toBe(true)
    await expect(list).toBeHidden()
    expect(prompts('Look again')).toBe(0)
  } finally {
    await context.close()
    await host.stop()
    await collector.stop()
    rmSync(scratch, { recursive: true, force: true })
  }
})
