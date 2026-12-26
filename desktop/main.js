// Upmix Desktop — Electron main process
// Serves the renderer over a custom app:// scheme (ES modules need a real origin),
// persists settings to userData, and drives the Rust `upmix-core` CLI as a child process.
const { app, BrowserWindow, ipcMain, dialog, protocol, net, Menu, shell } = require('electron');
const path = require('path');
const fs = require('fs');
const fsp = fs.promises;
const { pathToFileURL } = require('url');
const { spawn } = require('child_process');

const AUDIO_EXTS = new Set([
  'flac', 'wav', 'wave', 'mp3', 'm4a', 'mp4', 'aac', 'ogg', 'oga', 'opus', 'wma', 'aiff',
  'aif', 'alac', 'ape', 'wv', 'mpc', 'caf', 'mka', 'w64', 'amr', 'ac3', 'dts', 'm4b',
]);
// 目录扫描时跳过视频/大容器（用户显式用「文件」选才处理）
const SCAN_SKIP = new Set(['mp4', 'mka', 'ac3', 'dts', 'wma']);
const IMAGE_EXTS = new Set(['png', 'jpg', 'jpeg', 'webp', 'bmp', 'gif', 'avif']);

const APP_DIR = __dirname;
let child = null;
let cancelled = false;

// ---------------------------------------------------------------------------
// 日志：userData/logs/upmix-<时间戳>.log（主进程 + upmix-core 的 stdout/stderr 全录）
// ---------------------------------------------------------------------------
let logFile = null;
function ensureLogFile() {
  if (logFile) return logFile;
  try {
    const dir = path.join(app.getPath('userData'), 'logs');
    fs.mkdirSync(dir, { recursive: true });
    const d = new Date();
    const p2 = (n) => String(n).padStart(2, '0');
    const stamp = `${d.getFullYear()}${p2(d.getMonth() + 1)}${p2(d.getDate())}-${p2(d.getHours())}${p2(d.getMinutes())}${p2(d.getSeconds())}`;
    logFile = path.join(dir, `upmix-${stamp}.log`);
    // 只保留最近 20 份日志
    try {
      const old = fs.readdirSync(dir).filter((f) => f.startsWith('upmix-') && f.endsWith('.log')).sort();
      for (const f of old.slice(0, Math.max(0, old.length - 20))) {
        try { fs.unlinkSync(path.join(dir, f)); } catch (e) { /* ignore */ }
      }
    } catch (e) { /* ignore */ }
  } catch (e) { logFile = null; }
  return logFile;
}
function logLine(msg) {
  const line = `[${new Date().toISOString()}] ${msg}`;
  const f = ensureLogFile();
  if (f) { try { fs.appendFileSync(f, line + '\n', 'utf8'); } catch (e) { /* ignore */ } }
  try { console.log(line); } catch (e) { /* ignore */ }
}

const gotLock = app.requestSingleInstanceLock();
if (!gotLock) {
  // 已有实例在跑：交给那个实例去 focus，自身直接退出
  app.quit();
} else {
  app.on('second-instance', () => {
    const w = BrowserWindow.getAllWindows()[0];
    if (w) { if (w.isMinimized()) w.restore(); w.show(); w.focus(); }
  });
}

protocol.registerSchemesAsPrivileged([
  { scheme: 'app', privileges: { standard: true, secure: true, supportFetchAPI: true, stream: true, corsEnabled: true } },
]);

