const { contextBridge, ipcRenderer } = require('electron')
contextBridge.exposeInMainWorld('cadre', {
  upgradeService: () => ipcRenderer.invoke('upgradeService'),
  appearance: (input) => ipcRenderer.invoke('appearance', input),
  request: (req) => ipcRenderer.invoke('cadre', req),
  pick: (workspace) => ipcRenderer.invoke('folder', { workspace }),
  pickRoot: (project) => ipcRenderer.invoke('folder', { project }),
  projectView: (input) => ipcRenderer.invoke('projectView', input),
  browser: (req) => ipcRenderer.invoke('browser', req),
  onBrowser: (cb) => {
    const handler = (_, data) => cb(data)
    ipcRenderer.on('browser-state', handler)
    return () => ipcRenderer.off('browser-state', handler)
  },
})
