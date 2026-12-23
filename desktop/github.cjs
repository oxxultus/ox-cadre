const { execFile } = require('node:child_process')
const { promisify } = require('node:util')
const os = require('node:os')
const run = promisify(execFile)

const repository = /^[a-z\d][a-z\d-]{0,38}\/[a-z\d_.][a-z\d_.-]{0,99}$/i

function repoName(value) {
  const name = value
    .trim()
    .replace(/^(?:https:\/\/|ssh:\/\/git@|git@)github\.com[/:]/i, '')
    .replace(/\/$/, '')
    .replace(/\.git$/i, '')
  if (!repository.test(name) || /\/(?:\.|\.\.)$/.test(name))
    throw Error('GitHub 저장소를 owner/repo 형식으로 입력하세요.')
  return name
}
function itemRef(value) {
  const match =
    /^https:\/\/github\.com\/([^/?#]+\/[^/?#]+)\/(pull|issues)\/([1-9]\d{0,9})(?:[/?#].*)?$/i.exec(
      value.trim(),
    )
  if (!match || Number(match[3]) > 4294967295)
    throw Error('GitHub 풀 리퀘스트 또는 이슈 주소를 입력하세요.')
  const repo = repoName(match[1])
  const kind = match[2].toLowerCase() === 'pull' ? 'pull' : 'issue'
  return {
    repo,
    kind,
    number: Number(match[3]),
    url:
      'https://github.com/' + repo + '/' + (kind === 'pull' ? 'pull' : 'issues') + '/' + match[3],
  }
}

async function repositoryInfo(root) {
  async function git(...args) {
    try {
      return (
        await run('/usr/bin/git', args, { cwd: root, timeout: 4000, maxBuffer: 65536 })
      ).stdout.trim()
    } catch {
      return ''
    }
  }
  const [branch, remotes] = await Promise.all([git('branch', '--show-current'), git('remote')])
  const names = remotes.split('\n').filter(Boolean)
  for (const name of [...new Set(['origin', 'upstream', ...names])]) {
    if (!names.includes(name) || !/^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$/.test(name)) continue
    const url = await git('remote', 'get-url', name)
    if (!/^(?:https:\/\/|ssh:\/\/git@|git@)github\.com[/:]/i.test(url)) continue
    try {
      return { repo: repoName(url), remote: name, branch }
    } catch {
      /* Skip other remotes. */
    }
  }
  return { repo: '', remote: '', branch }
}
async function gh(repo, args) {
  try {
    const result = await run('gh', [...args, '--repo', 'github.com/' + repo], {
      cwd: os.homedir(),
      timeout: 18000,
      maxBuffer: 6 * 1024 * 1024,
      env: {
        ...process.env,
        GH_HOST: 'github.com',
        GH_PROMPT_DISABLED: '1',
        GH_NO_UPDATE_NOTIFIER: '1',
        NO_COLOR: '1',
      },
    })
    return JSON.parse(result.stdout)
  } catch (error) {
    if (error.code === 'ENOENT')
      throw Error('GitHub CLI(gh)를 설치하고 gh auth login을 실행하세요.')
    if (error.killed) throw Error('GitHub 요청 시간이 초과됐습니다. 연결 상태를 확인하세요.')
    if (error.code === 4 || /auth login|authenticat|GH_TOKEN|HTTP 401/i.test(error.stderr || ''))
      throw Error('GitHub 로그인이 필요합니다. 터미널에서 gh auth login을 실행하세요.')
    if (/rate limit/i.test(error.stderr || ''))
      throw Error('GitHub 요청 한도에 도달했습니다. 잠시 후 다시 시도하세요.')
    throw Error('GitHub에서 불러오지 못했습니다. 저장소 주소와 계정 권한을 확인하세요.')
  }
}
const common = 'number,title,author,state,updatedAt'
const pr = common + ',baseRefName,headRefName,isDraft,additions,deletions,reviewDecision'
function summary(item, repo, kind, details = false) {
  const row = {
    repo,
    kind,
    number: item.number,
    title: item.title.replace(/[\u0000-\u001f\u007f-\u009f]/g, ' ').slice(0, 400),
    author: item.author?.login || '',
    state: item.state,
    updatedAt: item.updatedAt,
  }
  if (kind === 'pull') {
    Object.assign(row, {
      base: item.baseRefName,
      head: item.headRefName,
      draft: item.isDraft,
      added: item.additions,
      removed: item.deletions,
      review: item.reviewDecision,
    })
  }
  if (details) {
    row.body = (item.body || '').slice(0, 16000)
    row.labels = (item.labels || []).map((label) => label.name)
    if (kind === 'pull') {
      row.files = (item.files || []).map(({ path, additions, deletions }) => ({
        path,
        additions,
        deletions,
      }))
      row.fileCount = item.changedFiles
      row.mergeable = item.mergeable
      row.checks = (item.statusCheckRollup || []).map((check) => ({
        name: check.name || check.context,
        state: check.conclusion || check.state || check.status,
      }))
    }
  }
  return row
}
async function github(root, input) {
  if (input.op === 'repo') return repositoryInfo(root)
  if (input.op === 'pulls') {
    const repo = repoName(input.repo)
    const state = ['open', 'closed', 'merged', 'all'].includes(input.state) ? input.state : 'open'
    const args = ['pr', 'list', '--json', pr, '--state', state, '--limit', '50']
    const term = String(input.search || '')
      .trim()
      .slice(0, 160)
    if (/^#?[1-9]\d{0,9}$/.test(term)) {
      const row = await gh(repo, ['pr', 'view', term.replace(/^#/, ''), '--json', pr])
      return state === 'all' || row.state.toLowerCase() === state
        ? [summary(row, repo, 'pull')]
        : []
    }
    if (term) args.push('--search', term)
    return (await gh(repo, args)).map((item) => summary(item, repo, 'pull'))
  }
  if (input.op === 'newPull') {
    return require('electron').shell.openExternal(
      'https://github.com/' + repoName(input.repo) + '/compare',
    )
  }
  const ref = itemRef(input.url)
  if (input.op === 'openItem') return require('electron').shell.openExternal(ref.url)
  if (input.op !== 'item') throw Error('지원하지 않는 GitHub 요청입니다.')
  const isPR = ref.kind === 'pull'
  const fields =
    (isPR ? pr + ',changedFiles,files,mergeable,statusCheckRollup' : common) + ',url,body,labels'
  const data = await gh(ref.repo, [
    isPR ? 'pr' : 'issue',
    'view',
    String(ref.number),
    '--json',
    fields,
  ])
  const actual = itemRef(data.url)
  return summary(data, actual.repo, actual.kind, true)
}
module.exports = { github, repoName, itemRef }
