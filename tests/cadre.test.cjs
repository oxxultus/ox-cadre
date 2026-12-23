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
const fixtureRepo = 'example/cadre'
const checkout = path.join(home, 'feature-branch')
let pid, other, workspace, alternate
before(async () => {
  fs.mkdirSync(one)
  fs.mkdirSync(two)
  fs.mkdirSync(checkout)
  execFileSync('/usr/bin/git', ['init', '-q', '-b', 'main'], { cwd: one })
  execFileSync(
    '/usr/bin/git',
    ['remote', 'add', 'origin', 'git@github.com:' + fixtureRepo + '.git'],
    { cwd: one },
  )
  fs.writeFileSync(
    path.join(home, 'gh'),
    `#!${process.execPath}
const [type,op,number,...args]=process.argv.slice(2)
const repo=args.at(-1)
if(repo!=='github.com/example/cadre'){
  console.error('gh auth login'); process.exit(1)
}
const pr=type==='pr'
const row={number:op==='list'?12:Number(number),title:pr?'작업 폴더 표시':'검색 필터',author:{login:'tester'},state:'OPEN',updatedAt:'2026-12-20T10:20:00Z',headRefName:'feature',baseRefName:'main',changedFiles:1,files:[{path:'ui/main.tsx',additions:3,deletions:0}],statusCheckRollup:[{name:'test',conclusion:'SUCCESS'}]}
row.url='https://'+repo+'/'+(pr?'pull':'issues')+'/'+row.number
console.log(JSON.stringify(op==='list'?[row]:row))
`,
    { mode: 0o755 },
  )
  const script = `#!${process.execPath}
const fs=require('node:fs'), args=process.argv.slice(2).join(' ')
const provider=process.argv[1].split('/').at(-1)
const managed=provider==='codex'?process.env.CODEX_HOME:process.env.CLAUDE_CONFIG_DIR
const dir=managed?.startsWith(process.env.CADRE_HOME+'/providers/')?managed:process.env.CADRE_HOME
const session=dir+'/'+provider+'.session'
if(args==='app-server'||args.includes('--input-format stream-json')){
 const say=v=>console.log(JSON.stringify(v))
 require('node:readline').createInterface({input:process.stdin}).on('line',l=>{
  const m=JSON.parse(l)
  if(m.method==='initialize') say({id:m.id,result:{}})
  if(m.method==='model/list') {
    if(fs.existsSync(dir+'/catalog-offline')){say({id:m.id,error:{message:'mock-private-auth-record'}});return}
    const item=dir===process.env.CADRE_HOME?
     {model:'gpt-6.3-astra',displayName:'GPT-6.3-Astra'}:{model:'gpt-6.1-terra',displayName:'GPT-6.1 Terra'}
    const levels=(...items)=>items.map(reasoningEffort=>({reasoningEffort}))
    item.supportedReasoningEfforts=levels('low','high','persistent')
    const sol={model:'gpt-6.2-sol',defaultReasoningEffort:'low',supportedReasoningEfforts:levels('low','high','high','--unsafe')}
    say({id:m.id,result:m.params.cursor?
     {data:[item,sol]}:{data:[item,{model:'hidden-model',hidden:true},{model:'--unsafe'}],nextCursor:'page2'}})
  }
  if(m.type==='control_request')say({type:'control_response',response:{request_id:m.request_id,subtype:'success',response:{
   account:{name:'mock-private-auth-record'},models:[{value:'sonnet',displayName:'Sonnet',resolvedModel:'claude-sonnet-test',
   supportsEffort:true,supportedEffortLevels:['low','high','max']}]}}})
 })
 return
}
if(args==='--help'){console.log('gemini models [command]');return}
if(args==='models --output-format json'){console.log('[{"modelId":"auto","displayName":"Auto"},{"id":"gemini-3.5-flash"}]');return}
if(['login status','auth status --json'].includes(args)){
  console.error('mock-private-auth-record')
  process.exit(fs.existsSync(session)?0:1)
}
if(args==='logout'||args==='auth logout'){fs.rmSync(session,{force:true});process.exit(0)}
if(args==='login'||args==='auth login'){
  console.log('Mock provider login')
  process.stdin.once('data',()=>{fs.writeFileSync(session,'mock-private-auth-record');process.exit(0)})
  return
}
if(dir!==process.env.CADRE_HOME&&!fs.existsSync(session))process.exit(1)
const input=fs.readFileSync(0,'utf8')
if(input.includes('WAIT_FOREVER'))setTimeout(()=>{},45000)
else if(input.includes('BAD_PLAN'))console.log('[{"agent":"A","task":"first"},{"agent":"unknown","task":"bad"}]')
else if(input.includes('Split the user'))console.log('[{"agent":"A","task":"first"},{"agent":"B","task":"second"}]')
else if(input.includes('Summarize the completed'))console.log('combined '+process.argv.join(' '))
else console.log('test response '+process.cwd()+' '+input+' '+process.argv.join(' '))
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
  alternate = await rpc('addFolder', { project: pid, path: checkout })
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
  assert.equal(await rpc('addFolder', { project: pid, path: checkout }), alternate)
  await assert.rejects(rpc('addFolder', { project: pid, path: path.join(home, 'gh') }))
  const { github, itemRef } = require('../desktop/github.cjs')
  assert.equal((await github(one, { op: 'repo' })).repo, fixtureRepo)
  assert.equal((await github(two, { op: 'repo' })).repo, '')
  assert.throws(() => itemRef('https://github.com.evil.com/example/cadre/pull/7'))
  assert.throws(() => itemRef('https://github.com/../cadre/issues/7'))
  await assert.rejects(github(one, { op: 'pulls', repo: 'example/private' }), /로그인/)
  const query = { op: 'pulls', repo: fixtureRepo, search: '#42' }
  assert.equal((await github(one, query))[0].number, 42)
  assert.deepEqual(await github(one, { ...query, state: 'merged' }), [])
  const issue = { repo: fixtureRepo, kind: 'issue', number: 7, title: 'Issue' }
  await assert.rejects(run({ root: other }))
  await assert.rejects(run({ links: [{ ...issue, repo: '../cadre' }] }))
  const id = await run({ root: alternate, links: [issue] })
  const turn = await finish(id)
  assert.ok(turn.answers[0].text.includes(fs.realpathSync(checkout)))
  const edit = (change) => rpc('editChat', { id, change })
  const saved = async () => (await rpc('overview')).chats.find((c) => c.id === id)
  await edit({ link: { ...issue, repo: fixtureRepo.toUpperCase() } })
  assert.equal((await saved()).links.length, 1)
  const assign = (root, repo) => rpc('setWorkspace', { project: pid, chat: id, root, repo })
  await assert.rejects(assign(other))
  await assert.rejects(assign(pid, '../invalid'))
  assert.equal((await saved()).root, alternate)
  await assign(pid, fixtureRepo)
  assert.equal((await rpc('overview')).repositories[pid], fixtureRepo)
  await assign(pid, '')
  assert.equal((await rpc('overview')).repositories[pid], undefined)
  await assert.rejects(run({ thread: id, root: alternate }))
  await finish(await run({ thread: id }))
  assert.equal((await saved()).links.length, 1)
  await edit({ unlink: issue })
  assert.deepEqual((await saved()).links, [])
  assert.ok(
    execFileSync(cli, ['chat', 'check cwd'], { cwd: checkout, encoding: 'utf8' }).includes(
      fs.realpathSync(checkout),
    ),
  )
})
test('Pinned skill and local MCP stay on their assigned role. Direct and planned calls use the selected model.', async () => {
  await assert.rejects(rpc('discover', { repo: '../local' }))
  const found = await rpc('discover', { repo: 'example/test-skills' })
  await rpc('install', { repo: found.repo, sha: found.sha, path: found.paths[0] })
  const c = await config(),
    base = c.projects[0].base
  const agents = [
    {
      ...base,
      name: 'A',
      provider: 'claude',
      model: 'sonnet',
      effort: 'high',
      skills: [c.skills[0].id],
      servers: ['sample'],
    },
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
  assert.doesNotMatch(answer, /SKILL_CHECK|--mcp-config|model_reasoning_effort|--effort/)
  await assert.rejects(run({ model: 'gpt-6.2-sol', effort: '--debug' }))
  await assert.rejects(run({ provider: 'gemini', model: 'auto', effort: 'high' }))
  const invalid = await finish(await run({ model: 'gpt-6.2-sol', effort: 'persistent' }))
  assert.equal(invalid.status, 'error')
  assert.equal(invalid.answers.length, 0)
  assert.match(invalid.summary, /추론 강도/)
  await assert.rejects(run({ project: other, thread: direct }))
  await assert.rejects(run({ project: other, prompt: '@A review' }))
  await assert.rejects(run({ prompt: '@A @B review', write: true }))
  const named = await finish(await run({ prompt: '@A @B review' }))
  assert.equal(named.answers.length, 2)
  assert.match(named.answers[0].text, /SKILL_CHECK/)
  assert.match(named.answers[0].text, /--mcp-config/)
  assert.match(named.answers[0].text, /--model sonnet --effort high/)
  assert.equal(named.answers[0].effort, 'high')
  assert.doesNotMatch(
    named.answers[1].text,
    /SKILL_CHECK|--mcp-config|model_reasoning_effort|--effort/,
  )
  assert.match(named.summary, /combined.*chosen/)
  const planned = await finish(
    await run({ prompt: '병렬로 확인해', model: 'gpt-6.3-astra', effort: 'persistent' }),
  )
  assert.match(planned.summary, /model_reasoning_effort="persistent"/)
  assert.doesNotMatch(planned.answers[1].text, /model_reasoning_effort/)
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
  await assert.rejects(rpc('setWorkspace', { chat: id, project: other, root: other }))
  await assert.rejects(rpc('editChat', { id, change: { archived: true } }))
  await assert.rejects(rpc('editChat', { id, change: { title: '  ' } }))
  await rpc('cancel', { id })
  assert.equal((await finish(id)).status, 'cancelled')
  assert.equal((await rpc('chat', { id })).turns[0].status, 'done')
})
test('A real PTY can be reattached in the same project', async () => {
  const size = { project: pid, rows: 22, cols: 80 }
  await rpc('termOpen', size)
  await rpc('termWrite', { project: pid, data: 'printf "term%s\\n" "inal-ok"\r' })
  const second = await rpc('termOpen', { ...size, session: 2 })
  assert.notEqual(second, pid)
  assert.equal(await rpc('termOpen', { ...size, session: 2 }), second)
  await rpc('termWrite', { project: second, data: 'printf "separate%s\\n" "-shell"\r' })
  await assert.rejects(rpc('termOpen', { ...size, session: 0 }))
  await assert.rejects(rpc('termOpen', { ...size, session: 2, command: 'echo wrong-session' }))
  await rpc('termOpen', size)
  let output = '',
    secondOutput = ''
  for (let i = 0; i < 30; i++) {
    const r = await rpc('termRead', { project: pid, offset: 0 })
    output = Buffer.from(r.bytes).toString()
    secondOutput = Buffer.from(
      (await rpc('termRead', { project: second, offset: 0 })).bytes,
    ).toString()
    if (output.includes('terminal-ok') && secondOutput.includes('separate-shell')) break
    await delay(50)
  }
  await rpc('termClose', { project: second })
  await assert.rejects(rpc('termRead', { project: second, offset: 0 }))
  await rpc('termClose', { project: pid })
  assert.match(output, /terminal-ok/)
  assert.match(secondOutput, /separate-shell/)
  assert.doesNotMatch(output, /separate-shell/)
  assert.doesNotMatch(secondOutput, /terminal-ok/)
  const inspect = require('../desktop/projects.cjs').projectView
  const root = fs.realpathSync(one)
  fs.writeFileSync(path.join(root, 'example.txt'), 'Cadre')
  fs.symlinkSync(home, path.join(root, 'external'))
  const read = (file) => inspect(root, { op: 'files', file })
  assert.equal((await read('example.txt')).text, 'Cadre')
  await assert.rejects(read('../cadre.db'))
  await assert.rejects(read('external/cadre.db'))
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
      await page.locator('[title="오른쪽 패널"]:visible').click()
      const draftPanel = page.locator('.rightDock:visible')
      await draftPanel.locator('[data-key=L]').click()
      await draftPanel
        .getByLabel('GitHub 항목 주소')
        .fill('https://github.com/example/cadre/issues/33')
      await draftPanel.getByRole('button', { name: '연결', exact: true }).click()
      await draftPanel.getByLabel('연결 해제 #33').waitFor()
      await draftPanel.getByRole('tab', { name: '연결된 항목' }).hover()
      await draftPanel.getByLabel('연결된 항목 탭 닫기').click()
      await page.locator('[title="오른쪽 패널"]:visible').click()
      const box = page.locator('.pane').first()
      if (process.env.CADRE_SHOTS) await page.screenshot({ path: '/tmp/cadre-before.png' })
      await box.locator('[title="모델 선택"]').click()
      await box.getByRole('option', { name: 'GPT-6.2 Sol' }).click()
      await box.getByLabel('추론 강도', { exact: true }).selectOption('high')
      await box.locator('textarea').fill('Desktop test')
      await box.getByRole('button', { name: '전송' }).click()
      await box.locator('.markdown').filter({ hasText: 'test response' }).first().waitFor()
      await box.locator('.byline').getByText('GPT-6.2 Sol · 높음').waitFor()
      assert.match(
        await box.locator('.markdown').last().innerText(),
        /model_reasoning_effort="high"/,
      )
      const bar = page.locator('aside.sidebar')
      const menu = async (title, item) => {
        await bar.getByRole('button', { name: title + ' 대화 메뉴' }).click()
        await bar.getByRole('menuitem', { name: item }).click()
      }
      await menu('Desktop test', '이름 변경')
      await bar.getByLabel('대화 제목').fill('설정 화면 검토')
      await bar.getByLabel('대화 제목').press('Enter')
      await menu('설정 화면 검토', '대화 고정')
      await bar.getByText('고정됨').waitFor()
      if (process.env.CADRE_MODEL_SHOTS)
        await page.screenshot({
          path: process.env.CADRE_MODEL_SHOTS + '/sidebar.png',
          scale: 'css',
        })
      await menu('설정 화면 검토', '보관')
      await bar.getByText('설정 화면 검토').waitFor({ state: 'hidden' })
      await page.locator('[title="사이드바"]').click()
      await page.keyboard.press('Meta+k')
      const find = page.getByRole('dialog', { name: '대화 검색' })
      await find.getByRole('button', { name: '보관함' }).click()
      await find.getByLabel('대화 검색어').fill('desktop TEST')
      await find.getByRole('button', { name: /설정 화면 검토/ }).click()
      await find
        .getByText('보관한 대화가 없습니다.')
        .or(find.getByText('일치하는 대화가 없습니다.'))
        .waitFor()
      await find.getByRole('button', { name: '대화', exact: true }).click()
      await find.getByRole('button', { name: /설정 화면 검토/ }).click()
      await box.locator('.bar').getByText('설정 화면 검토').waitFor()
      await page.locator('[title="사이드바"]').click()
      await page.locator('.threadCrumb').filter({ hasText: '설정 화면 검토' }).waitFor()
      await page.locator('[title="프로젝트 정보"]').click()
      await page.locator('.projectInfo').getByText('로컬 체크아웃').waitFor()
      await page.locator('[title="프로젝트 정보"]').click()
      await box.locator('[title=터미널]').click()
      await box.locator('.xterm').waitFor()
      const right = page.locator('.rightDock:visible')
      const toggleRight = page.locator('[title="오른쪽 패널"]:visible')
      await toggleRight.click()
      await right.locator('[data-key=P]').click()
      await right.locator('.repoItem').filter({ hasText: '작업 폴더 표시' }).click()
      await right.getByText('검사 1개').click()
      await right.getByText('SUCCESS').waitFor()
      await right.getByLabel('대화에 연결 #12').click()
      await right.getByRole('button', { name: '연결 해제 #12' }).waitFor()
      await right.locator('[title="새 탭"]').click()
      await right.locator('[data-key=L]').click()
      await right.getByLabel('연결 해제 #33').waitFor()
      await right.getByLabel('GitHub 항목 주소').fill('https://github.com/example/cadre/issues/7')
      await right.getByRole('button', { name: '연결', exact: true }).click()
      await right.getByLabel('연결 해제 #7').waitFor()
      await right
        .locator('.githubRow')
        .filter({ hasText: 'example/cadre #7' })
        .locator('[title="채팅에 넣기"]')
        .click()
      assert.match(
        await box.getByLabel('앱 프로젝트 메시지').inputValue(),
        /example\/cadre\/issues\/7/,
      )
      await box.getByLabel('앱 프로젝트 메시지').fill('')
      await right.getByLabel('연결 해제 #7').click()
      await right.getByLabel('연결 해제 #7').waitFor({ state: 'hidden' })
      const changeRoot = async (label) => {
        await page.locator('.folderSwitch').click()
        const modal = page.getByRole('dialog', { name: '작업공간 설정' })
        await modal.locator('.rootList button').filter({ hasText: label }).first().click()
        await modal.getByRole('button', { name: '적용' }).click()
        await modal.waitFor({ state: 'hidden' })
      }
      await changeRoot('feature-branch')
      await right.waitFor({ state: 'hidden' })
      await page.locator('.folderSwitch').filter({ hasText: 'feature-branch' }).waitFor()
      await changeRoot('기본')
      await right.getByRole('button', { name: '연결 해제 #12' }).waitFor()
      await right.locator('[title="새 탭"]').click()
      await right.locator('[data-key=T]').click()
      await right.getByRole('tab', { name: '터미널 2', selected: true }).waitFor()
      await right.locator('.xterm').waitFor()
      await right.getByRole('separator').press('ArrowLeft')
      assert.equal(await right.getByRole('separator').getAttribute('aria-valuenow'), '46')
      await right.locator('[title="새 탭"]').click()
      await right.locator('[data-key=F]').click()
      await right.locator('.projectView').waitFor()
      await right.getByRole('tab', { name: '터미널 2' }).click()
      await toggleRight.click()
      await toggleRight.click()
      await right.locator('.xterm').waitFor()
      await toggleRight.click()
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
      const visibleBrowsers = () =>
        app.evaluate(({ BrowserWindow }) =>
          BrowserWindow.getAllWindows()[0].contentView.children.map((view) => view.getVisible()),
        )
      await right.locator('[title="새 탭"]').click()
      await right.locator('[data-key=B]').click()
      await right.locator('.dockPage:visible input[type=url]').fill('http://127.0.0.1:2')
      await right.locator('.dockPage:visible input[type=url]').press('Enter')
      await right.getByRole('tab', { name: '브라우저', exact: true }).click()
      assert.deepEqual(await visibleBrowsers(), [true, false])
      await toggleRight.click()
      assert.deepEqual(await visibleBrowsers(), [false, false])
      await toggleRight.click()
      await right.locator('[title="브라우저 닫기"]:visible').click()
      assert.equal((await visibleBrowsers()).length, 1)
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
  const link = { repo: fixtureRepo, kind: 'pull', number: 13, title: 'Restart' }
  const completed = await run({ project: pid, provider: 'gemini', root: alternate, links: [link] })
  assert.equal((await finish(completed)).status, 'done')
  await rpc('setWorkspace', { project: pid, root: alternate, repo: fixtureRepo })
  const interrupted = await run({ prompt: 'WAIT_FOREVER' })
  await rpc('shutdown')
  await delay(450)
  const after = await config()
  assert.equal(after.skills[0].name, 'notes')
  assert.equal(after.projects[0].agents[0].name, 'A')
  assert.equal(after.workspaces.length, 2)
  const restored = (await rpc('overview')).chats.find((c) => c.id === completed)
  assert.equal(restored.root, alternate)
  assert.equal((await rpc('overview')).repositories[alternate], fixtureRepo)
  assert.deepEqual(restored.links, [link])
  assert.equal((await finish(completed)).status, 'done')
  const old = await finish(interrupted)
  assert.equal(old.status, 'interrupted')
  assert.equal(
    old.answers.some((a) => a.status === 'running'),
    false,
  )
})

test(
  'Icon and theme are independent, persist after relaunch and reject arbitrary files',
  { timeout: 30000 },
  async () => {
    const launch = () =>
      _electron.launch({
        executablePath: process.env.CADRE_TEST_APP || require('electron'),
        args: process.env.CADRE_TEST_APP ? [] : ['.'],
        env: process.env,
        timeout: 10000,
      })
    const shots = process.env.CADRE_BRAND_SHOTS
    let app = await launch()
    try {
      const page = await app.firstWindow()
      page.setDefaultTimeout(4000)
      // The harness forces light mode unless we explicitly follow Electron.
      await page.emulateMedia({ colorScheme: null })
      await page.getByRole('button', { name: '모양 및 아이콘' }).click()
      const modal = page.getByRole('dialog')
      const file = path.join(home, 'appearance.json')
      await modal.getByRole('button', { name: '라이트', exact: true }).click()
      await page
        .locator('[aria-label="화면 테마"] [aria-pressed="true"]')
        .filter({ hasText: '라이트' })
        .waitFor()
      await page.waitForFunction(
        () => getComputedStyle(document.body).backgroundColor === 'rgb(255, 255, 255)',
      )
      if (shots) await modal.screenshot({ path: shots + '/picker-light.png', scale: 'css' })
      for (const shape of ['스택', '듀오', 'C 프레임']) {
        await modal.getByRole('button', { name: shape, exact: true }).click()
        await modal
          .locator('.shapePicker [aria-pressed="true"]')
          .filter({ hasText: shape })
          .waitFor()
        assert.equal(await modal.getByRole('radio').count(), 12)
        assert.equal(
          await modal
            .locator('.finishPicker img')
            .evaluateAll((imgs) =>
              Promise.all(imgs.map((img) => img.decode())).then(
                () => new Set(imgs.map((img) => img.src)).size,
              ),
            ),
          12,
        )
      }
      await modal.getByRole('radio', { name: '라이트 제이드' }).check()
      await page.locator('img.mark[src$="arc-L3.png"]').first().waitFor()
      await modal.getByRole('button', { name: '다크', exact: true }).click()
      await page.waitForFunction(
        () => getComputedStyle(document.body).backgroundColor === 'rgb(33, 33, 33)',
      )
      assert.deepEqual(JSON.parse(fs.readFileSync(file)), { theme: 'dark', icon: 'arc-L3' })
      if (shots) await modal.screenshot({ path: shots + '/picker-dark.png', scale: 'css' })
      await assert.rejects(
        page.evaluate(() => window.cadre.appearance({ theme: 'system', icon: '../outside' })),
        /지원하지 않는/,
      )
      await app.close()
      app = await launch()
      const second = await app.firstWindow()
      second.setDefaultTimeout(5000)
      await second.locator('.titlebar img[src$="arc-L3.png"]').waitFor()
      assert.equal(await app.evaluate(({ nativeTheme }) => nativeTheme.themeSource), 'dark')
      await second.locator('.brandButton').click()
      await second.getByRole('button', { name: '기본 아이콘' }).click()
      await second.locator('.titlebar img[src$="stack-D1.png"]').waitFor()
      assert.equal(await app.evaluate(({ nativeTheme }) => nativeTheme.themeSource), 'dark')
    } finally {
      await app.close()
    }
  },
)

test(
  'Provider settings: sign in from the app, use the profile in chat, and preserve existing projects',
  { timeout: 30000 },
  async () => {
    const app = await _electron.launch({
      executablePath: process.env.CADRE_TEST_APP || require('electron'),
      args: process.env.CADRE_TEST_APP ? [] : ['.'],
      env: process.env,
      timeout: 10000,
    })
    try {
      const page = await app.firstWindow()
      page.setDefaultTimeout(5500)
      const shots = process.env.CADRE_PROVIDER_SHOTS
      const errors = []
      page.on('pageerror', (e) => errors.push(e.message))
      const btn = (name, root = page) => root.getByRole('button', { name, exact: true })
      const dialog = page.getByRole('dialog')
      await btn('설정').click()
      await dialog.getByText('로그인 필요').first().waitFor()
      await dialog.getByText('CLI에서 확인').waitFor()
      if (shots) await dialog.screenshot({ path: shots + '/overview.png', scale: 'css' })
      await btn('프로바이더 추가').click()
      await dialog.getByLabel('표시 이름').fill('개인용 Codex')
      const defaults = dialog.getByRole('listbox', { name: '기본 모델' })
      await defaults.getByRole('option', { name: 'GPT-6.3 Astra' }).waitFor()
      assert.equal(await dialog.getByRole('textbox').count(), 1)
      await btn('Sol', dialog).click()
      assert.equal(await defaults.getByRole('option').count(), 1)
      await defaults.getByRole('option', { name: 'GPT-6.2 Sol' }).click()
      await defaults.getByRole('option', { name: 'GPT-6.2 Sol', selected: true }).waitFor()
      const settingsEffort = dialog.getByLabel('추론 강도', { exact: true })
      assert.deepEqual(await settingsEffort.locator('option').allTextContents(), [
        '기본값 · 낮음',
        '낮음 · low',
        '높음 · high',
      ])
      await settingsEffort.selectOption('high')
      await btn('Astra', dialog).click()
      await defaults.getByRole('option', { name: 'GPT-6.3 Astra' }).click()
      assert.equal(await settingsEffort.inputValue(), '')
      await settingsEffort.selectOption('persistent')
      await btn('Sol', dialog).click()
      await defaults.getByRole('option', { name: 'GPT-6.2 Sol' }).click()
      assert.equal(await settingsEffort.inputValue(), 'high')
      await dialog.getByLabel('새 프로젝트의 기본 프로바이더').check()
      if (shots) await dialog.screenshot({ path: shots + '/new.png', scale: 'css' })
      await btn('추가하고 로그인').click()
      await dialog
        .locator('.xterm-rows')
        .getByText('Mock provider login', { exact: false })
        .first()
        .waitFor()
      if (shots) await dialog.screenshot({ path: shots + '/login.png', scale: 'css' })
      await dialog.locator('.xterm-helper-textarea').press('Enter')
      await dialog.getByText('로그인됨', { exact: true }).waitFor()
      const c = await config()
      const id = c.providers.primary
      assert.notEqual(id, 'codex')
      assert.equal(c.projects[0].base.provider, 'codex')
      assert.equal(await rpc('providerStatus', { id: 'codex' }), 'signedOut')
      assert.equal(await rpc('providerStatus', { id }), 'connected')
      if (shots) {
        await page.emulateMedia({ colorScheme: 'dark' })
        await dialog.screenshot({ path: shots + '/profiles.png', scale: 'css' })
      }
      await btn('닫기', dialog).click()
      const box = page.locator('.pane').first()
      await box.locator('[title="모델 선택"]').click()
      const choices = box.getByRole('listbox')
      await choices.getByText('GPT-6.3 Astra').waitFor()
      assert.equal(await box.locator('.modelPopover input').count(), 0)
      assert.equal(await choices.getByRole('option').count(), 3)
      fs.writeFileSync(path.join(home, 'catalog-offline'), '')
      await btn('모델 새로고침', box).click()
      await box.getByText('목록 조회 실패').waitFor()
      assert.doesNotMatch(
        await box.locator('.modelPopover').innerText(),
        /mock-private-auth-record/,
      )
      fs.unlinkSync(path.join(home, 'catalog-offline'))
      await btn('모델 새로고침', box).click()
      await choices.getByText('GPT-6.2 Sol').waitFor()
      await box.getByLabel('제공자').selectOption('claude')
      await choices.getByText('Sonnet', { exact: true }).waitFor()
      assert.doesNotMatch(
        await choices.innerText(),
        /mock-private-auth-record|Astra|gpt-6|claude-sonnet-test/,
      )
      await box.getByLabel('제공자').selectOption('gemini')
      await choices.getByRole('option', { name: 'Gemini 3.5 Flash' }).click()
      const strength = box.getByLabel('추론 강도', { exact: true })
      assert.ok(await strength.isDisabled())
      await box.locator('[title="모델 선택"]').filter({ hasText: 'Gemini 3.5 Flash' }).click()
      await box.getByLabel('제공자').selectOption(id)
      await choices.getByText('GPT-6.1 Terra').waitFor()
      assert.doesNotMatch(await choices.innerText(), /Astra|hidden|unsafe/i)
      if (process.env.CADRE_MODEL_SHOTS)
        await page.screenshot({ path: process.env.CADRE_MODEL_SHOTS + '/models.png', scale: 'css' })
      await choices.getByRole('option', { name: /GPT-6.2 Sol.*기본값/, selected: true }).waitFor()
      await btn('Sol', box).click()
      await choices.getByRole('option', { name: 'GPT-6.2 Sol' }).press('Enter')
      assert.equal(await strength.locator('option:checked').textContent(), '기본값 · 높음')
      await strength.selectOption('low')
      await box.locator('[title="모델 선택"]').click()
      await choices.getByRole('option', { name: 'GPT-6.1 Terra' }).click()
      assert.equal(await strength.inputValue(), '')
      await box.locator('[title="모델 선택"]').click()
      await choices.getByRole('option', { name: 'GPT-6.2 Sol', exact: true }).click()
      assert.equal(await strength.inputValue(), 'low')
      await box.locator('[title="모델 선택"]').filter({ hasText: 'GPT-6.2 Sol' }).click()
      await btn('프로바이더 관리', box).click()
      await btn('개인용 Codex 관리', dialog).waitFor()
      await btn('닫기', dialog).click()
      const third = path.join(home, '새 프로젝트')
      fs.mkdirSync(third)
      const project = await rpc('add', { workspace, path: third })
      assert.equal((await config()).projects.find((p) => p.id === project).base.provider, id)
      const turn = await finish(await run({ provider: id, project, model: '' }))
      assert.equal(turn.status, 'done')
      assert.match(turn.answers[0].text, /--model gpt-6\.2-sol/)
      assert.equal(turn.effort, 'high')
      assert.match(turn.answers[0].text, /model_reasoning_effort="high"/)
      const override = await finish(
        await run({ provider: id, project, model: 'gpt-6.2-sol', effort: 'low' }),
      )
      assert.equal(override.answers[0].effort, 'low')
      assert.match(override.answers[0].text, /model_reasoning_effort="low"/)
      assert.doesNotMatch(JSON.stringify([c, turn]), /mock-private-auth-record/)
      assert.deepEqual(errors, [])
    } finally {
      await app.close()
    }
  },
)

test('Provider credentials stay in CLI profiles, sessions close, disabled providers cannot execute and stale changes fail', async () => {
  const create = async (entry) =>
    rpc('saveProvider', { rev: (await config()).rev, entry, primary: false })
  const entry = { id: '', name: 'Review', model: 'sonnet', kind: 'claude', enabled: true }
  await assert.rejects(create({ ...entry, kind: 'sh' }))
  await assert.rejects(create({ ...entry, model: '--debug' }))
  await assert.rejects(create({ ...entry, efforts: { sonnet: '--debug' } }))
  await assert.rejects(create({ ...entry, id: '../outside' }))
  const old = await config()
  const id = await create(entry)
  await assert.rejects(create(entry))
  await assert.rejects(
    rpc('saveProvider', { entry: { ...entry, name: 'old' }, rev: old.rev, primary: false }),
  )
  const start = (logout) => rpc('authOpen', { id, logout, rows: 20, cols: 90 })
  const key = await start(false)
  await assert.rejects(start(false))
  await rpc('termWrite', { project: key, data: '\r' })
  async function complete(project) {
    for (let i = 0; i < 75; i++) {
      const r = await rpc('termRead', { project, offset: 0 })
      if (r.done) {
        assert.equal(r.success, true)
        await rpc('termClose', { project })
        return
      }
      await delay(40)
    }
    throw Error('Authentication timed out')
  }
  await complete(key)
  await assert.rejects(rpc('termRead', { project: key, offset: 0 }))
  assert.equal(await rpc('providerStatus', { id }), 'connected')
  assert.equal(await rpc('providerStatus', { id: 'claude' }), 'signedOut')
  await rpc('shutdown')
  await delay(300)
  assert.equal(await rpc('providerStatus', { id }), 'connected')
  await complete(await start(true))
  assert.equal(await rpc('providerStatus', { id }), 'signedOut')
  const cancel = await start(false)
  await rpc('termClose', { project: cancel })
  await create({ ...entry, id, enabled: false })
  await assert.rejects(run({ provider: id }))
  await assert.rejects(rpc('providerModels', { id }))
  await assert.rejects(start(false))
  await assert.rejects(create({ ...entry, id, kind: 'codex' }))
  await assert.rejects(
    create({
      ...old.providers.entries.find((p) => p.id === old.providers.primary),
      enabled: false,
    }),
  )
  assert.equal(await rpc('providerStatus', { id }), 'disabled')
})
