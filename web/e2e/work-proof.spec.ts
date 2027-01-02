// Real browser, collector and paired host. PATH contains only this fixture.
// No installed gh, Git credentials, project checkout or agent is needed.
import { test, expect } from '@playwright/test'
import { createHash } from 'node:crypto'
import { existsSync, readFileSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { startCollector } from './collector'
import { testHost } from './host'

function fixture(bin: string, moved = false) {
  const head = 'a'.repeat(40), tree = 'b'.repeat(40)
  const bytes = Buffer.from(JSON.stringify({ version: '1.2.3', scripts: { test: 'exit 1' }, privateField: 'never-forward' }))
  const lock = Buffer.from(JSON.stringify({version:'1.2.3',packages:{'':{version:'1.2.3'}},privateField:'never-forward'}))
  const lockId = createHash('sha1').update('blob ' + lock.length + '\0').update(lock).digest('hex')
  const blob = createHash('sha1').update('blob ' + bytes.length + '\0').update(bytes).digest('hex')
  const url = 'https://github.com/fake/widget/pull/7'
  const updated = '2026-01-11T01:00:00Z'
  const data = {
    'repos/fake/widget/issues/7': { html_url: url, number: 7, node_id: 'P7', title: 'Update', body: 'Package', state: 'open', updated_at: updated, pull_request: {}, labels: [], assignees: [] },
    graphql: { data: { repository: { pullRequest: { number: 7, url, title: 'Update', body: 'Package', state: 'OPEN', updatedAt: updated, headRefOid: head,
      commits: { nodes: [{ commit: { statusCheckRollup: null } }] }, reviewDecision: null } } } },
    'repos/fake/widget/pulls/7': { number: 7, state: 'open', head: { sha: moved ? 'f'.repeat(40) : head }, base: { sha: 'c'.repeat(40), repo: { full_name: 'fake/widget' } } },
    ['repos/fake/widget/git/commits/' + head]: { sha: head, tree: { sha: tree } },
    ['repos/fake/widget/git/trees/' + tree]: { sha: tree, truncated: false, tree: [{ path: 'package.json', type: 'blob', mode: '100644', size: bytes.length, sha: blob },
      { path: 'package-lock.json', type: 'blob', mode: '100644', size: lock.length, sha: lockId }] },
    ['repos/fake/widget/git/blobs/' + lockId]: { sha: lockId, size: lock.length, encoding: 'base64', content: lock.toString('base64') },
    ['repos/fake/widget/git/blobs/' + blob]: { sha: blob, size: bytes.length, encoding: 'base64', content: bytes.toString('base64') },
  }
  writeFileSync(join(bin, 'gh'), '#!' + process.execPath + '\n' +
    'const routes = ' + JSON.stringify(data) + '\n' +
    'const [api, flag, host, path, ...args] = process.argv.slice(2)\n' +
    'if (api !== "api" || flag !== "--hostname" || host !== "github.com" || !routes[path]) process.exit(1)\n' +
    'if (path === "graphql") require("node:fs").readFileSync(0); else if (args.length) process.exit(1)\n' +
    'if (path.includes("/git/") && (process.env.GH_TOKEN !== "fixture-only" || process.env.OTHER_SECRET)) process.exit(2)\n' +
    'if (path.endsWith("' + lockId + '") && require("node:fs").existsSync(' + JSON.stringify(join(bin, 'pause')) + ')) {\n' +
    '  require("node:fs").writeFileSync(' + JSON.stringify(join(bin, 'pid')) + ', String(process.pid)); setInterval(() => {}, 1000)\n' +
    '} else console.log(JSON.stringify(routes[path]))\n', { mode: 0o700 })
  return { url, blob, lockId }
}

for (const width of [390, 1440]) test('Verify a pinned manifest and revoke the receipt at ' + width + 'px', async ({ browser }) => {
  const bin = mkdtempSync(join(tmpdir(), 'work-observer-'))
  const { url, blob, lockId } = fixture(bin)
  const app = await startCollector()
  const host = testHost({ agentEnv: { PATH: bin, GH_TOKEN: 'fixture-only', OTHER_SECRET: 'never-forward' } })
  const ctx = await browser.newContext({ baseURL: app.origin, viewport: { width, height: 844 } })
  try {
    const headers = { origin: app.origin }
    const setup = await ctx.request.post('/api/setup', { headers, data: {
      token: new URL(app.setupLink).hash.slice(1), password: 'correct horse battery staple', public_url: app.origin,
    } })
    expect(setup.status()).toBe(201)
    const code = await (await ctx.request.post('/api/hosts/pairing-codes', { headers })).json()
    expect(await host.join('hennery host join ' + app.origin + ' ' + code.code, ['--name', 'Proof host', '--no-runtime'])).toBe(0)
    host.run()
    await expect.poll(async () => (await (await ctx.request.get('/api/hosts')).json())[0].connected).toBe(true)
    const page = await ctx.newPage()
    await page.goto('/work')
    await page.getByRole('link', { name: 'Delegate linked work', exact: true }).click()
    const dialog = page.getByRole('dialog', { name: 'Delegate linked work', exact: true })
    await dialog.getByLabel('Issue or pull request URL', { exact: true }).fill(url)
    await dialog.getByLabel('Read once with GitHub CLI', { exact: true }).selectOption({ label: 'Proof host' })
    await dialog.getByLabel('Local task', { exact: true }).fill('Inspect package')
    await dialog.getByLabel('Scope of work', { exact: true }).fill('Read manifest')
    await dialog.getByLabel('Done when', { exact: true }).fill('Package version is 1.2.3')
    await dialog.getByRole('button', { name: 'Read once and delegate', exact: true }).click()
    const panel = page.getByRole('region', { name: 'Package version check', exact: true })
    const verify = panel.getByRole('button', { name: 'Verify package version once', exact: true })
    await expect(verify).toBeDisabled()
    await panel.getByLabel('Expected package version', { exact: true }).fill('1.2.3')
    await verify.click()
    await expect(panel).toContainText('Package version matched.')
    await panel.locator('summary').click()
    await expect(panel).toContainText(blob)
    expect(await page.locator('.wk-page').evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true)
    const here = new URL(page.url()).searchParams
    const base = '/api/hats/' + here.get('hat') + '/work/tickets/' + here.get('ticket')
    const read = async () => (await ctx.request.get(base + '/execution')).json()
    const execution = await read()
    expect(execution.attempts).toEqual([])
    expect(execution.origin.verification.evidence.blob).toBe(blob)
    expect(JSON.stringify(execution)).not.toContain('never-forward')
    await page.reload()
    await panel.getByRole('button', { name: 'Revoke check', exact: true }).click()
    await expect(panel).toContainText('Check revoked.')
    expect((await read()).origin.verification.evidence).toBeUndefined()
    const both = panel.getByRole('button', { name: 'Verify both files in isolation', exact: true })
    if (process.platform === 'linux' && ['x64', 'arm64'].includes(process.arch)) {
      await panel.getByLabel('Expected package version', { exact: true }).fill('1.2.3')
      await expect(both).toBeEnabled()
      await both.click()
      await expect(panel).toContainText('Isolated manifest and lockfile · Package version matched.')
      await panel.locator('summary').click()
      await expect(panel).toContainText(lockId)
      expect(await page.locator('.wk-page').evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true)
      const checked = await read()
      expect(checked.origin.verification.evidence.isolated.command).toBe('npm.lock_version.v1')
      expect(JSON.stringify(checked)).not.toMatch(/never-forward|fixture-only/)
      expect(checked.attempts).toEqual([])
      // Withdraw consent while the trusted broker is still reading the lock blob.
      writeFileSync(join(bin, 'pause'), '')
      await panel.getByLabel('Expected package version', { exact: true }).fill('1.2.3')
      await both.click()
      await expect.poll(() => existsSync(join(bin, 'pid'))).toBeTruthy()
      const pid = Number(readFileSync(join(bin, 'pid'), 'utf8'))
      const active = (await read()).origin.verification
      expect(active.state).toBe('proof.running')
      expect((await ctx.request.post(base + '/proof/' + active.sequence + '/revoke', { headers, data: {} })).ok()).toBe(true)
      await expect.poll(() => existsSync('/proc/' + pid)).toBeFalsy()
      await page.reload()
      await expect(panel).toContainText('Check revoked.')
      expect((await read()).origin.verification.evidence).toBeUndefined()
    } else {
      await expect(both).toHaveCount(0)
    }
    fixture(bin, true)
    await panel.getByLabel('Expected package version', { exact: true }).fill('1.2.3')
    await verify.click()
    await expect(panel).toContainText('Read the source again before checking.')
    await expect(verify).toHaveCount(0)
    const stale = await read()
    expect(stale.origin.verification.state).toBe('proof.stale')
    expect(stale.origin.verification.evidence).toBeUndefined()
    expect(stale.attempts).toEqual([])
  } finally {
    await ctx.close()
    await host.stop()
    await app.stop()
    rmSync(bin, { recursive: true, force: true })
  }
})
