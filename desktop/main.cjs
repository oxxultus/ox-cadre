const {
  app,
  BrowserWindow,
  WebContentsView,
  ipcMain,
  session,
  dialog,
  nativeTheme,
} = require('electron')
const path = require('node:path')
const { pathToFileURL } = require('node:url')
const { projectView } = require('./projects.cjs')
const { github } = require('./github.cjs')
const { request } = require('./service.cjs')
const { restore, appearance } = require('./appearance.cjs')
const index = path.resolve(__dirname, '../dist/index.html')
const source = pathToFileURL(index).href
const bin = app.isPackaged
  ? path.join(process.resourcesPath, 'bin', 'cadred')
  : path.resolve(__dirname, '../target/debug/cadred')
app.setName('Cadre')
if (process.env.CADRE_HOME)
  app.setPath('userData', path.resolve(process.env.CADRE_HOME, 'electron'))
let win
const previews = new Map()
const allowed = new Set([
  'overview',
  'saveProvider',
  'providerStatus',
  'providerModels',
  'searchChats',
  'editChat',
  'setWorkspace',
  'authOpen',
  'configure',
  'layout',
  'discover',
  'install',
  'skill',
  'chat',
  'send',
  'cancel',
  'termOpen',
  'termRead',
  'termWrite',
  'termResize',
  'termClose',
])
function handle(name, fn) {
  ipcMain.handle(name, (e, data) => {
    if (
      e.sender !== win?.webContents ||
      e.senderFrame !== win.webContents.mainFrame ||
      e.senderFrame.url !== source
    )
      throw Error('잘못된 요청입니다.')
    return fn(data)
  })
}
handle('appearance', appearance)
let authSession
function closeAuth() {
  if (!authSession) return
  request(bin, { op: 'termClose', project: authSession }).catch(() => {})
  authSession = undefined
}
handle('upgradeService', async () => {
  const data = await request(bin, { op: 'overview' })
  if (data.apiVersion >= 5) return
  if (data.chats.some((c) => c.status === 'running'))
    throw Error('진행 중인 작업이 끝나면 다시 시도하세요.')
  await request(bin, { op: 'shutdown' })
  await new Promise((resolve) => setTimeout(resolve, 300))
})
handle('cadre', async (data) => {
  if (!allowed.has(data.op)) throw Error('지원하지 않는 요청입니다.')
  const owner = win?.webContents
  const result = await request(bin, data)
  if (data.op === 'authOpen') {
    authSession = result
    if (owner?.isDestroyed() || owner !== win?.webContents) closeAuth()
  }
  if (data.op === 'termClose' && data.project === authSession) authSession = undefined
  return result
})
// Only paths explicitly selected through the native picker can be registered by the UI.
handle('projectView', async (input) => {
  const { config } = await request(bin, { op: 'overview' })
  const project = config.projects
    .flatMap((p) => [p, ...p.folders])
    .find((p) => p.id === input.project)
  if (!project) throw Error('등록된 프로젝트를 선택하세요.')
  if (['repo', 'pulls', 'newPull', 'item', 'openItem'].includes(input.op))
    return github(project.path, input)
  return projectView(project.path, input)
})
handle('folder', async ({ workspace, project }) => {
  const { filePaths } = await dialog.showOpenDialog(win, {
    title: project ? '작업 폴더 할당' : '프로젝트 폴더 열기',
    properties: ['openDirectory'],
  })
  if (!filePaths.length) return null
  return request(
    bin,
    project
      ? { op: 'addFolder', path: filePaths[0], project }
      : { op: 'add', path: filePaths[0], workspace },
  )
})
function allowedUrl(url) {
  try {
    const u = new URL(url)
    return ['http:', 'https:'].includes(u.protocol) && !u.username && !u.password
  } catch {
    return false
  }
}
function closePreview(key) {
  const preview = previews.get(key)
  if (!preview) return
  previews.delete(key)
  if (win && !win.isDestroyed()) win.contentView.removeChildView(preview)
  const content = preview.webContents
  if (!content.isDestroyed()) content.close()
}
function closePreviews() {
  for (const key of previews.keys()) closePreview(key)
}
function createPreview(project, key) {
  const partition = 'persist:cadre-' + project
  const isolated = session.fromPartition(partition)
  isolated.setPermissionRequestHandler((_, __, cb) => cb(false))
  isolated.setPermissionCheckHandler(() => false)
  isolated.removeAllListeners('will-download')
  isolated.on('will-download', (e) => e.preventDefault())
  const preview = new WebContentsView({
    webPreferences: {
      session: isolated,
      sandbox: true,
      nodeIntegration: false,
      contextIsolation: true,
      webSecurity: true,
    },
  })
  previews.set(key, preview)
  preview.setVisible(false)
  const contents = preview.webContents
  const report = (error = '') => {
    if (previews.get(key) === preview && win && !win.isDestroyed())
      win.webContents.send('browser-state', {
        key,
        url: contents.getURL(),
        error,
        loading: contents.isLoading(),
      })
  }
  contents.setWindowOpenHandler(() => ({ action: 'deny' }))
  for (const event of ['will-navigate', 'will-redirect'])
    contents.on(event, (e, url) => {
      if (!allowedUrl(url)) e.preventDefault()
    })
  for (const event of ['did-start-loading', 'did-stop-loading', 'did-navigate-in-page'])
    contents.on(event, () => report())
  contents.on('did-fail-load', (_, code, description, url, main) => {
    if (main && code !== -3) report(description)
  })
  win.contentView.addChildView(preview)
  return preview
}
handle('browser', ({ op, project, tab, bounds, url }) => {
  if (![project, tab].every((s) => typeof s === 'string' && /^[\w-]{1,96}$/.test(s)))
    throw Error('잘못된 브라우저 탭입니다.')
  const key = project + ':' + tab
  if (op === 'close') {
    closePreview(key)
    return
  }
  let preview = previews.get(key)
  if (op === 'open') {
    if (!allowedUrl(url)) throw Error('http 또는 https 주소를 입력하세요.')
    if (!preview) preview = createPreview(project, key)
  }
  if (!preview) return
  if (op === 'hide') {
    preview.setVisible(false)
    return
  }
  if (bounds) {
    const [width, height] = win.getContentSize()
    const { x, y, w, h } = bounds
    if (
      ![x, y, w, h].every(Number.isFinite) ||
      x < 0 ||
      y < 40 ||
      w < 30 ||
      h < 20 ||
      x + w > width + 2 ||
      y + h > height + 2
    ) {
      preview.setVisible(false)
      return
    }
    preview.setBounds({ x, y, width: w, height: h })
    preview.setVisible(true)
  }
  const c = preview.webContents
  if (op === 'open')
    return c.loadURL(url).catch((e) => {
      if (e.code !== 'ERR_ABORTED') throw e
    })
  if (op === 'back' && c.navigationHistory.canGoBack()) c.navigationHistory.goBack()
  if (op === 'forward' && c.navigationHistory.canGoForward()) c.navigationHistory.goForward()
  if (op === 'reload') c.reload()
})
function createWindow() {
  win = new BrowserWindow({
    title: 'Cadre',
    width: 1380,
    height: 900,
    minWidth: 960,
    minHeight: 630,
    titleBarStyle: process.platform === 'darwin' ? 'hiddenInset' : 'default',
    trafficLightPosition: { x: 16, y: 19 },
    backgroundColor: nativeTheme.shouldUseDarkColors ? '#212121' : '#ffffff',
    show: false,
    webPreferences: {
      preload: path.join(__dirname, 'preload.cjs'),
      nodeIntegration: false,
      contextIsolation: true,
      sandbox: true,
    },
  })
  win.webContents.on('will-navigate', (e) => e.preventDefault())
  win.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
  win.webContents.on('did-start-navigation', closePreviews)
  win.webContents.on('render-process-gone', closePreviews)
  win.webContents.on('render-process-gone', closeAuth)
  win.webContents.on('did-start-navigation', closeAuth)
  win.on('close', closeAuth)
  win.on('close', closePreviews)
  win.on('closed', () => {
    win = undefined
  })
  win.once('ready-to-show', () => win.show())
  win.loadFile(index)
}
app
  .whenReady()
  .then(async () => {
    restore()
    session.defaultSession.setPermissionRequestHandler((_, __, cb) => cb(false))
    const arg = process.argv.indexOf('--project')
    if (arg !== -1 && process.argv[arg + 1]) {
      const { config } = await request(bin, { op: 'overview' })
      await request(bin, {
        op: 'add',
        path: path.resolve(process.argv[arg + 1]),
        workspace: config.workspaces[0].id,
      })
    }
    createWindow()
    app.on('activate', () => {
      if (!win) createWindow()
    })
  })
  .catch((e) => {
    dialog.showErrorBox('Cadre', e.message)
    app.quit()
  })
app.on('window-all-closed', () => {
  app.quit()
})
