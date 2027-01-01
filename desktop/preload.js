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
  checkUpdate: () => ipcRenderer.invoke('update:check'),
  openExternal: (url) => ipcRenderer.invoke('shell:external', url),
  reportError: (m) => ipcRenderer.send('renderer:error', String(m)),
  // 返回退订函数：重复绑定前可先解绑，不会叠加双份事件
  onUpmixEvent: (cb) => {
    const h = (_e, d) => cb(d);
    ipcRenderer.on('upmix:event', h);
    return () => { try { ipcRenderer.removeListener('upmix:event', h); } catch (e) { /* ignore */ } };
  },
  onDrop: (cb) => {
    const h = (_e, d) => cb(d);
    ipcRenderer.on('upmix:drop', h);
    return () => { try { ipcRenderer.removeListener('upmix:drop', h); } catch (e) { /* ignore */ } };
  },
});

// 把渲染进程的错误打到终端，便于 Electron 里排查（headless/无 DevTools 时）
// 捕获阶段：资源（<script>/<link>/<img>）加载失败的 error 不冒泡，只有 capture 能收到
window.addEventListener('error', (e) => {
  try {
    if (e && e.target && e.target !== window) {
      const t = e.target;
      ipcRenderer.send('renderer:error', `resource load failed: ${t.tagName || '?'} ${t.src || t.href || ''}`);
      return;
    }
    ipcRenderer.send('renderer:error', `${e.message} @ ${e.filename}:${e.lineno}`);
  } catch (err) { /* ignore */ }
}, true);
window.addEventListener('unhandledrejection', (e) => {
  try { ipcRenderer.send('renderer:error', `unhandledrejection: ${e.reason && e.reason.stack ? e.reason.stack : e.reason}`); } catch (err) { /* ignore */ }
});

// 文件拖放：renderer 的 File 对象拿不到真实路径，必须用 webUtils.getPathForFile
window.addEventListener('drop', (e) => {
  try {
    const files = [...(e.dataTransfer && e.dataTransfer.files ? e.dataTransfer.files : [])];
    const raw = files.map((f) => {
      try { return webUtils.getPathForFile(f); } catch (err) { return ''; }
    });
    const paths = raw.filter(Boolean);
    const skipped = raw.length - paths.length; // 没有本地路径的虚拟文件：让界面 toast 告知，不静默丢弃
    if (paths.length || skipped) ipcRenderer.send('drop:paths', { paths, skipped });
  } catch (err) {
    try { ipcRenderer.send('renderer:error', `drop 处理失败: ${err && err.message ? err.message : err}`); } catch (e2) { /* ignore */ }
  }
}, true);
