const { contextBridge, ipcRenderer } = require('electron')
contextBridge.exposeInMainWorld('cadre', {
  request: (req) => ipcRenderer.invoke('cadre', req),
  pick: (workspace) => ipcRenderer.invoke('folder', workspace),
  browser: (req) => ipcRenderer.invoke('browser', req),
  onBrowser: (cb) => {
    const handler = (_, data) => cb(data)
    ipcRenderer.on('browser-state', handler)
    return () => ipcRenderer.off('browser-state', handler)
  },
})
