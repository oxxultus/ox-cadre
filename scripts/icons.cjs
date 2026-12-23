const fs = require('node:fs')
const { Resvg } = require('@resvg/resvg-js')
const { shapes, finishes } = require('../desktop/icons.json')

// Each finish keeps the black glass visor. Only the shell, edge light and eyes change.
const palette = [
  // eye highlight, eye base, glow, rim, dark shell, light shell (top to bottom)
  ['#fafcff', '#e4e9f1', '#dce5f8', '#adb7c7', '#494c52', '#ffffff', '#949da9'],
  ['#ffeac3', '#ffb855', '#ff991c', '#ff910e', '#534740', '#fff6dd', '#ffab49'],
  ['#cafff6', '#69ffdc', '#14e8bf', '#09daa9', '#38514e', '#edfffa', '#40bfae'],
  ['#ffdbd3', '#ff9285', '#ff544c', '#ff4c51', '#594449', '#fff2ea', '#ff6479'],
  ['#f3ffb5', '#d0fc52', '#bcfc23', '#bcf71a', '#494e36', '#faffdf', '#aed73b'],
  ['#ffe3ff', '#eea1ff', '#d663ff', '#d64fff', '#514059', '#fef3ff', '#c07ee8'],
]
if (finishes.length !== palette.length) throw new Error('Missing icon palette')
const out = 'public/icons'
fs.mkdirSync(out, { recursive: true })
function paint(source, index, light, shape) {
  const [top, base, glow, rim, dark, high, low] = palette[index]
  const colors = {}
  if (index > 0)
    Object.assign(colors, {
      '#fafcff': top,
      '#e4e9f1': base,
      '#dce5f8': glow,
      '#eef2fd': top,
      '#b4bbc6': rim,
      '#848994': glow,
      '#797f88': rim,
      '#e1e7f5': glow,
      '#dee6ff': glow,
      '#dfe6ef': rim,
      '#cad2df': top,
      '#f4f5fb': top,
      '#cbcdd1': top,
      '#494c52': dark,
      '#9398a2': top,
    })
  if (light)
    Object.assign(colors, {
      '#494c52': high,
      '#2a2d33': high,
      '#131419': low,
      '#101115': low,
      '#9398a2': '#ffffff',
      '#868e9f': '#ffffff',
      '#cbcdd1': '#ffffff',
      '#8b9099': '#e6ebed',
      '#484950': '#ffffff',
      '#a9acb4': '#ffffff',
    })
  // Arc leaves its eyes on the shell, so use dark glass on the light variants.
  if (light && shape === 'arc') {
    Object.assign(colors, {
      '#fafcff': '#41434b',
      '#e4e9f1': '#050609',
      '#dce5f8': '#161822',
      '#eef2fd': '#474b52',
    })
  }
  return source.replace(/#[0-9a-f]{6}\b/g, (hex) => colors[hex] || hex)
}
function raster(file, svg, width, mtime) {
  if (fs.existsSync(file) && fs.statSync(file).mtimeMs >= mtime) return
  const png = new Resvg(svg, { fitTo: { mode: 'width', value: width } }).render().asPng()
  fs.writeFileSync(file, png)
}
for (const shape of Object.keys(shapes)) {
  const master = 'build/' + (shape === 'stack' ? 'icon' : shape) + '.svg'
  const source = fs.readFileSync(master, 'utf8')
  const mtime = Math.max(
    ...[master, __filename, require.resolve('../desktop/icons.json')].map(
      (f) => fs.statSync(f).mtimeMs,
    ),
  )
  if (shape === 'stack') raster('build/icon.png', source, 1024, mtime)
  for (const tone of ['D', 'L']) {
    finishes.forEach((_, index) => {
      const file = out + '/' + shape + '-' + tone + (index + 1) + '.png'
      raster(file, paint(source, index, tone === 'L', shape), 512, mtime)
    })
  }
}
