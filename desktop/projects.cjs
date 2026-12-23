const { execFile } = require('node:child_process')
const { promisify } = require('node:util')
const { open, readdir, realpath, lstat } = require('node:fs/promises')
const { constants } = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const run = promisify(execFile)

let device
function machine() {
  device ??= run('/usr/sbin/scutil', ['--get', 'ComputerName'], { timeout: 1500 })
    .then(({ stdout }) => stdout.trim())
    .catch(() => os.hostname().replace(/\.local$/, ''))
  return device
}

async function files(root, relative) {
  if (
    typeof relative !== 'string' ||
    path.isAbsolute(relative) ||
    relative.split('/').some((s) => s === '..' || s === '.git')
  )
    throw Error('프로젝트 내부 경로를 선택하세요.')
  const target = path.join(root, relative)
  if ((await realpath(target)) !== target) throw Error('심볼릭 링크 미리보기는 지원하지 않습니다.')
  const stat = await lstat(target)
  if (stat.isDirectory()) {
    const entries = await readdir(target, { withFileTypes: true })
    return {
      entries: entries
        .filter((e) => e.name !== '.git' && (e.isDirectory() || e.isFile()))
        .map((e) => ({ name: e.name, directory: e.isDirectory() }))
        .sort((a, b) => Number(b.directory) - Number(a.directory) || a.name.localeCompare(b.name)),
    }
  }
  if (!stat.isFile() || stat.size > 512 * 1024)
    throw Error('512KB 이하 텍스트 파일만 미리 볼 수 있습니다.')
  const file = await open(target, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
  try {
    const { buffer, bytesRead } = await file.read(Buffer.alloc(stat.size), 0, stat.size, 0)
    const bytes = buffer.subarray(0, bytesRead)
    if (bytes.includes(0)) throw Error('바이너리 파일은 미리 볼 수 없습니다.')
    return { text: bytes.toString('utf8') }
  } finally {
    await file.close()
  }
}

const editors = ['Visual Studio Code', 'Cursor', 'Zed', 'Finder']
async function projectView(root, { op, file, editor, base }) {
  if (op === 'device') return { device: await machine() }
  root = await realpath(root)
  if (op === 'files') return files(root, file)
  if (op === 'open') {
    if (!editors.includes(editor)) throw Error('지원하지 않는 편집기입니다.')
    try {
      await run('/usr/bin/open', ['-a', editor, root], { timeout: 8000 })
    } catch {
      throw Error(editor + '을 열지 못했습니다. 앱 설치를 확인하세요.')
    }
    return
  }
  if (op !== 'info' && op !== 'changes') throw Error('잘못된 프로젝트 요청입니다.')
  const git = async (...args) =>
    (
      await run('/usr/bin/git', ['--no-optional-locks', '-c', 'core.fsmonitor=false', ...args], {
        cwd: root,
        timeout: 7000,
        maxBuffer: 2 * 1024 * 1024,
      })
    ).stdout
  const [branch, upstream, device] = await Promise.all([
    git('symbolic-ref', '--quiet', '--short', 'HEAD').catch(() =>
      git('rev-parse', '--short', 'HEAD').catch(() => ''),
    ),
    git('rev-parse', '--abbrev-ref', '--symbolic-full-name', '@{upstream}').catch(() => ''),
    machine(),
  ])
  if (!branch.trim()) return { device, branch: '' }
  const ref = upstream.trim() && base !== 'HEAD' ? '@{upstream}' : 'HEAD'
  const info = {
    device,
    branch: branch.trim(),
    upstream: upstream.trim(),
    base: ref === 'HEAD' ? ref : upstream.trim(),
  }
  try {
    const args = ['diff', '--no-ext-diff', '--no-textconv', '--no-color', '--relative']
    if (op === 'info') args.push('--numstat')
    const diff = await git(...args, ref, '--', '.')
    if (op === 'changes') return { ...info, text: diff }
    let added = 0,
      removed = 0
    for (const line of diff.split('\n')) {
      const match = line.match(/^(\d+)\t(\d+)\t/)
      if (match) {
        added += Number(match[1])
        removed += Number(match[2])
      }
    }
    return { ...info, added, removed }
  } catch (e) {
    return {
      ...info,
      error:
        e.code === 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER'
          ? '변경 내역이 2MB를 초과합니다.'
          : '비교할 커밋과 Git 상태를 확인하세요.',
    }
  }
}
module.exports = { projectView }
