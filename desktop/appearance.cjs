const { app, nativeImage, nativeTheme } = require('electron')
const fs = require('node:fs')
const path = require('node:path')
const { home } = require('./service.cjs')
const { shapes, finishes } = require('./icons.json')

const file = path.join(home, 'appearance.json')
const supported = new Set(
  Object.keys(shapes).flatMap((shape) =>
    ['D', 'L'].flatMap((tone) => finishes.map((_, i) => shape + '-' + tone + (i + 1))),
  ),
)
const defaults = { theme: 'system', icon: 'stack-D1' }
let selected = defaults

function apply({ theme, icon }, save) {
  if (!['system', 'light', 'dark'].includes(theme) || !supported.has(icon))
    throw Error('지원하지 않는 모양 설정입니다.')
  const image = nativeImage.createFromPath(path.join(__dirname, '../dist/icons', icon + '.png'))
  if (image.isEmpty()) throw Error('아이콘을 불러오지 못했습니다.')
  if (save) {
    fs.mkdirSync(home, { recursive: true, mode: 0o700 })
    const temp = file + '.' + process.pid + '.tmp'
    fs.writeFileSync(temp, JSON.stringify({ theme, icon }), { mode: 0o600 })
    fs.renameSync(temp, file)
  }
  nativeTheme.themeSource = theme
  app.dock?.setIcon(image)
  selected = { theme, icon }
}
function restore() {
  try {
    apply(JSON.parse(fs.readFileSync(file, 'utf8')), false)
  } catch (error) {
    if (error.code !== 'ENOENT') console.warn('Cadre appearance:', error.message)
    apply(defaults, false)
  }
}
function appearance(input) {
  if (input !== undefined) apply(input, true)
  return selected
}
module.exports = { restore, appearance }
