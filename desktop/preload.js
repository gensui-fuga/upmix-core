// Upmix Desktop — Electron preload (context isolation bridge)
const { contextBridge, ipcRenderer, webUtils } = require('electron');

contextBridge.exposeInMainWorld('upmix', {
  platform: process.platform,
  pickFiles: () => ipcRenderer.invoke('pick:files'),
  pickFolder: () => ipcRenderer.invoke('pick:folder'),
  pickImage: () => ipcRenderer.invoke('pick:image'),
  listAudio: (dir) => ipcRenderer.invoke('fs:listAudio', dir),
  loadSettings: () => ipcRenderer.invoke('settings:load'),
  saveSettings: (s) => ipcRenderer.invoke('settings:save', s),
  imageDataUrl: (p) => ipcRenderer.invoke('image:dataUrl', p),
  home: () => ipcRenderer.invoke('env:home'),
  runUpmix: (o) => ipcRenderer.invoke('upmix:run', o),
  cancelUpmix: () => ipcRenderer.invoke('upmix:cancel'),
  logPath: () => ipcRenderer.invoke('logs:path'),
  openLogs: () => ipcRenderer.invoke('logs:open'),
  onUpmixEvent: (cb) => { ipcRenderer.on('upmix:event', (_e, d) => cb(d)); },
  onDrop: (cb) => { ipcRenderer.on('upmix:drop', (_e, d) => cb(d)); },
});

// 把渲染进程的错误打到终端，便于 Electron 里排查（headless/无 DevTools 时）
window.addEventListener('error', (e) => {
  try { ipcRenderer.send('renderer:error', `${e.message} @ ${e.filename}:${e.lineno}`); } catch (err) { /* ignore */ }
});
window.addEventListener('unhandledrejection', (e) => {
  try { ipcRenderer.send('renderer:error', `unhandledrejection: ${e.reason && e.reason.stack ? e.reason.stack : e.reason}`); } catch (err) { /* ignore */ }
});

// 文件拖放：renderer 的 File 对象拿不到真实路径，必须用 webUtils.getPathForFile
window.addEventListener('drop', (e) => {
  try {
    const files = [...(e.dataTransfer && e.dataTransfer.files ? e.dataTransfer.files : [])];
    const paths = files.map((f) => {
      try { return webUtils.getPathForFile(f); } catch (err) { return ''; }
    }).filter(Boolean);
    if (paths.length) ipcRenderer.send('drop:paths', paths);
  } catch (err) { /* ignore */ }
}, true);
