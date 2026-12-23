const { test, before, after } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const { execFileSync } = require('node:child_process')
const { _electron } = require('playwright-core')
const home = fs.mkdtempSync('/tmp/cadre-test-')
const one = path.join(home, '앱 프로젝트')
const two = path.join(home, 'docs')
const bin = path.resolve('target/debug/cadred')
const cli = path.resolve('target/debug/cadre')
process.env.CADRE_HOME = home
process.env.PATH = home + ':' + process.env.PATH
process.env.SHELL = '/bin/sh'
delete process.env.ELECTRON_RUN_AS_NODE
const { request } = require('../desktop/service.cjs')
const rpc = (op, args = {}) => request(bin, { op, ...args })
const config = async () => (await rpc('overview')).config
const run = async (payload = {}) =>
  rpc('send', { project: pid, prompt: 'Hello', model: 'chosen', provider: 'codex', ...payload })
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
async function finish(id) {
  for (let i = 0; i < 160; i++) {
    const t = (await rpc('chat', { id })).turns.at(-1)
    if (t.status !== 'running') return t
    await delay(50)
  }
  throw Error('request timeout')
}
let pid, other, workspace
before(async () => {
  fs.mkdirSync(one)
  fs.mkdirSync(two)
  const script = `#!${process.execPath}
const input=require('node:fs').readFileSync(0,'utf8')
if(input.includes('WAIT_FOREVER'))setTimeout(()=>{},45000)
else if(input.includes('BAD_PLAN'))console.log('[{"agent":"A","task":"first"},{"agent":"unknown","task":"bad"}]')
else if(input.includes('Split the user'))console.log('[{"agent":"A","task":"first"},{"agent":"B","task":"second"}]')
else if(input.includes('Summarize the completed'))console.log('combined '+process.argv.join(' '))
else console.log('test response '+input+' '+process.argv.join(' '))
`
  for (const name of ['codex', 'claude', 'gemini'])
    fs.writeFileSync(path.join(home, name), script, { mode: 0o755 })
  fs.writeFileSync(
    path.join(home, 'curl'),
    `#!${process.execPath}
const url=process.argv.at(-1)
console.log(url.includes('/commits/') ? JSON.stringify({sha:'a'.repeat(40)}) : url.includes('/git/trees/') ? JSON.stringify({tree:[{type:'blob',path:'skills/notes/SKILL.md'}]}) : '---\\nname: notes\\n---\\nSKILL_CHECK')
`,
    { mode: 0o755 },
  )
  workspace = (await config()).workspaces[0].id
  pid = await rpc('add', { path: one, workspace })
  other = await rpc('add', { path: two, workspace })
})
after(async () => {
  try {
    await rpc('shutdown')
  } finally {
    await delay(250)
    fs.rmSync(home, { recursive: true, force: true })
  }
})
test('Projects can be shared across workspaces. Stale or invalid layouts cannot lose data.', async () => {
  const c = await config()
  const workspaces = [
    ...c.workspaces,
    { id: 'other', name: '두 번째', projects: [pid], panes: [pid] },
  ]
  await rpc('layout', { workspaces, rev: c.rev })
  await assert.rejects(rpc('layout', { workspaces: [], rev: c.rev }))
  await assert.rejects(
    rpc('layout', { workspaces: [{ ...workspaces[1], panes: [other] }], rev: c.rev + 1 }),
  )
  assert.equal((await config()).workspaces.length, 2)
  assert.ok(execFileSync(cli, ['status'], { encoding: 'utf8' }).includes('앱 프로젝트'))
  assert.equal(fs.statSync(home).mode & 0o777, 0o700)
})
test('Pinned skill and local MCP stay on their assigned role. Direct and planned calls use the selected model.', async () => {
  await assert.rejects(rpc('discover', { repo: '../local' }))
  const found = await rpc('discover', { repo: 'example/test-skills' })
  await rpc('install', { repo: found.repo, sha: found.sha, path: found.paths[0] })
  const c = await config(),
    base = c.projects[0].base
  const agents = [
    { ...base, name: 'A', provider: 'claude', skills: [c.skills[0].id], servers: ['sample'] },
    { ...base, name: 'B', model: 'other' },
  ]
  await rpc('configure', {
    rev: c.rev,
    project: pid,
    base,
    agents,
    servers: [{ name: 'sample', command: '/usr/bin/false', args: [] }],
  })
  const direct = await run()
  const answer = (await finish(direct)).answers[0].text
  assert.match(answer, /--model chosen/)
  assert.doesNotMatch(answer, /SKILL_CHECK|--mcp-config/)
  await assert.rejects(run({ project: other, thread: direct }))
  await assert.rejects(run({ project: other, prompt: '@A review' }))
  await assert.rejects(run({ prompt: '@A @B review', write: true }))
  const named = await finish(await run({ prompt: '@A @B review' }))
  assert.equal(named.answers.length, 2)
  assert.match(named.answers[0].text, /SKILL_CHECK/)
  assert.match(named.answers[0].text, /--mcp-config/)
  assert.doesNotMatch(named.answers[1].text, /SKILL_CHECK|--mcp-config/)
  assert.match(named.summary, /combined.*chosen/)
  const planned = await finish(await run({ prompt: '병렬로 확인해' }))
  assert.deepEqual(
    planned.answers.map((a) => a.task),
    ['first', 'second'],
  )
  assert.equal(planned.status, 'done')
})
test('Cancel a running call and keep earlier chat turns', async () => {
  const id = await run({ project: other })
  await finish(id)
  await run({ project: other, thread: id, prompt: 'WAIT_FOREVER' })
  await assert.rejects(run({ project: other, thread: id }))
  await rpc('cancel', { id })
  assert.equal((await finish(id)).status, 'cancelled')
  assert.equal((await rpc('chat', { id })).turns[0].status, 'done')
})
test('A real PTY can be reattached in the same project', async () => {
  const size = { project: pid, rows: 22, cols: 80 }
  await rpc('termOpen', size)
  await rpc('termWrite', { project: pid, data: 'printf "term%s\\n" "inal-ok"\r' })
  await rpc('termOpen', size)
  let output = ''
  for (let i = 0; i < 30; i++) {
    const r = await rpc('termRead', { project: pid, offset: 0 })
    output = Buffer.from(r.bytes).toString()
    if (output.includes('terminal-ok')) break
    await delay(50)
  }
  await rpc('termClose', { project: pid })
  assert.match(output, /terminal-ok/)
})
test(
  'Electron workspace, new chat, terminal, tools, and isolated browser view',
  { timeout: 35000 },
  async () => {
    const app = await _electron.launch({
      executablePath: require('electron'),
      args: ['.'],
      env: process.env,
      timeout: 12000,
    })
    const messages = []
    try {
      const page = await app.firstWindow({ timeout: 7000 })
      page.setDefaultTimeout(4000)
      page.on('pageerror', (e) => messages.push(e.message))
      page.on('console', (m) => {
        if (m.type() === 'error') messages.push(m.text().slice(0, 240))
      })
      await page.locator('.pane').first().waitFor()
      assert.equal(await page.locator('.pane').count(), 2)
      await page.locator('.new').click()
      const box = page.locator('.pane').first()
      if (process.env.CADRE_SHOTS) await page.screenshot({ path: '/tmp/cadre-before.png' })
      await box.locator('textarea').fill('Desktop test')
      await box.getByRole('button', { name: '전송' }).click()
      await box.locator('.markdown').filter({ hasText: 'test response' }).first().waitFor()
      await box.locator('[title=터미널]').click()
      await box.locator('.xterm').waitFor()
      await box.locator('[title=숨기기]').click()
      await box.locator('[title=프로젝트\\ 설정]').click()
      await page.getByRole('button', { name: '@A', exact: true }).click()
      if (process.env.CADRE_SHOTS) await page.screenshot({ path: '/tmp/cadre-settings.png' })
      await page.getByRole('button', { name: '취소' }).click()
      await box.locator('[title=브라우저]').click()
      await page.getByLabel('웹 주소').fill('http://127.0.0.1:1')
      await page.getByLabel('웹 주소').press('Enter')
      await page.waitForTimeout(250)
      assert.equal(
        await app.evaluate(
          ({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].contentView.children.length,
        ),
        1,
      )
      await page.locator('[title="브라우저 닫기"]').click()
      assert.deepEqual(messages, [])
    } catch (e) {
      console.error(messages)
      throw e
    } finally {
      await app.close()
    }
  },
)

test('No jobs launched for unregistered assignments or a negative parallel instruction', async () => {
  const invalid = await finish(await run({ automatic: true, prompt: 'BAD_PLAN' }))
  assert.equal(invalid.status, 'error')
  assert.deepEqual(invalid.answers, [])
  assert.match(invalid.summary, /등록되지 않은/)
  const single = await finish(await run({ prompt: '병렬로 하지 말고 혼자 분석해' }))
  assert.equal(single.answers.length, 1)
  assert.equal(single.status, 'done')
})
test('Restart recovers interrupted calls without replaying them and preserves history and settings', async () => {
  const completed = await run({ project: other, provider: 'gemini' })
  assert.equal((await finish(completed)).status, 'done')
  const interrupted = await run({ prompt: 'WAIT_FOREVER' })
  await rpc('shutdown')
  await delay(450)
  const after = await config()
  assert.equal(after.skills[0].name, 'notes')
  assert.equal(after.projects[0].agents[0].name, 'A')
  assert.equal(after.workspaces.length, 2)
  assert.equal((await finish(completed)).status, 'done')
  const old = await finish(interrupted)
  assert.equal(old.status, 'interrupted')
  assert.equal(
    old.answers.some((a) => a.status === 'running'),
    false,
  )
})