function createWindow() {
  const win = new BrowserWindow({
    width: 470,
    height: 840,
    minWidth: 400,
    minHeight: 620,
    backgroundColor: '#F7F8FA',
    title: 'Upmix Desktop',
    autoHideMenuBar: true,
    show: false,
    webPreferences: {
      preload: path.join(APP_DIR, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: false,
      webSecurity: true,
    },
  });
  win.once('ready-to-show', () => win.show());
  win.loadURL('app://upmix/renderer/index.html');
  win.center();
  return win;
}

app.whenReady().then(() => {
  if (!gotLock) return;
  Menu.setApplicationMenu(null);
  logLine(`Upmix Desktop 启动 core=${corePath()} userData=${app.getPath('userData')} log=${ensureLogFile()}`);

  protocol.handle('app', (request) => {
    try {
      const u = new URL(request.url);
      let rel = decodeURIComponent(u.pathname);
      if (rel === '/' || rel === '') rel = '/renderer/index.html';
      const file = path.normalize(path.join(APP_DIR, rel));
      if (!file.startsWith(APP_DIR)) return new Response('Forbidden', { status: 403 });
      return net.fetch(pathToFileURL(file).toString());
    } catch (e) {
      return new Response('Not found', { status: 404 });
    }
  });

  registerIpc();
  createWindow();
  app.on('activate', () => {
    if (BrowserWindow.getAllWindows().length === 0) createWindow();
  });
});

app.on('window-all-closed', () => {
  if (child) { try { child.kill('SIGTERM'); } catch (e) { /* ignore */ } }
  if (process.platform !== 'darwin') app.quit();
});

// ---------------------------------------------------------------------------
// paths & settings
// ---------------------------------------------------------------------------
function expandHome(p) {
  if (!p) return p;
  let s = String(p).trim();
  if (s === '~') return app.getPath('home');
  if (s.startsWith('~/') || s.startsWith('~\\')) return path.join(app.getPath('home'), s.slice(2));
  return s;
}

function settingsPath() {
  return path.join(app.getPath('userData'), 'settings.json');
}

async function readSettings() {
  const p = settingsPath();
  try {
    const txt = await fsp.readFile(p, 'utf8');
    try {
      return JSON.parse(txt);
    } catch (e) {
      // 坏 JSON：别静默覆盖掉现场，先备份
      const bak = `${p}.corrupt-${Date.now()}`;
      try { await fsp.rename(p, bak); } catch (e2) { /* ignore */ }
      logLine(`settings.json 解析失败，已备份到 ${bak}: ${e.message}`);
      return null;
    }
  } catch (e) {
    if (e && e.code !== 'ENOENT') logLine(`读取 settings 失败: ${e.message}`);
    return null;
  }
}

async function writeSettings(s) {
  if (!s || typeof s !== 'object' || Array.isArray(s)) {
    return { ok: false, error: '设置不是对象' };
  }
  const p = settingsPath();
  const tmp = `${p}.tmp-${process.pid}`;
  try {
    await fsp.mkdir(path.dirname(p), { recursive: true });
    // 原子写：先写临时文件再 rename，写一半崩溃不会截断原文件
    await fsp.writeFile(tmp, JSON.stringify(s, null, 2), { encoding: 'utf8', mode: 0o600 });
    await fsp.rename(tmp, p);
    return { ok: true };
  } catch (e) {
    try { await fsp.unlink(tmp); } catch (e2) { /* ignore */ }
    logLine(`写 settings 失败: ${e.message}`);
    return { ok: false, error: String(e.message || e) };
  }
}

// ---------------------------------------------------------------------------
// filesystem helpers
// ---------------------------------------------------------------------------
// 只扫目录顶层，规则与 CLI --batch 对齐（不递归）；符号链接也跟随一次 stat。
async function walkAudio(dir, _depth, out) {
  let entries;
  try { entries = await fsp.readdir(dir, { withFileTypes: true }); } catch (e) { return; }
  entries.sort((a, b) => a.name.localeCompare(b.name));
  for (const ent of entries) {
    if (ent.name.startsWith('.')) continue;
    const full = path.join(dir, ent.name);
    let isFile = ent.isFile();
    if (ent.isSymbolicLink()) {
      try { isFile = (await fsp.stat(full)).isFile(); } catch (e) { isFile = false; }
    }
    if (!isFile) continue;
    const ext = path.extname(ent.name).slice(1).toLowerCase();
    // 跳过自己产出的 5.1 成品（避免批量把 6 声道成品再混一遍）
    const stem = ent.name.replace(/\.[^.]+$/, '');
    if (AUDIO_EXTS.has(ext) && !SCAN_SKIP.has(ext) && !stem.endsWith('_5.1')) out.push(full);
  }
}

function mimeFor(p) {
  const ext = path.extname(p).slice(1).toLowerCase();
  switch (ext) {
    case 'png': return 'image/png';
    case 'webp': return 'image/webp';
    case 'gif': return 'image/gif';
    case 'bmp': return 'image/bmp';
    case 'avif': return 'image/avif';
    case 'svg': return 'image/svg+xml';
    default: return 'image/jpeg';
  }
}

// ---------------------------------------------------------------------------
// upmix-core process
// ---------------------------------------------------------------------------
function corePath() {
  const exe = process.platform === 'win32' ? 'upmix-core.exe' : 'upmix-core';
  const env = process.env.UPMIX_CORE;
  if (env && fs.existsSync(env)) return env;
  const cands = [
    path.join(process.resourcesPath || '', 'bin', exe),
    path.join(APP_DIR, 'bin', exe),
    path.join(APP_DIR, '..', 'target', 'release', exe),
    path.join(APP_DIR, '..', 'target', 'debug', exe),
  ];
  for (const c of cands) {
    try { if (fs.existsSync(c)) return c; } catch (e) { /* ignore */ }
  }
  return exe;
}

function buildArgs(opts) {
  const a = [];
  if (opts.batch) a.push('--batch', expandHome(opts.batch));
  else if (opts.input) a.push(expandHome(opts.input));
  if (opts.outdir) a.push('--outdir', expandHome(opts.outdir));
  a.push('--mode', opts.mode === 'auto' ? 'auto' : 'fast');
  // 数值参数统一用 --flag=value（负数的 -3 不会 clap 当成新选项）
  if (opts.mode === 'auto') {
    if (opts.keepStems) a.push('--keep-stems');
    if (opts.auto) {
      a.push(`--vocal-center=${opts.auto.vocalCenter ?? 1}`);
      a.push(`--vocal-width=${opts.auto.vocalWidth ?? 0.3}`);
      a.push(`--drum-center=${opts.auto.drumCenter ?? 0.15}`);
      a.push(`--other-surround=${opts.auto.otherSurround ?? 0.6}`);
      a.push(`--auto-lfe-gain-db=${opts.auto.lfeGain ?? -3}`);
      a.push(`--auto-lfe-hz=${opts.auto.lfeHz ?? 150}`);
    }
  } else if (opts.fast) {
    a.push(`--lfe-gain-db=${opts.fast.lfeGain ?? -3}`);
    a.push(`--surround-gain-db=${opts.fast.surGain ?? -3}`);
    a.push(`--surround-delay-ms=${opts.fast.surDelay ?? 12}`);
    a.push(`--vocal-boost-db=${opts.fast.vocal ?? 2}`);
    a.push(`--win-size=${opts.fast.win ?? 4096}`);
  }
  if (opts.format) a.push('--format', opts.format);
  if (opts.progress) a.push('--progress');
  return a;
}

function registerIpc() {
  ipcMain.on('renderer:error', (_e, msg) => console.error('[renderer]', msg));
  ipcMain.handle('env:home', () => {
    const home = app.getPath('home');
    try {
      const music = path.join(home, 'Music');
      if (fs.existsSync(music)) return music;
    } catch (e) { /* ignore */ }
    return home;
  });
  ipcMain.handle('settings:load', () => readSettings());
  ipcMain.handle('settings:save', (_e, s) => writeSettings(s));
  ipcMain.handle('logs:path', () => ensureLogFile());
  ipcMain.handle('logs:open', async () => {
    const f = ensureLogFile();
    if (!f) return { ok: false, error: '无法创建日志文件' };
    try { const err = await shell.openPath(path.dirname(f)); return err ? { ok: false, error: err, path: f } : { ok: true, path: f }; }
    catch (e) { return { ok: false, error: String(e.message || e), path: f }; }
  });

  ipcMain.handle('pick:files', async () => {
    const r = await dialog.showOpenDialog({
      properties: ['openFile', 'multiSelections'],
      filters: [{ name: '音频', extensions: [...AUDIO_EXTS] }, { name: '所有文件', extensions: ['*'] }],
    });
    return r.canceled ? [] : r.filePaths;
  });

  ipcMain.handle('pick:folder', async () => {
    const r = await dialog.showOpenDialog({ properties: ['openDirectory', 'createDirectory'] });
    return r.canceled || !r.filePaths.length ? null : r.filePaths[0];
  });

  ipcMain.handle('pick:image', async () => {
    const r = await dialog.showOpenDialog({
      properties: ['openFile'],
      filters: [{ name: '图片', extensions: [...IMAGE_EXTS] }],
    });
    return r.canceled || !r.filePaths.length ? null : r.filePaths[0];
  });

  ipcMain.handle('fs:listAudio', async (_e, dir) => {
    const target = expandHome(dir);
    const out = [];
    await walkAudio(target, 2, out);
    return out;
  });

  ipcMain.handle('image:dataUrl', async (_e, p) => {
    try {
      const buf = await fsp.readFile(expandHome(p));
      return `data:${mimeFor(p)};base64,${buf.toString('base64')}`;
    } catch (e) {
      return null;
    }
  });

  ipcMain.on('drop:paths', async (event, paths) => {
    try {
      if (!Array.isArray(paths) || !paths.length) return;
      const sender = event.sender;
      const dirs = [], files = [], images = [];
      for (const p of paths) {
        let st;
        try { st = await fsp.stat(p); } catch (e) { continue; }
        if (st.isDirectory()) dirs.push(p);
        else {
          const ext = path.extname(p).slice(1).toLowerCase();
          if (AUDIO_EXTS.has(ext)) files.push(p);
          else if (IMAGE_EXTS.has(ext)) images.push(p);
        }
      }
      if (dirs.length) sender.send('upmix:drop', { dir: dirs[0] });
      if (files.length) sender.send('upmix:drop', { files });
      if (images.length) sender.send('upmix:drop', { image: images[0] });
    } catch (e) { /* ignore */ }
  });

  ipcMain.handle('upmix:run', async (event, opts) => {
    if (child) return { error: '已有任务在运行' };
    const exe = corePath();
    const args = buildArgs(opts || {});
    if (!opts || (!opts.input && !opts.batch)) return { error: '没有输入文件' };
    logLine(`run: ${exe} ${args.map((a) => (/[\s"]/.test(a) ? JSON.stringify(a) : a)).join(' ')}`);
    let proc;
    try {
      proc = spawn(exe, args, { windowsHide: true });
    } catch (e) {
      logLine(`spawn 失败: ${e.message || e}`);
      return { error: `无法启动 upmix-core：${e.message || e}` };
    }
    child = proc;
    cancelled = false;
    const sender = event.sender;
    const send = (payload) => {
      try { if (!sender.isDestroyed()) sender.send('upmix:event', payload); } catch (e) { /* window closed */ }
    };
    send({ type: 'started', exe, args });
    let spawnErr = null;
    let buf = '';
    const push = (data) => {
      buf += data.toString('utf8');
      let idx;
      while ((idx = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, idx).replace(/\r$/, '');
        buf = buf.slice(idx + 1);
        if (line.trim()) {
          logLine(`[core] ${line}`);
          send({ type: 'line', text: line });
        }
      }
    };
    proc.stdout.on('data', push);
    proc.stderr.on('data', push);
    proc.on('error', (err) => {
      if (child === proc) child = null;
      cancelled = false;
      spawnErr = err.message || String(err);
      logLine(`core 错误: ${spawnErr}`);
      send({ type: 'error', message: `无法启动 upmix-core：${spawnErr}` });
    });
    proc.on('close', (code, signal) => {
      if (buf.trim()) {
        logLine(`[core] ${buf.trim()}`);
        send({ type: 'line', text: buf.trim() });
      }
      if (child === proc) child = null;
      const wasCancelled = cancelled || !!signal;
      cancelled = false;
      logLine(`run 结束 code=${code} signal=${signal || '-'} cancelled=${wasCancelled}`);
      send({
        type: 'done',
        code: wasCancelled ? 1 : (code ?? 1),
        signal: signal || null,
        cancelled: wasCancelled,
        message: wasCancelled ? '已取消。'
          : (code === 0 ? '完成。' : (spawnErr ? `无法启动 upmix-core：${spawnErr}` : null)),
      });
    });
    return { ok: true, exe, args };
  });

  ipcMain.handle('upmix:cancel', () => {
    if (!child) return { ok: false };
    cancelled = true;
    try { child.kill('SIGTERM'); } catch (e) { /* ignore */ }
    return { ok: true };
  });
}
