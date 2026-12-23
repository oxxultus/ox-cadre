const { spawn } = require('node:child_process')
const net = require('node:net')
const path = require('node:path')
const os = require('node:os')
const fs = require('node:fs')
const home = process.env.CADRE_HOME || path.join(os.homedir(), '.cadre')
const socket = path.join(home, 'cadred.sock')
const tools = ['codex', 'claude', 'gemini']
process.env.PATH = [
  process.env.PATH,
  path.join(os.homedir(), '.local/bin'),
  '/opt/homebrew/bin',
  '/usr/local/bin',
].join(':')
function available() {
  return tools.filter((bin) =>
    process.env.PATH.split(':').some((d) => {
      if (!path.isAbsolute(d)) return false
      try {
        fs.accessSync(path.join(d, bin), fs.constants.X_OK)
        return true
      } catch {
        return false
      }
    }),
  )
}
function rpc(message) {
  return new Promise((resolve, reject) => {
    const line = JSON.stringify(message) + '\n'
    if (Buffer.byteLength(line) > 1048576) return reject(new Error('요청이 너무 큽니다.'))
    const stream = net.connect(socket, () => stream.write(line))
    let data = ''
    stream.setTimeout(40000, () => stream.destroy(new Error('서비스 응답 시간 초과')))
    stream
      .setEncoding('utf8')
      .on('error', reject)
      .on('data', (chunk) => {
        data += chunk
      })
      .on('end', () => {
        try {
          const value = JSON.parse(data)
          if (value.error) reject(new Error(value.error))
          else resolve(value.data)
        } catch (error) {
          reject(error)
        }
      })
  })
}
let starting
async function boot(bin) {
  const child = spawn(bin, [], { detached: true, stdio: 'ignore', cwd: os.homedir() })
  child.unref()
  let failure
  child.on('error', (error) => {
    failure = error
  })
  for (let i = 0; i < 100; i++) {
    await new Promise((resolve) => setTimeout(resolve, 40))
    if (failure) throw failure
    try {
      await rpc({ op: 'overview' })
      return
    } catch (e) {
      if (!['ENOENT', 'ECONNREFUSED'].includes(e.code)) throw e
    }
  }
  throw new Error('cadred를 시작할 수 없습니다. ~/.cadre 권한을 확인하세요.')
}
async function request(bin, message) {
  let result
  try {
    result = await rpc(message)
  } catch (e) {
    if (!['ENOENT', 'ECONNREFUSED'].includes(e.code)) throw e
    starting ??= boot(bin).finally(() => {
      starting = undefined
    })
    await starting
    result = await rpc(message)
  }
  if (message.op === 'overview') result.providers = available()
  return result
}
module.exports = { request }
