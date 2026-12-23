const { app, BrowserWindow, WebContentsView, ipcMain, session, dialog } = require('electron')
const path = require('node:path')
const { pathToFileURL } = require('node:url')
const { request } = require('./service.cjs')
const index = path.resolve(__dirname, '../dist/index.html')
const source = pathToFileURL(index).href
const bin = app.isPackaged
  ? path.join(process.resourcesPath, 'bin', 'cadred')
  : path.resolve(__dirname, '../target/debug/cadred')
app.setName('Cadre')
if (process.env.CADRE_HOME)
  app.setPath('userData', path.resolve(process.env.CADRE_HOME, 'electron'))
let win, preview, browserOwner
const allowed = new Set([
  'overview',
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
handle('cadre', (data) => {
  if (!allowed.has(data.op)) throw Error('지원하지 않는 요청입니다.')
  return request(bin, data)
})
// Only paths explicitly selected through the native picker can be registered by the UI.
handle('folder', async (workspace) => {
  const { filePaths } = await dialog.showOpenDialog(win, {
    title: '프로젝트 폴더 열기',
    properties: ['openDirectory'],
  })
  if (!filePaths.length) return null
  return request(bin, { op: 'add', path: filePaths[0], workspace })
})
function allowedUrl(url) {
  try {
    const u = new URL(url)
    return ['http:', 'https:'].includes(u.protocol) && !u.username && !u.password
  } catch {
    return false
  }
}
function closePreview() {
  if (!preview) return
  if (win && !win.isDestroyed()) win.contentView.removeChildView(preview)
  const content = preview.webContents
  preview = browserOwner = null
  if (!content.isDestroyed()) content.close()
}
function createPreview(project) {
  const partition = 'persist:cadre-' + project
  const isolated = session.fromPartition(partition)
  isolated.setPermissionRequestHandler((_, __, cb) => cb(false))
  isolated.setPermissionCheckHandler(() => false)
  isolated.removeAllListeners('will-download')
  isolated.on('will-download', (e) => e.preventDefault())
  preview = new WebContentsView({
    webPreferences: {
      session: isolated,
      sandbox: true,
      nodeIntegration: false,
      contextIsolation: true,
      webSecurity: true,
    },
  })
  browserOwner = project
  const contents = preview.webContents
  const report = (error = '') => {
    if (preview?.webContents === contents && win && !win.isDestroyed())
      win.webContents.send('browser-state', {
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
}
handle('browser', ({ op, project, bounds, url }) => {
  if (op === 'close') {
    closePreview()
    return
  }
  if (!/^[\w-]+$/.test(project)) throw Error('프로젝트 오류')
  if (op === 'open') {
    if (!allowedUrl(url)) throw Error('http 또는 https 주소를 입력하세요.')
    if (browserOwner !== project) {
      closePreview()
      createPreview(project)
    }
  }
  if (!preview || browserOwner !== project) return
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
    trafficLightPosition: { x: 18, y: 17 },
    backgroundColor: '#f8f8f7',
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
  win.webContents.on('did-start-navigation', () => closePreview())
  win.on('close', closePreview)
  win.on('closed', () => {
    win = undefined
  })
  win.once('ready-to-show', () => win.show())
  win.loadFile(index)
}
app
  .whenReady()
  .then(async () => {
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
