// ============================================================================
// Upmix Desktop renderer — Material You + Liquid Glass
// Electron IPC (window.upmix) when available; otherwise mock/preview mode
// ============================================================================
import { ICONS } from './icons.js';
import { themeFromSourceColor, argbFromHex, hexFromArgb } from './vendor/mcu.js';

const $ = (s, el = document) => el.querySelector(s);
const $$ = (s, el = document) => [...el.querySelectorAll(s)];

const api = window.upmix || null;
const isAppShell = location.protocol === 'app:';
const reduceMQ = typeof window.matchMedia === 'function' ? window.matchMedia('(prefers-reduced-motion: reduce)') : null;
function prefReduce() { return !!(reduceMQ && reduceMQ.matches); }

// 与 desktop/main.js 的 AUDIO_EXTS 保持一致
const AUDIO_EXTS = new Set([
  'flac', 'wav', 'wave', 'mp3', 'm4a', 'mp4', 'aac', 'ogg', 'oga', 'opus', 'wma', 'aiff',
  'aif', 'alac', 'ape', 'wv', 'mpc', 'caf', 'mka', 'w64', 'amr', 'ac3', 'dts', 'm4b',
]);

/** 统一 basename：Windows 反斜杠与 POSIX 斜杠都识别 */
function baseName(p) {
  const parts = String(p || '').split(/[\\/]/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : '';
}
/** 父目录名（同名文件在列表里区分来源） */
function parentName(p) {
  const parts = String(p || '').split(/[\\/]/).filter(Boolean);
  return parts.length >= 2 ? parts[parts.length - 2] : '';
}
/** 去重用的规范化路径：统一斜杠、去尾斜杠、Windows 下忽略大小写 */
function normPath(p) {
  let s = String(p || '').trim().replace(/\\/g, '/');
  while (s.length > 1 && s.endsWith('/')) s = s.slice(0, -1);
  if (/^[A-Za-z]:/.test(s) || (api && api.platform === 'win32')) s = s.toLowerCase();
  return s;
}
function isAudioPath(p) {
  const s = String(p || '');
  const i = s.lastIndexOf('.');
  return i > 0 && AUDIO_EXTS.has(s.slice(i + 1).toLowerCase());
}

// 主世界错误上报（preload 隔离世界的 window error 收不到这里的运行时异常）
function reportClientError(msg) {
  try { if (api && typeof api.reportError === 'function') api.reportError(String(msg)); } catch (e) { /* ignore */ }
}
window.addEventListener('error', (e) => {
  try {
    if (e && e.target && e.target !== window) {
      const t = e.target;
      reportClientError(`resource load failed: ${t.tagName || '?'} ${t.src || t.href || ''}`);
      return;
    }
    reportClientError(`${e.message || 'error'} @ ${e.filename || ''}:${e.lineno || 0}`);
  } catch (err) { /* ignore */ }
}, true);
window.addEventListener('unhandledrejection', (e) => {
  try {
    const r = e && e.reason;
    reportClientError('unhandledrejection: ' + (r && r.stack ? r.stack : String(r)));
  } catch (err) { /* ignore */ }
});

// ---------------------------------------------------------------------------
// Theme presets (surface + ink + fallback accent; Monet overrides accent roles)
// ---------------------------------------------------------------------------
const THEMES = [
  { id: 'washi',      name: '和纸', accent: '#B04A35', sw: ['#F6F1E8', '#E9DFD0', '#B04A35'] },
  { id: 'plain',      name: '素白', accent: '#0B57D0', sw: ['#FFFFFF', '#EEF1F6', '#0B57D0'] },
  { id: 'millennium', name: '千禧', accent: '#0C6585', sw: ['#DFE4EA', '#AEB7C4', '#0C6585'] },
  { id: 'dream',      name: '梦核', accent: '#6A3CB0', sw: ['#EFE7F6', '#E2F0EE', '#6A3CB0'] },
  { id: 'ink',        name: '墨夜', accent: '#86B2D4', sw: ['#15171B', '#252A33', '#86B2D4'] },
  { id: 'neon',       name: '霓虹', accent: '#FF4DA6', sw: ['#12151C', '#2A2036', '#FF4DA6'] },
];
const DARK_THEMES = new Set(['ink', 'neon']);
const CARD_IDS = ['card-source', 'card-mode', 'card-params', 'card-run'];

const SAMPLE_FILES = [
  { path: '/home/ye/Music/夏の終わり.flac', name: '夏の終わり.flac' },
  { path: '/home/ye/Music/夜に駆ける.flac', name: '夜に駆ける.flac' },
  { path: '/home/ye/Music/LOSER.flac', name: 'LOSER.flac' },
];

const DEFAULTS = {
  theme: 'plain',
  glass: 'liquid',
  monet: true,
  monetWallpaper: true,
  monetCards: true,
  cardAlpha: 90,
  reduceMotion: false,
  speed: 1,
  tab: 'mix',
  mode: 'fast',
  batch: false,
  indir: '',
  outdir: '',
  format: 'flac',
  keepStems: false,
  selected: 0,
  selectedPath: '',
  multiPick: new Set(),
  manualFiles: [],
  hiddenFiles: [],
  lastLight: 'plain',
  lastDark: 'ink',
  fast: { lfeGain: -3, surGain: -3, surDelay: 12, vocal: 2, win: 4096 },
  auto: { vocalCenter: 1, vocalWidth: 0.3, drumCenter: 0.15, otherSurround: 0.6, lfeGain: -3, lfeHz: 150 },
  wallpaperPath: '',
  cardPaths: ['', '', '', ''],
  savedImages: { wallpaper: '', cards: ['', '', '', ''] },
};

const state = {
  ...structuredClone(DEFAULTS),
  files: [],
  running: false,
  images: { wallpaper: null, cards: [null, null, null, null] },
  sizes: { wallpaper: null, cards: [null, null, null, null] },
  seeds: { wallpaper: null, cards: [null, null, null, null] },
  seedHex: '#0B57D0',
};

let saveTimer = null;
let saveTimer2 = null;

// ---------------------------------------------------------------------------
// Toast
// ---------------------------------------------------------------------------
let toastTimer = null;
function toast(msg, ms) {
  const el = $('#toast');
  el.textContent = msg;
  el.classList.add('show');
  clearTimeout(toastTimer);
  // 含路径/原因的长消息多停一会，别没来得及看就消失
  const wait = Number.isFinite(ms) ? ms : Math.min(6000, 1900 + Math.max(0, String(msg).length - 20) * 40);
  toastTimer = setTimeout(() => el.classList.remove('show'), wait);
}

// ---------------------------------------------------------------------------
// Color helpers & Monet
// ---------------------------------------------------------------------------
function hexToRgb(hex) {
  const h = hex.replace('#', '');
  const n = parseInt(h.length === 3 ? h.split('').map(c => c + c).join('') : h, 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}
function rgbToHex(r, g, b) {
  const f = v => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, '0');
  return `#${f(r)}${f(g)}${f(b)}`;
}
function rgbToHsl(r, g, b) {
  r /= 255; g /= 255; b /= 255;
  const mx = Math.max(r, g, b), mn = Math.min(r, g, b);
  let h = 0, s = 0; const l = (mx + mn) / 2;
  if (mx !== mn) {
    const d = mx - mn;
    s = l > 0.5 ? d / (2 - mx - mn) : d / (mx + mn);
    if (mx === r) h = ((g - b) / d + (g < b ? 6 : 0)) / 6;
    else if (mx === g) h = ((b - r) / d + 2) / 6;
    else h = ((r - g) / d + 4) / 6;
  }
  return [h, s, l];
}

/** 12 桶色相加权 → 种子色（同 Rust 版 Monet seed） */
function seedFromPixels(data) {
  const bins = new Array(12).fill(0);
  const sums = Array.from({ length: 12 }, () => [0, 0, 0]);
  const avg = [0, 0, 0];
  let n = 0;
  for (let i = 0; i < data.length; i += 4) {
    const [r, g, b, a] = [data[i], data[i + 1], data[i + 2], data[i + 3]];
    if (a < 128) continue;
    n++;
    avg[0] += r; avg[1] += g; avg[2] += b;
    const [h, s, l] = rgbToHsl(r, g, b);
    const w = s * s * (0.15 + 0.85 * l);
    const bi = Math.min(11, Math.floor(h * 12));
    bins[bi] += w;
    sums[bi][0] += r * w; sums[bi][1] += g * w; sums[bi][2] += b * w;
  }
  if (!n) return null;
  let best = 0;
  for (let i = 1; i < 12; i++) if (bins[i] > bins[best]) best = i;
  // 低饱和/灰图：返回 null 交给主题默认强调色（M3 对中性种子会生成青色调色板，和图片无关）
  if (bins[best] < 0.02 * n) {
    return null;
  }
  const w = bins[best];
  return rgbToHex(sums[best][0] / w, sums[best][1] / w, sums[best][2] / w);
}

function loadImage(url) {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error('图片无法加载'));
    img.src = url;
  });
}

async function analyzeImage(url) {
  try {
    const img = await loadImage(url);
    const n = 64;
    const c = document.createElement('canvas');
    c.width = n; c.height = n;
    const ctx = c.getContext('2d', { willReadFrequently: true });
    ctx.drawImage(img, 0, 0, n, n);
    const data = ctx.getImageData(0, 0, n, n).data;
    return { seed: seedFromPixels(data), w: img.naturalWidth || img.width, h: img.naturalHeight || img.height };
  } catch (e) {
    return null;
  }
}

function effectiveSeed() {
  if (!state.monet) return null;
  if (state.monetWallpaper && state.seeds.wallpaper) return state.seeds.wallpaper;
  if (state.monetCards) {
    for (let i = 0; i < 4; i++) if (state.seeds.cards[i]) return state.seeds.cards[i];
  }
  return null;
}
function seedSourceLabel() {
  if (!state.monet) return '已关闭';
  if (state.monetWallpaper && state.seeds.wallpaper) return '来自壁纸';
  if (state.monetCards) {
    for (let i = 0; i < 4; i++) if (state.seeds.cards[i]) return `来自卡片 ${i + 1}`;
  }
  const anySeed = state.seeds.wallpaper || state.seeds.cards.some(Boolean);
  return anySeed ? '图片为中性色 · 默认' : '默认';
}

/** 压缩成 ≤max px 的 JPEG dataURL（≤~200KB），用于把壁纸/卡片图持久化进 settings.json */
async function compressImage(url, max = 900) {
  try {
    const img = await loadImage(url);
    const w = img.naturalWidth || img.width, h = img.naturalHeight || img.height;
    const s = Math.min(1, max / Math.max(w, h));
    const c = document.createElement('canvas');
    c.width = Math.max(1, Math.round(w * s)); c.height = Math.max(1, Math.round(h * s));
    const g = c.getContext('2d');
    g.drawImage(img, 0, 0, c.width, c.height);
    return c.toDataURL('image/jpeg', 0.82);
  } catch (e) {
    return url;
  }
}

/** 应用主题：dataset + Monet 生成的 M3 色板变量 */
function applyTheme() {
  const html = document.documentElement;
  const preset = THEMES.find(t => t.id === state.theme) || THEMES[1];
  state.theme = preset.id;
  const dark = DARK_THEMES.has(preset.id);
  html.dataset.theme = preset.id;
  html.dataset.glass = state.glass;

  const root = html.style;
  let accent, onAccent;
  if (state.monet) {
    const seed = effectiveSeed() || preset.accent;
    state.seedHex = seed;
    const theme = themeFromSourceColor(argbFromHex(seed));
    const s = dark ? theme.schemes.dark : theme.schemes.light;
    accent = hexFromArgb(s.primary);
    onAccent = hexFromArgb(s.onPrimary);
    root.setProperty('--accent-soft', hexFromArgb(s.primaryContainer));
    root.setProperty('--accent-soft-ink', hexFromArgb(s.onPrimaryContainer));
  } else {
    accent = preset.accent;
    onAccent = dark ? '#0F1B24' : '#ffffff';
    state.seedHex = accent;
    // 关闭 Monet 时交还给 CSS 主题预设（内联值会压死各主题自己的 accent-soft-ink）
    root.removeProperty('--accent-soft');
    root.removeProperty('--accent-soft-ink');
  }
  const [ar, ag, ab] = hexToRgb(accent);
  root.setProperty('--accent', accent);
  root.setProperty('--accent-rgb', `${ar}, ${ag}, ${ab}`);
  root.setProperty('--on-accent', onAccent);

  applyTransparency();

  // motion：系统 prefers-reduced-motion 与手动「减少动效」取或集，避免内联 --motion 压死系统偏好
  const reduce = state.reduceMotion || prefReduce();
  root.setProperty('--motion', reduce ? '0.01' : String(state.speed));
  html.classList.toggle('reduce-motion', reduce);

  // seed readout
  $('#seed-hex').textContent = state.seedHex.toUpperCase();
  $('#seed-dot').style.background = state.seedHex;
  $('#monet-state').textContent = seedSourceLabel();
  // quick theme button icon
  $('#btn-quick-theme').innerHTML = `<span class="ms" aria-hidden="true">${ICONS[dark ? 'light_mode' : 'dark_mode']}</span>`;
  // 主题/取色变了 → 默认壁纸（也是液态玻璃折射的底）需要重画；用户自己设了壁纸就不动
  if (!state.images.wallpaper) applyWallpaper();
  scheduleGlass();
}

/** 只更新透明度相关变量（滑块 input 用，避免每个刻度都重跑整套 Monet 调色板 + 主题重绘） */
function applyTransparency() {
  const root = document.documentElement.style;
  const a = state.cardAlpha / 100;
  root.setProperty('--card-a', '1');
  root.setProperty('--frost-a', (0.62 * a).toFixed(3));
  root.setProperty('--dock-a', (state.glass === 'none' ? 0.95 : 0.56 * a + 0.04).toFixed(2));
  // 液态玻璃：表面色叠得越实，文字对比越稳（暗色主题尤其需要——浅色壁纸透上来会压对比）
  const darkTheme = DARK_THEMES.has(state.theme);
  root.setProperty('--glass-tint-a', ((darkTheme ? 0.42 : 0.30) * a + (darkTheme ? 0.18 : 0.10)).toFixed(3));
}

// ---------------------------------------------------------------------------
// Wallpaper / card images
// ---------------------------------------------------------------------------
function hslCss(h, s, l, a) {
  h = ((h % 1) + 1) % 1;
  const hue2rgb = (p, q, t) => {
    if (t < 0) t += 1; if (t > 1) t -= 1;
    if (t < 1 / 6) return p + (q - p) * 6 * t;
    if (t < 1 / 2) return q;
    if (t < 2 / 3) return p + (q - p) * (2 / 3 - t) * 6;
    return p;
  };
  const q = l < 0.5 ? l * (1 + s) : l + s - l * s, p = 2 * l - q;
  const r = Math.round(hue2rgb(p, q, h + 1 / 3) * 255);
  const g = Math.round(hue2rgb(p, q, h) * 255);
  const b = Math.round(hue2rgb(p, q, h - 1 / 3) * 255);
  return `rgba(${r},${g},${b},${a})`;
}

// 每个主题的程序化壁纸（Material You Bloom 风：大面积柔光色块 + 细颗粒）。
// 它同时是三档玻璃的「底」——没有可被模糊/折射的图案，玻璃档位就看不出来。
let _wallCache = { key: '', url: '' };
function defaultWallpaperURL() {
  const cs = getComputedStyle(document.documentElement);
  const accent = cs.getPropertyValue('--accent').trim() || '#0B57D0';
  const key = `${state.theme}|${accent}|${DARK_THEMES.has(state.theme) ? 'd' : 'l'}`;
  if (_wallCache.key === key) return _wallCache.url;
  const dark = DARK_THEMES.has(state.theme);
  const W = 750, H = 1334;
  const c = document.createElement('canvas');
  c.width = W; c.height = H;
  const g = c.getContext('2d');
  const [ar, ag, ab] = hexToRgb(accent);
  const [hue, sat] = rgbToHsl(ar, ag, ab);
  const hs = Math.min(0.85, Math.max(0.45, sat));

  g.fillStyle = dark ? '#101218' : '#f2f0ec';
  g.fillRect(0, 0, W, H);

  // 第一层：大面柔光
  const glows = [
    [0.84, 0.10, 0.60, 0.00, hs, dark ? 0.56 : 0.74, 0.70],
    [0.08, 0.36, 0.50, 0.10, hs * 0.9, dark ? 0.50 : 0.80, 0.60],
    [0.34, 0.90, 0.55, -0.09, hs, dark ? 0.48 : 0.70, 0.62],
  ];
  for (const [bx, by, br, dh, bs, bl, ba] of glows) {
    g.filter = `blur(${Math.round(W * 0.11)}px)`;
    g.fillStyle = hslCss(hue + dh, bs, bl, ba);
    g.beginPath();
    g.arc(bx * W, by * H, br * W, 0, Math.PI * 2);
    g.fill();
  }
  g.filter = 'none';
  // 第二层：清晰几何（大圆 / 圆环 / 斜带）。没有锐利边缘，磨砂与折射在截图上看不出差别。
  g.fillStyle = hslCss(hue, hs, dark ? 0.60 : 0.68, 0.42);
  g.beginPath(); g.arc(W * 0.82, H * 0.14, W * 0.36, 0, Math.PI * 2); g.fill();
  g.strokeStyle = hslCss(hue + 0.04, hs, dark ? 0.76 : 0.52, 0.55);
  g.lineWidth = W * 0.030;
  g.beginPath(); g.arc(W * 0.82, H * 0.14, W * 0.235, 0, Math.PI * 2); g.stroke();
  g.fillStyle = hslCss(hue - 0.08, hs * 0.9, dark ? 0.52 : 0.76, 0.38);
  g.save(); g.translate(W * 0.5, H * 0.60); g.rotate(-Math.PI / 5.5); g.fillRect(-W, -W * 0.075, W * 2, W * 0.15); g.restore();
  g.fillStyle = hslCss(hue + 0.10, hs, dark ? 0.62 : 0.66, 0.30);
  g.save(); g.translate(W * 0.45, H * 0.72); g.rotate(Math.PI / 4.6); g.fillRect(-W, -W * 0.042, W * 2, W * 0.084); g.restore();
  g.strokeStyle = hslCss(hue + 0.03, hs, dark ? 0.70 : 0.58, 0.60);
  g.lineWidth = W * 0.032;
  g.beginPath(); g.arc(W * 0.14, H * 0.86, W * 0.31, 0, Math.PI * 2); g.stroke();
  g.fillStyle = hslCss(hue - 0.02, hs, dark ? 0.56 : 0.72, 0.36);
  g.beginPath(); g.arc(W * 0.14, H * 0.86, W * 0.16, 0, Math.PI * 2); g.fill();
  g.fillStyle = hslCss(hue + 0.06, hs, dark ? 0.80 : 0.98, 0.30);
  g.beginPath(); g.arc(W * 0.66, H * 0.44, W * 0.055, 0, Math.PI * 2); g.fill();
  g.beginPath(); g.arc(W * 0.30, H * 0.24, W * 0.040, 0, Math.PI * 2); g.fill();
  g.beginPath(); g.arc(W * 0.90, H * 0.55, W * 0.048, 0, Math.PI * 2); g.fill();
  // 细斜纹 + 小圆点：给磨砂/折射足够的高频细节（否则平滑渐变上看不出 glass 差异）
  g.strokeStyle = dark ? 'rgba(255,255,255,0.075)' : 'rgba(0,0,0,0.055)';
  g.lineWidth = 2;
  g.beginPath();
  for (let x = -H; x < W; x += 24) { g.moveTo(x, 0); g.lineTo(x + H * 0.5, H); }
  g.stroke();
  g.fillStyle = dark ? 'rgba(255,255,255,0.16)' : 'rgba(0,0,0,0.10)';
  for (let yy = 40, row = 0; yy < H; yy += 86, row++) {
    for (let xx = (row % 2 ? 44 : 12); xx < W; xx += 88) {
      g.beginPath(); g.arc(xx, yy, 2.8, 0, Math.PI * 2); g.fill();
    }
  }
  // 细颗粒（纸感的低对比噪点）
  for (let i = 0; i < 2600; i++) {
    const x = (i * 1973.13) % W, y = (i * 3571.77) % H;
    g.fillStyle = dark ? 'rgba(255,255,255,0.022)' : 'rgba(0,0,0,0.020)';
    g.fillRect(x, y, 1.4, 1.4);
  }
  const url = c.toDataURL('image/jpeg', 0.9);
  _wallCache = { key, url };
  return url;
}

function applyWallpaper() {
  const custom = state.images.wallpaper;
  let src = custom;
  if (!src) {
    src = defaultWallpaperURL();
    state.defaultWall = src;
  } else {
    state.defaultWall = null;
  }
  const el = $('#wallpaper');
  if (src) {
    el.style.backgroundImage = `url("${src}")`;
    el.style.backgroundSize = 'cover';
    el.style.backgroundPosition = 'center';
  } else {
    el.style.backgroundImage = '';
    el.style.backgroundSize = '';
    el.style.backgroundPosition = '';
  }
  updateThumb('wallpaper', custom);
  pruneGlassTex();
  scheduleGlass();
}

function updateThumb(kind, url) {
  const el = kind === 'wallpaper' ? $('#thumb-wallpaper') : $(`#thumb-card-${kind}`);
  if (!el) return;
  el.style.backgroundImage = url ? `url("${url}")` : '';
  const nameEl = kind === 'wallpaper' ? $('#wallpaper-name') : $(`#card-name-${kind}`);
  if (!nameEl) return;
  let label, title;
  if (kind === 'wallpaper') {
    const p = state.wallpaperPath || '';
    label = url ? (baseName(p) || '自定义图片') : '主题壁纸（默认）';
    title = url ? p : '';
  } else {
    const p = (state.cardPaths && state.cardPaths[kind]) || '';
    label = url ? (baseName(p) || '自定义图片') : '未设置';
    title = url ? p : '';
  }
  nameEl.textContent = label;
  nameEl.title = title;
}

function applyCardImages() {
  CARD_IDS.forEach((id, i) => {
    const card = document.getElementById(id);
    if (!card) return;
    const img = state.images.cards[i];
    // 恢复/预览设定的卡片图也要刷新设置页缩略图与名称
    updateThumb(i, img);
    // 液态玻璃且设了卡片图：作为玻璃折射源（GLASS.tex）展示，不再叠 card-bg/scrim
    const useLens = state.glass === 'liquid' && !!img;
    let bg = card.querySelector(':scope > .card-bg');
    let scrim = card.querySelector(':scope > .card-scrim');
    if (img && !useLens) {
      if (!bg) {
        bg = document.createElement('div'); bg.className = 'card-bg';
        scrim = document.createElement('div'); scrim.className = 'card-scrim';
        card.prepend(scrim); card.prepend(bg);
      }
      bg.style.backgroundImage = `url("${img}")`;
      card.classList.add('has-image');
      const sa = state.glass === 'none' ? 0.9 : state.glass === 'frosted' ? 0.76 : 0.64;
      card.style.setProperty('--scrim-a', String(sa));
      card.style.setProperty('--scrim-b', String(Math.min(1, sa + 0.1)));
    } else {
      if (bg) bg.remove();
      if (scrim) scrim.remove();
      card.classList.remove('has-image');
    }
  });
  pruneGlassTex();
  applyGlassLayers();
}

// ---------------------------------------------------------------------------
// 液态玻璃（FlClash ultra 配方）：WebGL 画布 = 圆角 bevel 折射 + 色散 + rim 高光 + 发丝线
// 光学参数取自 prism_ui LiquidGlassStyle：bevel 20dp / refraction 60dp /
// saturation 1.5-2.1 / rim 0.28-0.6 / rimWidth 1.2dp / dispersion 6.5 / haze 0.72 + hazeBlur 15.6dp
// ---------------------------------------------------------------------------
const GLASS = { raf: 0, tex: new Map(), gl: new WeakMap(), warned: false };
let glassDead = false;

const GLASS_VS = `
attribute vec2 a_pos;
varying vec2 v_pos;
void main() {
  v_pos = vec2(a_pos.x * 0.5 + 0.5, 0.5 - a_pos.y * 0.5); // y 向下，与 DOM 坐标一致
  gl_Position = vec4(a_pos, 0.0, 1.0);
}`;

const GLASS_FS = `
precision highp float;
varying vec2 v_pos;
uniform sampler2D u_tex;    // 背景原图（sharp 份额）
uniform sampler2D u_blur;   // 预模糊图（haze）
uniform vec2 u_size;        // 卡片 CSS 尺寸
uniform vec2 u_origin;      // 卡片左上角在视口中的位置
uniform vec3 u_wall;        // 背景 cover 在视口中的 offsetX / offsetY / scale
uniform vec2 u_texSize;     // 背景图原始尺寸
uniform vec4 u_shape;       // 圆角, bevel, refraction, dispersion
uniform vec4 u_tint;        // 表面着色 rgba
uniform vec4 u_opt;         // saturation, brightness, rim, hairline
uniform float u_haze;       // 模糊份额

float sdRound(vec2 p, vec2 hs, float r) {
  vec2 q = abs(p) - hs + r;
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
vec2 nRound(vec2 p, vec2 hs, float r) {
  vec2 q = abs(p) - hs + r;
  if (q.x > 0.0 && q.y > 0.0) return normalize(sign(p) * q);
  if (q.x > q.y) return vec2(sign(p.x), 0.0);
  return vec2(0.0, sign(p.y));
}
vec2 uvAt(vec2 pagePoint) { return (pagePoint - u_wall.xy) / u_wall.z / u_texSize; }

void main() {
  vec2 p = v_pos * u_size;
  vec2 hs = u_size * 0.5;
  vec2 c = p - hs;
  float r = min(u_shape.x, min(hs.x, hs.y));
  float dist = sdRound(c, hs, r);
  float inset = -dist;
  vec2 n = nRound(c, hs, r);

  float bevel = min(u_shape.y, min(hs.x, hs.y) * 0.5);
  float rise = 1.0 - clamp(inset / bevel, 0.0, 1.0);
  // 圆弧剖面 bevel：越靠边越陡，把外侧内容挤进边缘
  float depth = min(u_shape.z, min(hs.x, hs.y)) * (1.0 - sqrt(max(0.0, 1.0 - rise * rise)));
  vec2 shift = -n * depth;
  vec2 pageP = u_origin + p + shift;
  vec2 uv = uvAt(pageP);

  vec3 sharp = texture2D(u_tex, uv).rgb;
  vec3 haze = texture2D(u_blur, uv).rgb;
  vec3 col = mix(sharp, haze, u_haze);
  float lum = dot(col, vec3(0.2126, 0.7152, 0.0722));
  col = mix(vec3(lum), col, u_opt.x) * u_opt.y;

  // 色散：R/B 沿边缘切向错开（只在 bevel 带内）
  float partMask = (1.0 - smoothstep(0.0, bevel * 1.8, inset)) * smoothstep(0.0, 1.5, inset);
  vec2 part = vec2(n.y, -n.x) * 0.5 * u_shape.w * partMask * (0.6 + 0.4 * abs(n.y));
  vec2 uvR = uvAt(pageP + part);
  vec2 uvB = uvAt(pageP - part);
  col.r = mix(texture2D(u_blur, uvR).r, col.r, 0.15);
  col.b = mix(texture2D(u_blur, uvB).b, col.b, 0.15);

  // 表面 tint
  col = mix(col, u_tint.rgb, u_tint.a);

  // rim 高光（顶/底，1.3dp 内淡出）
  float up = clamp(-n.y, 0.0, 1.0);
  float down = clamp(n.y, 0.0, 1.0);
  float hl = (up + down) * (1.0 - smoothstep(0.0, 2.4, inset)) * u_opt.z;
  col += vec3(hl * 0.55);

  // 最外暗线 + 发丝白线
  float line = (1.0 - smoothstep(0.0, 1.2, inset)) * 0.16;
  col *= 1.0 - line;
  float hair = (1.0 - smoothstep(0.0, 1.0, inset)) * u_opt.w;
  col = mix(col, vec3(1.0), hair * 0.35);

  float aa = 1.0 - smoothstep(-0.8, 0.8, dist);
  gl_FragColor = vec4(col, aa);
}`;

function glassGL(canvas) {
  let st = GLASS.gl.get(canvas);
  if (st) return st;
  const gl = canvas.getContext('webgl', { alpha: true, premultipliedAlpha: false, antialias: false });
  if (!gl) { GLASS.warned = true; glassDead = true; document.documentElement.classList.add('glass-fallback'); return null; }
  const compile = (type, src) => {
    const s = gl.createShader(type);
    gl.shaderSource(s, src); gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) {
      if (!GLASS.warned) { GLASS.warned = true; console.warn('[glass] shader:', gl.getShaderInfoLog(s)); }
      glassDead = true; document.documentElement.classList.add('glass-fallback');
      return null;
    }
    return s;
  };
  const vs = compile(gl.VERTEX_SHADER, GLASS_VS), fs = compile(gl.FRAGMENT_SHADER, GLASS_FS);
  if (!vs || !fs) return null;
  const pro = gl.createProgram();
  gl.attachShader(pro, vs); gl.attachShader(pro, fs); gl.linkProgram(pro);
  if (!gl.getProgramParameter(pro, gl.LINK_STATUS)) {
    if (!GLASS.warned) { GLASS.warned = true; console.warn('[glass] link:', gl.getProgramInfoLog(pro)); }
    glassDead = true; document.documentElement.classList.add('glass-fallback');
    return null;
  }
  const buf = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, buf);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
  st = { gl, pro, buf, loc: {}, aPos: gl.getAttribLocation(pro, 'a_pos') };
  for (const n of ['u_tex', 'u_blur', 'u_size', 'u_origin', 'u_wall', 'u_texSize', 'u_shape', 'u_tint', 'u_opt', 'u_haze']) {
    st.loc[n] = gl.getUniformLocation(pro, n);
  }
  st.texSharp = gl.createTexture();
  st.texBlur = gl.createTexture();
  canvas.addEventListener('webglcontextlost', (e) => {
    e.preventDefault();
    glassDead = true;
    document.documentElement.classList.add('glass-fallback');
  });
  GLASS.gl.set(canvas, st);
  return st;
}

function glassUpload(gl, tex, source) {
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
}

const GLASS_TEX_MAX = 6;    // GLASS.tex 最多保留 6 个源（LRU），换主题/换图时由 pruneGlassTex 清旧项
const GLASS_MAX_SIDE = 2048; // 大图先缩到最长边 ≤2048 再 blur/上传，避免 12MP 原图吃几十 MB + 显存

/** 只保留当前壁纸/卡片图/默认壁纸还在用的源，其余 GLASS.tex 项释放（Image + blur canvas + dataURL key） */
function pruneGlassTex() {
  const keep = new Set();
  if (state.images.wallpaper) keep.add(state.images.wallpaper);
  if (state.images.cards) for (const c of state.images.cards) if (c) keep.add(c);
  if (state.defaultWall) keep.add(state.defaultWall);
  for (const k of [...GLASS.tex.keys()]) {
    if (!keep.has(k)) GLASS.tex.delete(k);
  }
}

/** 背景源 → { img, blur, w, h }。blur 用 canvas 2D filter 预模糊（对应 FlClash hazeBlur 15.6dp）。 */
function glassBundle(src) {
  if (GLASS.tex.has(src)) {
    const hit = GLASS.tex.get(src);
    GLASS.tex.delete(src); GLASS.tex.set(src, hit); // LRU：命中挪到最新
    return hit;
  }
  const p = (async () => {
    const img = await loadImage(src);
    const sw = img.naturalWidth || img.width, sh = img.naturalHeight || img.height;
    const k = Math.min(1, GLASS_MAX_SIDE / Math.max(sw, sh, 1));
    const w = Math.max(1, Math.round(sw * k)), h = Math.max(1, Math.round(sh * k));
    let sharp = img;
    if (k < 1) {
      const c = document.createElement('canvas');
      c.width = w; c.height = h;
      c.getContext('2d').drawImage(img, 0, 0, w, h);
      sharp = c;
    }
    const b = document.createElement('canvas');
    b.width = w; b.height = h;
    const g = b.getContext('2d');
    const rad = Math.max(6, Math.round(Math.min(w, h) * 0.024)); // ≈15.6/750*1000 口径
    g.filter = `blur(${rad}px)`;
    g.drawImage(sharp, 0, 0, w, h);
    g.filter = 'none';
    return { img: sharp, blur: b, w, h };
  })();
  // 加载/解码失败（比如图片被删）不把 rejected promise 永久留在缓存里
  p.catch(() => { if (GLASS.tex.get(src) === p) GLASS.tex.delete(src); });
  GLASS.tex.set(src, p);
  while (GLASS.tex.size > GLASS_TEX_MAX) {
    const oldest = GLASS.tex.keys().next().value;
    if (oldest === src) break;
    GLASS.tex.delete(oldest);
  }
  return p;
}

async function renderGlassCard(card, cardIndex) {
  if (state.glass !== 'liquid' || glassDead) return;
  let canvas = card.querySelector(':scope > .glass-canvas');
  if (!canvas) return;
  if (!card.offsetWidth || !card.offsetHeight) return;
  let rect = card.getBoundingClientRect();
  if (rect.bottom < -40 || rect.top > window.innerHeight + 40) return;

  const img = cardIndex >= 0 ? state.images.cards[cardIndex] : null;
  const src = img || state.images.wallpaper || state.defaultWall;
  if (!src) return;
  let bundle;
  try { bundle = await glassBundle(src); } catch (e) { return; }

  canvas = card.querySelector(':scope > .glass-canvas');
  if (!canvas || state.glass !== 'liquid' || glassDead || !card.isConnected) return;
  // await 期间可能切了 tab / 改了尺寸，必须重新量（0×0 会让 shader 除零）
  const w = canvas.clientWidth || card.offsetWidth, h = canvas.clientHeight || card.offsetHeight;
  if (!w || !h) return;
  rect = canvas.getBoundingClientRect();
  const dpr = Math.min(2, window.devicePixelRatio || 1);
  const cw = Math.round(w * dpr), ch = Math.round(h * dpr);
  if (canvas.width !== cw || canvas.height !== ch) { canvas.width = cw; canvas.height = ch; }
  const st = glassGL(canvas);
  if (!st) return;
  const gl = st.gl;
  if (st.src !== src) {
    glassUpload(gl, st.texSharp, bundle.img);
    glassUpload(gl, st.texBlur, bundle.blur);
    st.src = src;
  }

  // cover 映射（视口 for 壁纸；卡片 rect for 卡片自己的图片）
  let offX, offY, scale;
  if (img) {
    scale = Math.max(w / bundle.w, h / bundle.h);
    offX = rect.left + (w - bundle.w * scale) / 2;
    offY = rect.top + (h - bundle.h * scale) / 2;
  } else {
    const vw = window.innerWidth, vh = window.innerHeight;
    scale = Math.max(vw / bundle.w, vh / bundle.h);
    offX = (vw - bundle.w * scale) / 2;
    offY = (vh - bundle.h * scale) / 2;
  }
  const cs = getComputedStyle(card);
  const radius = parseFloat(cs.borderTopLeftRadius) || 26;
  const rs = getComputedStyle(document.documentElement);
  const surf = rs.getPropertyValue('--surface-rgb').split(',').map(v => parseFloat(v) / 255);
  const tintA = parseFloat(rs.getPropertyValue('--glass-tint-a')) || 0.42;

  gl.viewport(0, 0, cw, ch);
  gl.clearColor(0, 0, 0, 0);
  gl.clear(gl.COLOR_BUFFER_BIT);
  gl.useProgram(st.pro);
  gl.bindBuffer(gl.ARRAY_BUFFER, st.buf);
  gl.enableVertexAttribArray(st.aPos);
  gl.vertexAttribPointer(st.aPos, 2, gl.FLOAT, false, 0, 0);

  gl.activeTexture(gl.TEXTURE0); gl.bindTexture(gl.TEXTURE_2D, st.texSharp);
  gl.uniform1i(st.loc.u_tex, 0);
  gl.activeTexture(gl.TEXTURE1); gl.bindTexture(gl.TEXTURE_2D, st.texBlur);
  gl.uniform1i(st.loc.u_blur, 1);
  gl.uniform2f(st.loc.u_size, w, h);
  gl.uniform2f(st.loc.u_origin, rect.left, rect.top);
  gl.uniform3f(st.loc.u_wall, offX, offY, scale);
  gl.uniform2f(st.loc.u_texSize, bundle.w, bundle.h);
  // 圆角, bevel 22, refraction 70, dispersion 6.5（prism_ui: refraction 60 / bevel 20 / lens dispersion 6.5）
  gl.uniform4f(st.loc.u_shape, radius, 22, 70, 6.5);
  gl.uniform4f(st.loc.u_tint, surf[0] || 1, surf[1] || 1, surf[2] || 1, tintA);
  // saturation 2.05, brightness 1.03, rim 0.55, hairline 0.40
  gl.uniform4f(st.loc.u_opt, 2.05, 1.03, 0.55, 0.40);
  // FlClash regular 的 blur 只有 2.5dp，主体是清晰的；haze 只留一点
  gl.uniform1f(st.loc.u_haze, 0.10);
  gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
}

function applyGlassLayers() {
  $$('.card').forEach((card) => {
    let canvas = card.querySelector(':scope > .glass-canvas');
    if (state.glass === 'liquid') {
      if (!canvas) {
        canvas = document.createElement('canvas');
        canvas.className = 'glass-canvas';
        canvas.setAttribute('aria-hidden', 'true');
        card.prepend(canvas);
      }
      if (!card._glassObs && typeof ResizeObserver !== 'undefined') {
        card._glassObs = true;
        try { new ResizeObserver(() => scheduleGlass()).observe(card); } catch (e) { /* ignore */ }
      }
    }
  });
  scheduleGlass();
}

function renderGlassAll() {
  if (state.glass !== 'liquid') return;
  $$('.view.is-active .card').forEach((card) => {
    const idx = CARD_IDS.indexOf(card.id);
    renderGlassCard(card, idx);
  });
}

function scheduleGlass() {
  if (GLASS.raf) return;
  if (state.glass !== 'liquid' || glassDead) return; // 非液态档 / 已回退时别空转 rAF
  GLASS.raf = requestAnimationFrame(() => { GLASS.raf = 0; renderGlassAll(); });
}

// ---------------------------------------------------------------------------
// 动效：弹簧 / 分段指示器 / 错峰入场 / 指针高光
// ---------------------------------------------------------------------------
/** 把 M3 风格的 (stiffness, damping ratio) 变成 CSS `linear(...)` 缓动 —— 欠阻尼弹簧会有轻微过冲。 */
function springEasing(stiffness, damping, mass = 1) {
  const zeta = Math.max(0.05, Math.min(0.99, damping));
  const w0 = Math.sqrt(stiffness / mass);
  const wd = w0 * Math.sqrt(1 - zeta * zeta);
  const settle = 6 / (zeta * w0);
  const N = 60;
  const vals = [];
  for (let i = 0; i <= N; i++) {
    const t = (i / N) * settle;
    const e = Math.exp(-zeta * w0 * t);
    const x = 1 - e * (Math.cos(wd * t) + ((zeta * w0) / wd) * Math.sin(wd * t));
    vals.push(i === N ? 1 : Number(x.toFixed(4)));
  }
  return `linear(${vals.join(', ')})`;
}

function setupSpringVars() {
  const root = document.documentElement.style;
  // M3 Expressive: spatial default ζ0.8 / k380；snappy ζ0.6 / k800；bouncy ζ0.5 / k1500
  root.setProperty('--spring-soft', springEasing(380, 0.8));
  root.setProperty('--spring-snappy', springEasing(800, 0.6));
}

function initStagger() {
  $$('.view').forEach((v) => {
    Array.from(v.children).forEach((c, i) => {
      if (c.classList.contains('card')) c.style.setProperty('--i', i);
    });
  });
}

/** 给每个 `.segmented` 加一个会滑动的选中胶囊（真正的 indicator，不是换背景色）。 */
function setupSegmented(seg) {
  if (!seg) return;
  let ind = seg.querySelector(':scope > .seg-ind');
  if (!ind) {
    ind = document.createElement('div');
    ind.className = 'seg-ind';
    seg.prepend(ind);
  }
  const active = seg.querySelector('button.on');
  if (!active) return;
  const r = seg.getBoundingClientRect();
  const ar = active.getBoundingClientRect();
  if (!ar.width) return;
  ind.style.width = ar.width + 'px';
  ind.style.transform = `translateX(${Math.max(0, ar.left - r.left - 1)}px)`;
}
function updateSegmented() {
  requestAnimationFrame(() => $$('.segmented').forEach(setupSegmented));
}

// ---------------------------------------------------------------------------
// File list
// ---------------------------------------------------------------------------
function fmtCount(n) { return `${n} 首`; }

function renderFiles() {
  const list = $('#file-list');
  const batchRow = state.batch ? (() => {
    const k = document.createElement('div');
    k.className = 'file-row sel';
    k.setAttribute('role', 'option');
    k.setAttribute('aria-selected', 'true');
    k.innerHTML = `<span class="ms" aria-hidden="true">${ICONS.check}</span><span class="fname">${state.files.length ? `批量：处理文件夹内 ${fmtCount(state.files.length)}` : '批量：文件夹内没有可处理的音频'}</span>`;
    return k;
  })() : null;
  const pickedCount = state.multiPick instanceof Set ? state.multiPick.size : 0;
  const totalFiles = state.files.length;
  const pickBar = totalFiles > 0 ? (() => {
    const bar = document.createElement('div');
    bar.className = 'file-row file-pickbar';
    const allPicked = pickedCount >= totalFiles;
    bar.innerHTML = `<button class="btn soft pick-btn" id="btn-pick-all" ${allPicked ? 'disabled' : ''}>全选</button>` +
      `<button class="btn soft pick-btn" id="btn-pick-none" ${pickedCount === 0 ? 'disabled' : ''}>取消全选</button>` +
      `<span class="fpick-count">已勾选 ${pickedCount} / ${totalFiles} 首</span>`;
    bar.querySelector('#btn-pick-all').addEventListener('click', () => pickAll());
    bar.querySelector('#btn-pick-none').addEventListener('click', () => pickNone());
    return bar;
  })() : null;
  if (!state.files.length) {
    list.innerHTML = '';
    if (batchRow) list.appendChild(batchRow);
    if (pickBar) list.appendChild(pickBar);
    const empty = document.createElement('div');
    empty.className = 'file-empty';
    empty.innerHTML = `<span class="ms" aria-hidden="true">${ICONS.library_music}</span>${state.indir ? '文件夹内没有可处理的音频' : '还没有音频文件，选择或拖入一个文件夹'}`;
    list.appendChild(empty);
    updateRunButton();
    return;
  }
  list.innerHTML = '';
  if (batchRow) list.appendChild(batchRow);
  if (pickBar) list.appendChild(pickBar);
  const nameCount = new Map();
  for (const f of state.files) nameCount.set(f.name, (nameCount.get(f.name) || 0) + 1);
  state.files.forEach((f, i) => {
    const row = document.createElement('div');
    const sel = !state.batch && state.selected === i;
    const picked = state.multiPick instanceof Set && state.multiPick.has(f.path);
    row.className = 'file-row' + (sel ? ' sel' : '') + (picked ? ' picked' : '');
    row.dataset.idx = String(i);
    row.setAttribute('role', 'option');
    row.setAttribute('aria-selected', String(sel));
    row.title = f.path;
    row.style.setProperty('--ri', Math.min(i, 8)); // 封顶：第 100 行不再等 2.6s 才出现
    const ext = (f.name.split('.').pop() || 'AUDIO').toUpperCase();
    const dup = (nameCount.get(f.name) || 0) > 1;
    const meta = dup ? `<span class="fmeta">${escapeHtml(parentName(f.path))}</span>` : '';
    row.innerHTML = `<span class="fpick" role="checkbox" aria-checked="${picked}" title="勾选，加入批量处理"><span class="ms" aria-hidden="true">${picked ? ICONS.check : ''}</span></span>` +
      `<span class="ms" aria-hidden="true">${ICONS.library_music}</span><span class="fname">${escapeHtml(f.name)}</span>${meta}<span class="ftag">${escapeHtml(ext)}</span>` +
      `<span class="fcheck"><span class="ms" aria-hidden="true">${ICONS.check}</span></span>` +
      `<span class="fdel" role="button" title="从列表移除（不删除硬盘文件）"><span class="ms" aria-hidden="true">close</span></span>`;
    row.addEventListener('click', (e) => {
      if (e.target.closest('.fdel')) { removeFromList(i); return; }
      if (e.target.closest('.fpick')) { togglePick(i); return; }
      if (e.ctrlKey || e.metaKey) { togglePick(i); return; }
      if (e.shiftKey) { rangePick(i); return; }
      selectFileRow(i);
    });
    row.tabIndex = 0;
    row.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') { e.preventDefault(); selectFileRow(i); return; }
      if (e.key === ' ') { e.preventDefault(); togglePick(i); return; }
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        const j = i + (e.key === 'ArrowDown' ? 1 : -1);
        if (j < 0 || j >= state.files.length) return;
        selectFileRow(j);
        const next = $(`#file-list .file-row[data-idx="${j}"]`);
        if (next) next.focus();
      }
    });
    list.appendChild(row);
  });
  updateRunButton();
}

/** 勾选/取消勾选一首（多选处理用；勾选自动退出「整个文件夹」批量模式） */
function togglePick(i) {
  if (state.running) { toast('正在运行，完成后再改勾选'); return; }
  const f = state.files[i];
  if (!f) return;
  if (!(state.multiPick instanceof Set)) state.multiPick = new Set();
  if (state.multiPick.has(f.path)) state.multiPick.delete(f.path);
  else {
    state.multiPick.add(f.path);
    state._pickAnchor = i;
    if (state.batch) { state.batch = false; renderSettingsControls(); }
  }
  renderFiles();
}

/** 全选当前列表（勾选全部文件；自动退出「整个文件夹」批量模式） */
function pickAll() {
  if (state.running) { toast('正在运行，完成后再改勾选'); return; }
  if (!state.files.length) return;
  if (!(state.multiPick instanceof Set)) state.multiPick = new Set();
  for (const f of state.files) state.multiPick.add(f.path);
  if (state.batch) { state.batch = false; renderSettingsControls(); }
  renderFiles();
  toast(`已全选 ${state.files.length} 首`);
}

/** 取消全选：清空所有勾选 */
function pickNone() {
  if (state.running) { toast('正在运行，完成后再改勾选'); return; }
  if (state.multiPick instanceof Set) state.multiPick.clear();
  renderFiles();
}

/** Shift+点击：从上次勾选行到当前行整段加入已勾选集合 */
function rangePick(i) {
  if (state.running) { toast('正在运行，完成后再改勾选'); return; }
  if (!(state.multiPick instanceof Set)) state.multiPick = new Set();
  let a = state._pickAnchor;
  if (a == null || a < 0 || a >= state.files.length) a = state.selected != null ? state.selected : i;
  const lo = Math.min(a, i), hi = Math.max(a, i);
  for (let k = lo; k <= hi; k++) state.multiPick.add(state.files[k].path);
  if (state.batch) { state.batch = false; renderSettingsControls(); }
  renderFiles();
}

/** 从列表移除一首（持久化进 hiddenFiles，不删除硬盘文件） */
function removeFromList(i) {
  if (state.running) { toast('正在运行，完成后才能移除'); return; }
  const f = state.files[i];
  if (!f) return;
  if (!Array.isArray(state.hiddenFiles)) state.hiddenFiles = [];
  if (!state.hiddenFiles.includes(f.path)) state.hiddenFiles.push(f.path);
  if (Array.isArray(state.manualFiles)) state.manualFiles = state.manualFiles.filter(p => p !== f.path);
  if (state.multiPick instanceof Set) state.multiPick.delete(f.path);
  state.files = state.files.filter(x => x.path !== f.path);
  if (state.selected != null && state.selected >= state.files.length) state.selected = state.files.length ? state.files.length - 1 : null;
  state.selectedPath = state.selected != null ? state.files[state.selected].path : '';
  renderFiles();
  try { save(); } catch (e) { /* ignore */ }
  toast(`已从列表移除：${f.name}（不删除硬盘文件）`);
}

/** 只切换选中态的 class/aria，不重建整表（不重放行入场动画） */
function syncFileSelection() {
  $$('#file-list .file-row[data-idx]').forEach((r) => {
    const on = !state.batch && Number(r.dataset.idx) === state.selected;
    r.classList.toggle('sel', on);
    r.setAttribute('aria-selected', String(on));
  });
  updateRunButton();
}

function selectFileRow(i) {
  if (state.running) { toast('正在运行，完成后再切换文件'); return; }
  const f = state.files[i];
  if (!f) return;
  const wasBatch = state.batch;
  state.selected = i;
  state.selectedPath = f.path;
  if (wasBatch) {
    state.batch = false;
    renderSettingsControls();
    renderFiles();
    toast('已退出批量，只处理这一首');
  } else {
    syncFileSelection();
  }
  save();
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

let _refreshSeq = 0;
function pickSelectedIndex(files, preferPath) {
  if (!files.length) return null;
  let idx = preferPath ? files.findIndex(f => normPath(f.path) === normPath(preferPath)) : -1;
  if (idx < 0 && state.selected != null && state.selected < files.length) idx = state.selected;
  return idx >= 0 ? idx : 0;
}

/** 刷新文件列表；返回 false 表示读取失败（调用方可回滚路径） */
async function refreshFiles(silent = true) {
  const seq = ++_refreshSeq;
  const prefer = state.selectedPath || (state.files[state.selected] && state.files[state.selected].path) || '';
  if (api) {
    let scanned;
    try {
      const res = await api.listAudio(state.indir || await api.home());
      if (seq !== _refreshSeq) return true; // 过期结果：后面又发起了新刷新，丢掉旧的
      if (res && res.ok === false) throw new Error(res.error || '无法读取文件夹');
      const list = Array.isArray(res) ? res : (res && Array.isArray(res.files) ? res.files : []);
      scanned = list.map(p => ({ path: p, name: baseName(p) }));
    } catch (e) {
      if (seq !== _refreshSeq) return true;
      if (!silent) toast('读取文件夹失败：' + (e && e.message ? e.message : e), 4000);
      return false; // 保留旧列表与旧 indir，不把读取失败扫成“0 首”
    }
    // 手动 +文件 加入的曲目持久保存；非批量模式 = 目录扫描 + 手动（去重）。批量模式只按文件夹。
    const manual = Array.isArray(state.manualFiles) ? state.manualFiles : [];
    const merged = scanned.slice();
    if (!state.batch) {
      const seen = new Set(merged.map(f => normPath(f.path)));
      for (const p of manual) {
        const key = normPath(p);
        if (!seen.has(key)) { seen.add(key); merged.push({ path: p, name: baseName(p) }); }
      }
    }
    const hidden = new Set((Array.isArray(state.hiddenFiles) ? state.hiddenFiles : []).map(normPath));
    state.files = merged.filter(f => !hidden.has(normPath(f.path)));
    if (state.multiPick instanceof Set) {
      const alive = new Set(state.files.map(f => f.path));
      for (const p of [...state.multiPick]) if (!alive.has(p)) state.multiPick.delete(p);
    }
    state.selected = pickSelectedIndex(state.files, prefer);
    state.selectedPath = state.selected != null ? state.files[state.selected].path : '';
    renderFiles();
    if (!silent) {
      if (!state.files.length) toast('文件夹内没有可处理的音频');
      else if (state.batch) toast(`文件夹内 ${state.files.length} 首（批量）`);
      else toast(`找到 ${state.files.length} 首`);
    }
    return true;
  } else {
    if (seq !== _refreshSeq) return true;
    state.files = SAMPLE_FILES.slice();
    state.selected = 0;
    state.selectedPath = state.files[0]?.path || '';
    renderFiles();
    return true;
  }
}

// ---------------------------------------------------------------------------
// Run button / progress
// ---------------------------------------------------------------------------
function canStart() {
  if (state.running) return true;
  if (state._ipcBroken) return false;
  if (state.multiPick instanceof Set && state.multiPick.size > 0) return true;
  if (state.batch) return !!state.indir && state.files.length > 0;
  if (!state.files.length) return false;
  return state.selected != null && state.selected < state.files.length;
}

function setStatus(text, kind = '') {
  $('#status-text').textContent = text;
  $('#status-line').className = 'status-line ' + kind;
}

function updateRunButton() {
  const btn = $('#btn-run');
  const ok = canStart();
  if (state.running) {
    btn.disabled = !!state._cancelling;
    btn.classList.add('running');
    btn.innerHTML = `<span class="ms" aria-hidden="true">${ICONS.stop}</span><span id="run-label">${state._cancelling ? '正在取消…' : '停止（取消当前任务）'}</span>`;
    return;
  }
  btn.disabled = !ok;
  btn.classList.remove('running');
  const nPick = state.multiPick instanceof Set ? state.multiPick.size : 0;
  btn.innerHTML = `<span class="ms" aria-hidden="true">${ICONS.play_arrow}</span><span id="run-label">${nPick ? `开始重混（已勾选 ${nPick} 首）→ 5.1` : '开始重混 → 5.1'}</span>`;
  const sel = state.batch ? null : state.files[state.selected];
  const modeName = state.mode === 'fast' ? '快速 STFT' : '自动分离 Demucs';
  if (state._ipcBroken) setStatus('窗口接口未就绪（window.upmix 缺失），无法运行。', 'err');
  else if (state.batch && !state.indir) setStatus('批量模式：先选择一个音乐文件夹。', '');
  else if (!state.files.length) setStatus(state.indir ? '文件夹内没有可处理的音频。' : '选择一首歌，然后开始。', '');
  else if (state.batch) setStatus(`文件夹内 ${state.files.length} 首（批量）· ${modeName}`, '');
  else if (nPick > 0) setStatus(`已勾选 ${nPick} 首（按列表顺序逐首处理）· ${modeName}`, '');
  else if (sel) setStatus(`已选：${sel.name} · ${modeName}`, '');
  else setStatus('选择一首歌，然后开始。', '');
}

function collectOptions() {
  const picks = state.multiPick instanceof Set
    ? state.files.filter(f => state.multiPick.has(f.path)).map(f => f.path)
    : [];
  const multi = !state.batch && picks.length > 0;
  const input = (state.batch || multi) ? null : state.files[state.selected]?.path;
  return {
    input,
    inputs: multi ? picks : undefined,
    batch: state.batch ? (state.indir || '') : null,
    outdir: state.outdir || '',
    mode: state.mode,
    format: state.format,
    keepStems: state.keepStems,
    fast: { ...state.fast },
    auto: { ...state.auto },
    quiet: false,
    progress: true,
  };
}

/** 清掉进度条所有残留状态：隐藏、去 indeterminate、fill 宽度归零 */
function resetProgress() {
  const prog = $('#progress');
  if (!prog) return;
  prog.hidden = true;
  prog.classList.remove('indeterminate');
  const fill = prog.querySelector('#progress-fill');
  if (fill) fill.style.width = '0%';
}

function startProgress() {
  if (state._hideTimer) { clearTimeout(state._hideTimer); state._hideTimer = null; }
  resetProgress();
  const prog = $('#progress');
  prog.hidden = false;
  prog.classList.add('indeterminate');
}

async function startRun() {
  if (state.running) {
    // 双击防抖：刚启动的几百毫秒内第二次点击不能当“取消”把任务杀掉
    if (Date.now() - (state._startedAt || 0) < 600) return;
    if (state._cancelling) return;
    if (api) {
      try {
        const r = await api.cancelUpmix();
        if (!r || !r.ok) { toast('当前没有可取消的任务'); return; }
        state._cancelling = true;
        setStatus('正在取消…', 'run');
        updateRunButton();
      } catch (e) { toast('取消失败：' + (e.message || e)); }
    } else {
      simulateStop();
    }
    return;
  }
  if (!canStart()) return;
  state.running = true;
  state._cancelling = false;
  state._startedAt = Date.now();
  state._runId = (state._runId || 0) + 1;
  const runId = state._runId;
  state._lastOut = null;
  state._lastLine = null;
  state._batch = null;
  startProgress();
  updateRunButton();
  setStatus('准备中…', 'run');
  if (!api) { simulateRun(); return; }
  try {
    const res = await api.runUpmix(collectOptions());
    if (runId !== state._runId) return;
    if (res && res.error) {
      state.running = false;
      state._cancelling = false;
      resetProgress();
      updateRunButton();
      setStatus('失败：' + res.error, 'err');
    }
  } catch (e) {
    if (runId !== state._runId) return;
    state.running = false;
    state._cancelling = false;
    resetProgress();
    updateRunButton();
    setStatus('失败：' + (e.message || e), 'err');
  }
}

let simTimers = [];
function simulateRun() {
  simTimers.forEach(clearTimeout); simTimers = [];
  const lines = [
    ['读取音频 夏の終わり.flac …', 200],
    ['重混中 … 64%', 900],
    ['写入元数据与歌词 …', 1700],
    ['完成：/home/ye/Music/夏の終わり_5.1.flac', 2400],
  ];
  lines.forEach(([text, t]) => simTimers.push(setTimeout(() => {
    if (!state.running) return;
    if (text.startsWith('完成')) {
      state.running = false;
      const prog = $('#progress');
      prog.classList.remove('indeterminate');
      const fill = prog.querySelector('#progress-fill');
      if (fill) fill.style.width = '100%';
      updateRunButton();
      setStatus(text, 'ok');
      if (state._hideTimer) clearTimeout(state._hideTimer);
      state._hideTimer = setTimeout(() => { if (state.running) return; resetProgress(); }, 1400);
    } else {
      setStatus(text, 'run');
    }
  }, t)));
}
function simulateStop() {
  simTimers.forEach(clearTimeout); simTimers = [];
  if (state._hideTimer) { clearTimeout(state._hideTimer); state._hideTimer = null; }
  state.running = false;
  state._cancelling = false;
  resetProgress();
  updateRunButton();
  setStatus('已取消。', '');
}

let _runEventsBound = false;
function bindRunEvents() {
  if (!api || _runEventsBound) return;
  if (typeof api.onUpmixEvent !== 'function') {
    state._ipcBroken = true;
    updateRunButton();
    setStatus('窗口接口不完整（preload 版本不匹配），无法运行。', 'err');
    return;
  }
  _runEventsBound = true;
  api.onUpmixEvent((ev) => {
    if (!ev) return;
    if (ev.type === 'started') {
      if (state.running && !state._cancelling) setStatus('运行中…', 'run');
    } else if (ev.type === 'line') {
      const t = String(ev.text || '').trim();
      const outM = t.match(/^\s*->\s+(.+?)\s+\(\d+ ch,\s*\d+ Hz,\s*\d+-bit\)/);
      if (outM) state._lastOut = outM[1];
      const bm = t.match(/^batch done:\s*(\d+)\s+ok,\s*(\d+)\s+failed/);
      if (bm) state._batch = { ok: Number(bm[1]), failed: Number(bm[2]) };
      if (t && !t.startsWith('@@upmix ')) state._lastLine = t;
      if (t.startsWith('@@upmix ')) {
        // 结构化进度：{"stage":"重混中","progress":0.42}
        try {
          const p = JSON.parse(t.slice(8));
          const prog = $('#progress');
          if (typeof p.progress === 'number') {
            prog.classList.remove('indeterminate');
            const fill = prog.querySelector('#progress-fill');
            if (fill) fill.style.width = Math.round(Math.max(0, Math.min(1, p.progress)) * 100) + '%';
          } else {
            prog.classList.add('indeterminate');
          }
          if (p.stage && !state._cancelling) setStatus(String(p.stage), 'run');
        } catch (e) { /* malformed line: ignore */ }
      } else if (t) {
        setStatus(t.length > 120 ? t.slice(0, 120) + '…' : t, 'run');
      }
    } else if (ev.type === 'done') {
      if (!state.running) return; // 已收尾/失败/取消：忽略迟到或重复的 done，别覆盖真实错误
      state.running = false;
      state._cancelling = false;
      if (state._hideTimer) { clearTimeout(state._hideTimer); state._hideTimer = null; }
      const prog = $('#progress');
      const fill = prog.querySelector('#progress-fill');
      prog.classList.remove('indeterminate');
      updateRunButton();
      if (ev.cancelled) {
        state._lastOut = null;
        state._batch = null;
        resetProgress();
        setStatus('已取消。', '');
      } else if (ev.code === 0) {
        if (fill) fill.style.width = '100%';
        const out = state._lastOut;
        const batch = state._batch;
        state._lastOut = null;
        state._batch = null;
        if (batch && batch.failed > 0) {
          setStatus(`完成：${batch.ok} 成功，${batch.failed} 失败 · 详细日志见设置 → 诊断日志`, batch.ok ? 'run' : 'err');
        } else {
          setStatus(out ? `完成：${out}` : (ev.message || '完成。'), 'ok');
        }
        state._hideTimer = setTimeout(() => { if (state.running) return; resetProgress(); }, 1500);
      } else {
        resetProgress(); // 失败也清 indeterminate 和 fill 宽度，避免下次沿用上次的宽度
        const msg = ev.message || state._lastLine || `upmix-core 退出码 ${ev.code}`;
        setStatus('失败：' + msg + ' · 详细日志见设置 → 诊断日志', 'err');
      }
    } else if (ev.type === 'error') {
      if (!state.running) return;
      state.running = false;
      state._cancelling = false;
      if (state._hideTimer) { clearTimeout(state._hideTimer); state._hideTimer = null; }
      resetProgress();
      updateRunButton();
      setStatus('失败：' + (ev.message || state._lastLine || '未知错误') + ' · 详细日志见设置 → 诊断日志', 'err');
    }
  });
}

// ---------------------------------------------------------------------------
// Params / controls wiring
// ---------------------------------------------------------------------------
function setMode(mode) {
  if (state.running) { toast('正在运行，完成后再切换模式'); return; }
  state.mode = mode;
  $$('#seg-mode button').forEach(b => {
    const on = b.dataset.mode === mode;
    b.classList.toggle('on', on);
    b.setAttribute('aria-selected', String(on));
  });
  $('#params-fast').hidden = mode !== 'fast';
  $('#params-auto').hidden = mode !== 'auto';
  $('#mode-hint').textContent = mode === 'fast'
    ? '秒级完成 · 相位/相关性估计，人声居中、环绕包围感'
    : '分离出 vocals / drums / bass / other 四轨再路由，质量更好；需要 models/ 目录（发行包自带）';
  $('#param-hint').textContent = mode === 'fast'
    ? '快速模式：STFT 窗口越大越平滑（延迟也越高）；负 dB 为衰减。'
    : '自动模式：路由在分离之后生效；内置引擎默认不缓存 stems（勾选保留 stems 或给 --stem-cache 才写盘）。';
  updateRunButton();
  save();
  updateSegmented();
}

const winLabelMap = { 'p-lfe-gain': 'v-lfe-gain', 'p-sur-gain': 'v-sur-gain', 'p-sur-delay': 'v-sur-delay', 'p-vocal': 'v-vocal',
  'a-vocal-center': 'va-vocal-center', 'a-vocal-width': 'va-vocal-width', 'a-drum-center': 'va-drum-center',
  'a-other-surround': 'va-other-surround', 'a-lfe-gain': 'va-lfe-gain', 'a-lfe-hz': 'va-lfe-hz' };

function bindRange2(id, get, set, fmt) {
  const input = $(`#${id}`);
  if (!input) return;
  const label = document.getElementById(winLabelMap[id]);
  const sync = () => {
    const v = Number(input.value);
    const min = Number(input.min), max = Number(input.max);
    input.style.setProperty('--fill', `${((v - min) / (max - min)) * 100}%`);
    if (label) label.textContent = fmt(v);
  };
  if (!input._upmixBound) {
    input._upmixBound = true;
    input.addEventListener('input', () => { set(Number(input.value)); sync(); save(); });
  }
  input.value = get();
  sync();
}

function bindSwitches() {
  // generic click handler for [role=switch] with id-based toggles
  const toggles = {
    'sw-batch': {
      get: () => state.batch,
      set: v => {
        if (v && !state.indir) { toast('先选择音乐文件夹，再打开批量'); return; }
        state.batch = v;
        if (v && state.multiPick instanceof Set) state.multiPick.clear();
        // 批量 = 整个文件夹：打开时重扫目录（手动 +文件 加入的散文件不参与批量）
        refreshFiles(true);
        renderFiles();
      },
    },
    'sw-keep-stems': { get: () => state.keepStems, set: v => { state.keepStems = v; } },
    'sw-monet': { get: () => state.monet, set: v => { state.monet = v; applyTheme(); renderSettingsControls(); } },
    'sw-reduce': { get: () => state.reduceMotion, set: v => { state.reduceMotion = v; applyTheme(); } },
  };
  Object.entries(toggles).forEach(([id, t]) => {
    const el = document.getElementById(id);
    if (!el) return;
    const sync = () => {
      el.classList.toggle('on', !!t.get());
      el.setAttribute('aria-checked', String(!!t.get()));
    };
    sync();
    el._sync = sync;
    el.addEventListener('click', () => {
      if (state.running && (id === 'sw-batch' || id === 'sw-keep-stems')) { toast('正在运行，完成后再改'); return; }
      t.set(!t.get()); sync(); save();
    });
    el.addEventListener('keydown', (e) => { if (e.key === ' ' || e.key === 'Enter') { e.preventDefault(); el.click(); } });
  });
}

// ---------------------------------------------------------------------------
// Settings UI rendering
// ---------------------------------------------------------------------------
function rememberThemeFamily() {
  if (DARK_THEMES.has(state.theme)) state.lastDark = state.theme;
  else state.lastLight = state.theme;
}

function renderThemeGrid() {
  const grid = $('#theme-grid');
  grid.innerHTML = '';
  THEMES.forEach(t => {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'theme-tile' + (state.theme === t.id ? ' on' : '');
    b.setAttribute('aria-pressed', String(state.theme === t.id));
    b.innerHTML = `<div class="sw" style="background:linear-gradient(135deg, ${t.sw[0]} 0%, ${t.sw[1]} 55%, ${t.sw[2]} 100%)"></div><div class="nm">${t.name}</div>`;
    b.addEventListener('click', () => {
      state.theme = t.id;
      rememberThemeFamily();
      applyTheme();
      renderThemeGrid();
      save();
    });
    grid.appendChild(b);
  });
}

function renderOutdirLabel() {
  const b = $('#btn-outdir');
  if (!b) return;
  const fmt = String(state.format || 'flac').toUpperCase();
  b.textContent = state.outdir ? `输出：${baseName(state.outdir) || state.outdir} · ${fmt}` : `输出：源文件旁 · ${fmt}`;
  b.title = (state.outdir || '与源文件同目录') + ` · 输出格式 ${fmt}`;
}

function renderSettingsControls() {
  // glass / mode 分段：class + aria-selected
  $$('#seg-glass button').forEach(b => {
    const on = b.dataset.glass === state.glass;
    b.classList.toggle('on', on);
    b.setAttribute('aria-selected', String(on));
  });
  $$('#seg-mode button').forEach(b => {
    const on = b.dataset.mode === state.mode;
    b.classList.toggle('on', on);
    b.setAttribute('aria-selected', String(on));
  });
  // monet sources：Monet 关闭时禁用并给出原因
  const monetOff = !state.monet;
  $$('#monet-sources button').forEach(b => {
    const on = b.dataset.src === 'wallpaper' ? state.monetWallpaper : state.monetCards;
    b.classList.toggle('on', on);
    b.setAttribute('aria-pressed', String(!!on));
    b.disabled = monetOff;
    b.title = monetOff ? '先开启「莫奈取色」' : '';
  });
  const ms = $('#monet-sources'); if (ms) ms.setAttribute('aria-disabled', String(monetOff));
  // switches：class + aria-checked
  const switchState = { 'sw-monet': state.monet, 'sw-reduce': state.reduceMotion, 'sw-batch': state.batch, 'sw-keep-stems': state.keepStems };
  for (const [id, on] of Object.entries(switchState)) {
    const el = document.getElementById(id);
    if (el) { el.classList.toggle('on', !!on); el.setAttribute('aria-checked', String(!!on)); }
  }
  // speed
  $$('#seg-speed button').forEach(b => {
    const on = Number(b.dataset.speed) === state.speed;
    b.classList.toggle('on', on);
    b.setAttribute('aria-pressed', String(on));
  });
  // format
  $$('#seg-format button').forEach(b => {
    const on = b.dataset.fmt === state.format;
    b.classList.toggle('on', on);
    b.setAttribute('aria-pressed', String(on));
  });
  // alpha（无玻璃档卡片是实色，透明度不生效 → 禁用并说明）
  const rng = $('#rng-alpha');
  if (rng) {
    const disabled = state.glass === 'none';
    rng.value = state.cardAlpha;
    rng.style.setProperty('--fill', `${((state.cardAlpha - 40) / 60) * 100}%`);
    rng.disabled = disabled;
    rng.title = disabled ? '无玻璃档卡片为不透明实色，透明度不生效'
      : (state.glass === 'liquid' ? '影响液态玻璃表面着色与底栏透明度' : '影响磨砂卡片与底栏透明度');
    $('#val-alpha').textContent = `${state.cardAlpha}%`;
  }
  // fields
  const indir = $('#indir'); if (indir && document.activeElement !== indir) indir.value = state.indir;
  const outdir = $('#outdir'); if (outdir && document.activeElement !== outdir) outdir.value = state.outdir;
  renderOutdirLabel();
  // win chips
  $$('#chips-win button').forEach(b => {
    const on = Number(b.dataset.win) === state.fast.win;
    b.classList.toggle('on', on);
    b.setAttribute('aria-pressed', String(on));
  });
  updateSegmented();
}

function bindSettings() {
  $$('#seg-glass button').forEach(b => b.addEventListener('click', () => {
    state.glass = b.dataset.glass;
    applyTheme(); applyCardImages(); renderSettingsControls(); save();
  }));
  $$('#monet-sources button').forEach(b => b.addEventListener('click', () => {
    if (!state.monet) { toast('先开启「莫奈取色」，再选择取色来源'); return; }
    if (b.dataset.src === 'wallpaper') state.monetWallpaper = !state.monetWallpaper;
    else state.monetCards = !state.monetCards;
    applyTheme(); renderSettingsControls(); save();
  }));
  const alpha = $('#rng-alpha');
  alpha.addEventListener('input', () => {
    state.cardAlpha = Number(alpha.value);
    alpha.style.setProperty('--fill', `${((state.cardAlpha - 40) / 60) * 100}%`);
    $('#val-alpha').textContent = `${state.cardAlpha}%`;
    applyTransparency();
    scheduleGlass();
  });
  alpha.addEventListener('change', save);
  $$('#seg-speed button').forEach(b => b.addEventListener('click', () => {
    state.speed = Number(b.dataset.speed);
    applyTheme(); renderSettingsControls(); save();
  }));
  $$('#seg-format button').forEach(b => b.addEventListener('click', () => {
    state.format = b.dataset.fmt;
    renderSettingsControls(); save();
  }));
  // quick theme toggle
  $('#btn-quick-theme').addEventListener('click', () => {
    state.theme = DARK_THEMES.has(state.theme) ? (state.lastLight || 'plain') : (state.lastDark || 'ink');
    rememberThemeFamily();
    applyTheme(); renderThemeGrid(); renderSettingsControls(); save();
  });
  // fields
  $('#indir').addEventListener('change', async (e) => {
    if (state.running) { toast('正在运行，完成后再改文件夹'); e.target.value = state.indir; return; }
    const prev = state.indir;
    const next = e.target.value.trim();
    state.indir = next;
    // 清空音源文件夹时同时关闭批量，避免 batch=true 配空 indir 被重启回填成 home 后批量指向 home
    if (!next && state.batch) { state.batch = false; renderSettingsControls(); }
    renderSettingsControls();
    const ok = await refreshFiles(false);
    if (!ok && state.indir === next) {
      state.indir = prev;
      renderSettingsControls();
      const f = $('#indir'); if (f) f.value = prev;
      toast('路径无效，已保留原文件夹');
    }
    save();
  });
  $('#indir').addEventListener('keydown', (e) => { if (e.key === 'Enter') e.target.blur(); });
  $('#outdir').addEventListener('change', (e) => { state.outdir = e.target.value.trim(); renderOutdirLabel(); save(); });
  $('#btn-pick-folder').addEventListener('click', pickFolder);
  $('#btn-pick-files').addEventListener('click', pickFiles);
  $('#btn-pick-outdir').addEventListener('click', pickOutFolder);
  $('#btn-rescan').addEventListener('click', () => {
    if (state.running) { toast('正在运行，完成后再扫描'); return; }
    refreshFiles(false);
  });
  $('#btn-outdir').addEventListener('click', pickOutFolder);
  // win size chips
  $$('#chips-win button').forEach(b => b.addEventListener('click', () => { state.fast.win = Number(b.dataset.win); renderSettingsControls(); save(); }));
  // mode
  $$('#seg-mode button').forEach(b => b.addEventListener('click', () => setMode(b.dataset.mode)));
  // reset params
  $('#btn-reset-params').addEventListener('click', () => {
    state.fast = { ...DEFAULTS.fast };
    state.auto = { ...DEFAULTS.auto };
    syncAllParams();
    renderSettingsControls();
    save();
    toast('参数已恢复默认');
  });
  // run
  $('#btn-run').addEventListener('click', startRun);
  // 诊断日志
  const openLogs = $('#btn-open-logs');
  if (openLogs) openLogs.addEventListener('click', async () => {
    if (!api) { toast('预览模式没有日志'); return; }
    try {
      const r = await api.openLogs();
      toast(r && r.ok ? '已打开日志目录' : ('打开失败：' + (r && r.error || '')));
    } catch (e) { toast('打开失败：' + (e.message || e)); }
  });
  if (api && api.logPath) {
    api.logPath().then((p) => { const el = $('#log-path'); if (el && p) el.value = p; }).catch(() => {});
  }
  async function checkUpdate(manual) {
    const hint = $('#update-hint');
    const rel = $('#btn-open-release');
    if (!api || !api.checkUpdate) { if (hint) hint.textContent = '当前为预览模式，无法检查更新。'; return; }
    if (hint) hint.textContent = '正在检查更新…';
    let r = null;
    try { r = await api.checkUpdate(); } catch (e) { r = { ok: false, error: (e && e.message) || String(e) }; }
    if (!r || r.ok === false) {
      if (hint) hint.textContent = `当前版本 ${(r && r.current) || ''} · 检查失败：${(r && r.error) || '网络错误'}`;
      if (manual) toast('检查更新失败：' + ((r && r.error) || '网络错误'), 4000);
      return;
    }
    if (r.hasUpdate) {
      if (hint) hint.textContent = `发现新版本 v${r.latest}（当前 v${r.current}）`;
      if (rel) { rel.hidden = false; rel.onclick = () => api.openExternal(r.url); }
      if (manual) toast(`发现新版本 v${r.latest}`, 4000);
    } else {
      if (hint) hint.textContent = `已是最新版本 v${r.current}`;
      if (rel) rel.hidden = true;
      if (manual) toast(`已是最新版本 v${r.current}`);
    }
  }
  const btnUpdate = $('#btn-check-update');
  if (btnUpdate) btnUpdate.addEventListener('click', () => checkUpdate(true));
  setTimeout(() => { try { checkUpdate(false); } catch (e) { /* ignore */ } }, 2500);
  // settings image buttons
  $$('[data-pick]').forEach(b => b.addEventListener('click', () => chooseImage(b.dataset.pick)));
  $$('[data-clear]').forEach(b => b.addEventListener('click', () => clearImage(b.dataset.clear)));
  // dock
  $$('.dock-item').forEach(b => b.addEventListener('click', () => switchTab(b.dataset.tab)));
}

function syncAllParams() {
  bindRange2('p-lfe-gain', () => state.fast.lfeGain, v => state.fast.lfeGain = v, v => `${v} dB`);
  bindRange2('p-sur-gain', () => state.fast.surGain, v => state.fast.surGain = v, v => `${v} dB`);
  bindRange2('p-sur-delay', () => state.fast.surDelay, v => state.fast.surDelay = v, v => `${v} ms`);
  bindRange2('p-vocal', () => state.fast.vocal, v => state.fast.vocal = v, v => `${v} dB`);
  bindRange2('a-vocal-center', () => state.auto.vocalCenter, v => state.auto.vocalCenter = v, v => v.toFixed(2));
  bindRange2('a-vocal-width', () => state.auto.vocalWidth, v => state.auto.vocalWidth = v, v => v.toFixed(2));
  bindRange2('a-drum-center', () => state.auto.drumCenter, v => state.auto.drumCenter = v, v => v.toFixed(2));
  bindRange2('a-other-surround', () => state.auto.otherSurround, v => state.auto.otherSurround = v, v => v.toFixed(2));
  bindRange2('a-lfe-gain', () => state.auto.lfeGain, v => state.auto.lfeGain = v, v => `${v} dB`);
  bindRange2('a-lfe-hz', () => state.auto.lfeHz, v => state.auto.lfeHz = v, v => `${v} Hz`);
}

// ---------------------------------------------------------------------------
// Picking files/folders/images
// ---------------------------------------------------------------------------
async function pickFolder() {
  if (state.running) { toast('正在运行，完成后再换文件夹'); return; }
  if (!api) {
    const dir = prompt('文件夹路径（预览模式仅改文字）', state.indir || '/home/ye/Music');
    if (dir) { state.indir = dir.trim(); renderSettingsControls(); refreshFiles(); save(); }
    return;
  }
  const p = await api.pickFolder();
  if (!p) return;
  const prev = state.indir;
  state.indir = p;
  renderSettingsControls();
  const ok = await refreshFiles(false);
  if (!ok) {
    state.indir = prev;
    renderSettingsControls();
    toast('这个文件夹不可读，已保留原文件夹');
    return;
  }
  save();
}

async function pickFiles() {
  if (state.running) { toast('正在运行，完成后再添加文件'); return; }
  if (!api) { toast('预览模式无法选择文件'); return; }
  try {
    const raw = await api.pickFiles();
    const list = Array.isArray(raw) ? raw : [];
    const paths = list.filter(isAudioPath);
    const ignored = list.length - paths.length;
    if (!paths.length) { toast(ignored ? `已忽略 ${ignored} 个非音频文件` : '没有选择文件'); return; }
    const wasBatch = state.batch;
    let added = 0;
    const manual = Array.isArray(state.manualFiles) ? state.manualFiles : (state.manualFiles = []);
    const known = new Set([...state.files.map(f => normPath(f.path)), ...manual.map(normPath)]);
    for (const p of paths) {
      const key = normPath(p);
      if (known.has(key)) continue;
      known.add(key);
      if (Array.isArray(state.hiddenFiles)) state.hiddenFiles = state.hiddenFiles.filter(x => normPath(x) !== key);
      state.files.push({ path: p, name: baseName(p) });
      manual.push(p);
      state.selectedPath = p;
      added++;
    }
    const idx = state.files.findIndex(f => normPath(f.path) === normPath(state.selectedPath));
    if (idx >= 0) state.selected = idx;
    else if (state.selected == null && state.files.length) state.selected = 0;
    // 批量按整个文件夹处理；手动加的文件属于单曲选择模式
    if (state.batch) { state.batch = false; renderSettingsControls(); }
    renderFiles();
    save();
    const notes = [added ? `已加入 ${added} 首` : '这些文件已经在列表里'];
    if (ignored) notes.push(`已忽略 ${ignored} 个非音频文件`);
    if (wasBatch) notes.push('已退出批量');
    toast(notes.join('，'));
  } catch (e) {
    toast('选择失败：' + (e.message || e));
  }
}

async function pickOutFolder() {
  if (state.running) { toast('正在运行，完成后再改输出目录'); return; }
  if (!api) { toast('预览模式无文件夹选择'); return; }
  const p = await api.pickFolder();
  if (!p) return;
  state.outdir = p;
  renderSettingsControls();
  save();
}

function chooseImage(kind) {
  const picker = $('#file-picker');
  picker.value = '';
  picker.onchange = async () => {
    try {
      const f = picker.files && picker.files[0];
      if (!f) return;
      const dataUrl = await new Promise((res, rej) => {
        const fr = new FileReader();
        fr.onload = () => res(fr.result);
        fr.onerror = () => rej(new Error('读取失败'));
        fr.readAsDataURL(f);
      });
      await setImage(kind, dataUrl, f.name);
    } catch (e) {
      toast('读取图片失败：' + (e.message || e));
    }
  };
  picker.click();
}

async function setImage(kind, dataUrl, name) {
  const info = await analyzeImage(dataUrl);
  if (!info) { toast('图片无法解码或格式不支持'); return; } // 解码失败别写入壁纸（会变空白）
  if (kind === 'wallpaper') {
    state.images.wallpaper = dataUrl;
    state.wallpaperPath = name || '';
    state.seeds.wallpaper = info.seed || null;
    state.sizes.wallpaper = { w: info.w, h: info.h };
    state.savedImages.wallpaper = await compressImage(dataUrl);
    applyWallpaper();
  } else {
    const i = Number(kind);
    state.images.cards[i] = dataUrl;
    state.cardPaths[i] = name || '';
    state.seeds.cards[i] = info.seed || null;
    state.sizes.cards[i] = { w: info.w, h: info.h };
    state.savedImages.cards[i] = await compressImage(dataUrl);
    updateThumb(i, dataUrl);
    applyCardImages();
  }
  applyTheme();
  save();
}

function clearImage(kind) {
  if (kind === 'wallpaper') {
    state.images.wallpaper = null; state.wallpaperPath = ''; state.seeds.wallpaper = null; state.sizes.wallpaper = null;
    state.savedImages.wallpaper = '';
    applyWallpaper();
  } else {
    const i = Number(kind);
    state.images.cards[i] = null; state.cardPaths[i] = ''; state.seeds.cards[i] = null; state.sizes.cards[i] = null;
    state.savedImages.cards[i] = '';
    updateThumb(i, null);
    applyCardImages();
  }
  applyTheme();
  save();
}

// ---------------------------------------------------------------------------
// Tabs
// ---------------------------------------------------------------------------
function switchTab(tab) {
  if (!['mix', 'tutorial', 'settings'].includes(tab)) tab = 'mix';
  const views = $('.views');
  if (!state._scrollMemo) state._scrollMemo = {};
  if (state.tab) state._scrollMemo[state.tab] = views ? views.scrollTop : 0;
  state.tab = tab;
  $$('.view').forEach(v => v.classList.toggle('is-active', v.id === `view-${tab}`));
  $$('.dock-item').forEach(b => {
    const on = b.dataset.tab === tab;
    b.classList.toggle('is-active', on);
    b.setAttribute('aria-current', on ? 'page' : 'false');
  });
  $$('.view').forEach(v => { if (v.id === `view-${tab}`) { v.style.animation = 'none'; void v.offsetWidth; v.style.animation = ''; } });
  if (views) {
    // 切页的滚动位置恢复不能走 smooth（否则新页先出现在旧位置再滑回顶部）
    const prev = views.style.scrollBehavior;
    views.style.scrollBehavior = 'auto';
    views.scrollTop = state._scrollMemo[tab] || 0;
    views.style.scrollBehavior = prev;
  }
  moveDockIndicator();
  updateSegmented();
  scheduleGlass();
  save();
}

function moveDockIndicator() {
  const dock = $('#dock');
  const ind = $('#dock-indicator');
  const active = dock.querySelector('.dock-item.is-active');
  if (!active || !ind) return;
  ind.style.width = active.offsetWidth + 'px';
  ind.style.transform = `translateX(${active.offsetLeft}px)`;
}

// ---------------------------------------------------------------------------
// Save / load
// ---------------------------------------------------------------------------
function snapshot() {
  // 白名单：只序列化 DEFAULTS 里声明的字段；运行态缓存（_*、files、images…）一律不进 settings.json
  const out = {};
  for (const k of Object.keys(DEFAULTS)) {
    if (k in state) out[k] = state[k];
  }
  return structuredClone(out);
}

let saveFailAt = 0;
function reportSaveFailure(err) {
  const now = Date.now();
  if (now - saveFailAt < 5000) return;
  saveFailAt = now;
  toast('设置保存失败：' + (err || '未知原因') + '（请检查磁盘空间或权限）', 5000);
}

async function flushSave() {
  if (!api) return;
  try {
    const r = await api.saveSettings(snapshot());
    if (r && r.ok === false) reportSaveFailure(r.error);
  } catch (e) {
    reportSaveFailure(e && e.message ? e.message : String(e));
  }
}

function save() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => { saveTimer = null; flushSave(); }, 300);
}

function numOr(v, fb, lo, hi) {
  const n = Number(v);
  return Number.isFinite(n) ? Math.min(hi, Math.max(lo, n)) : fb;
}

/** 逐字段校验 + 深合并；任何非法字段回退默认值（settings.json 手改坏/旧版都能启动） */
function normalizeSettings(raw) {
  const out = structuredClone(DEFAULTS);
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return out;
  const str = (v, fb) => (typeof v === 'string' ? v : fb);
  const bool = (v, fb) => (typeof v === 'boolean' ? v : fb);
  if (THEMES.some(t => t.id === raw.theme)) out.theme = raw.theme;
  if (['none', 'frosted', 'liquid'].includes(raw.glass)) out.glass = raw.glass;
  if (['fast', 'auto'].includes(raw.mode)) out.mode = raw.mode;
  if (['flac', 'wav'].includes(raw.format)) out.format = raw.format;
  if (['mix', 'tutorial', 'settings'].includes(raw.tab)) out.tab = raw.tab;
  if (THEMES.some(t => t.id === raw.lastLight) && !DARK_THEMES.has(raw.lastLight)) out.lastLight = raw.lastLight;
  if (DARK_THEMES.has(raw.lastDark)) out.lastDark = raw.lastDark;
  out.monet = bool(raw.monet, out.monet);
  out.monetWallpaper = bool(raw.monetWallpaper, out.monetWallpaper);
  out.monetCards = bool(raw.monetCards, out.monetCards);
  out.reduceMotion = bool(raw.reduceMotion, out.reduceMotion);
  out.batch = bool(raw.batch, out.batch);
  out.keepStems = bool(raw.keepStems, out.keepStems);
  out.cardAlpha = numOr(raw.cardAlpha, out.cardAlpha, 40, 100);
  out.speed = [0.5, 1, 1.5].includes(raw.speed) ? raw.speed : out.speed;
  out.selected = Number.isInteger(raw.selected) && raw.selected >= 0 ? raw.selected : out.selected;
  out.indir = str(raw.indir, out.indir);
  out.outdir = str(raw.outdir, out.outdir);
  out.selectedPath = str(raw.selectedPath, out.selectedPath);
  out.wallpaperPath = str(raw.wallpaperPath, out.wallpaperPath);
  out.manualFiles = Array.isArray(raw.manualFiles) ? raw.manualFiles.filter(p => typeof p === 'string') : [];
  out.cardPaths = Array.isArray(raw.cardPaths) && raw.cardPaths.length === 4
    ? raw.cardPaths.map(p => (typeof p === 'string' ? p : ''))
    : ['', '', '', ''];
  const f = raw.fast && typeof raw.fast === 'object' && !Array.isArray(raw.fast) ? raw.fast : {};
  out.fast = {
    lfeGain: numOr(f.lfeGain, DEFAULTS.fast.lfeGain, -18, 6),
    surGain: numOr(f.surGain, DEFAULTS.fast.surGain, -18, 6),
    surDelay: numOr(f.surDelay, DEFAULTS.fast.surDelay, 0, 40),
    vocal: numOr(f.vocal, DEFAULTS.fast.vocal, 0, 9),
    win: [1024, 2048, 4096, 8192].includes(Number(f.win)) ? Number(f.win) : DEFAULTS.fast.win,
  };
  const a = raw.auto && typeof raw.auto === 'object' && !Array.isArray(raw.auto) ? raw.auto : {};
  out.auto = {
    vocalCenter: numOr(a.vocalCenter, DEFAULTS.auto.vocalCenter, 0, 1.5),
    vocalWidth: numOr(a.vocalWidth, DEFAULTS.auto.vocalWidth, 0, 0.8),
    drumCenter: numOr(a.drumCenter, DEFAULTS.auto.drumCenter, 0, 0.8),
    otherSurround: numOr(a.otherSurround, DEFAULTS.auto.otherSurround, 0, 1.5),
    lfeGain: numOr(a.lfeGain, DEFAULTS.auto.lfeGain, -18, 6),
    lfeHz: numOr(a.lfeHz, DEFAULTS.auto.lfeHz, 60, 250),
  };
  const si = raw.savedImages && typeof raw.savedImages === 'object' && !Array.isArray(raw.savedImages) ? raw.savedImages : {};
  out.savedImages = {
    wallpaper: typeof si.wallpaper === 'string' ? si.wallpaper : '',
    cards: Array.isArray(si.cards) && si.cards.length === 4 ? si.cards.map(c => (typeof c === 'string' ? c : '')) : ['', '', '', ''],
  };
  return out;
}

async function loadSettings() {
  const q = new URLSearchParams(location.search);
  // 打包内壳缺 preload：保持默认状态，由 init 显示阻塞错误，绝不降级成 mock 假成功
  if (isAppShell && !api) return;
  if (api) {
    let raw = null;
    try { raw = await api.loadSettings(); } catch (e) { raw = null; }
    const loadedFromDisk = !!(raw && typeof raw === 'object' && !Array.isArray(raw));
    Object.assign(state, normalizeSettings(raw));
    state.seeds = { wallpaper: null, cards: [null, null, null, null] };
    state.sizes = { wallpaper: null, cards: [null, null, null, null] };
    // 仅首次启动（无 settings，或旧版没存过 indir 字段）才回填 home；用户显式清空则保持为空
    const hadIndirField = loadedFromDisk && Object.prototype.hasOwnProperty.call(raw, 'indir');
    if (!hadIndirField) {
      try { state.indir = await api.home(); } catch (e) { state.indir = ''; }
    }
    // 空 indir 不保留批量状态（避免 batch=true 配空目录，重启后被 home 回填成批量指向 home）
    if (!state.indir) state.batch = false;
    // restore images from paths
    if (state.wallpaperPath) {
      try {
        const data = await api.imageDataUrl(state.wallpaperPath);
        if (data) {
          const info = await analyzeImage(data);
          state.images.wallpaper = data;
          state.seeds.wallpaper = info?.seed || null;
          state.sizes.wallpaper = info ? { w: info.w, h: info.h } : null;
        }
      } catch (e) { /* ignore */ }
    }
    for (let i = 0; i < 4; i++) {
      if (state.cardPaths[i]) {
        try {
          const data = await api.imageDataUrl(state.cardPaths[i]);
          if (data) {
            const info = await analyzeImage(data);
            state.images.cards[i] = data;
            state.seeds.cards[i] = info?.seed || null;
            state.sizes.cards[i] = info ? { w: info.w, h: info.h } : null;
          }
        } catch (e) { /* ignore */ }
      }
    }
    // settings 里持久化的压缩图片（不依赖原路径，重启后可恢复）
    const savedImg = state.savedImages || {};
    if (savedImg.wallpaper) {
      try {
        const info = await analyzeImage(savedImg.wallpaper);
        state.images.wallpaper = savedImg.wallpaper;
        state.seeds.wallpaper = info?.seed || null;
        state.sizes.wallpaper = info ? { w: info.w, h: info.h } : null;
      } catch (e) { /* ignore */ }
    }
    for (let i = 0; i < 4; i++) {
      const u = savedImg.cards && savedImg.cards[i];
      if (!u) continue;
      try {
        const info = await analyzeImage(u);
        state.images.cards[i] = u;
        state.seeds.cards[i] = info?.seed || null;
        state.sizes.cards[i] = info ? { w: info.w, h: info.h } : null;
      } catch (e) { /* ignore */ }
    }
    // 路径失效且没有 savedImages 兜底：清掉死路径，别反复保存一个读不出来的路径
    let stale = false;
    if (state.wallpaperPath && !state.images.wallpaper) {
      state.wallpaperPath = ''; state.seeds.wallpaper = null; state.sizes.wallpaper = null; stale = true;
    }
    for (let i = 0; i < 4; i++) {
      if (state.cardPaths[i] && !state.images.cards[i]) {
        state.cardPaths[i] = ''; state.seeds.cards[i] = null; state.sizes.cards[i] = null; stale = true;
      }
    }
    if (stale) { save(); toast('部分图片已失效或无法读取，请重新选择', 3200); }
    // 扫描文件（main 新返回 {ok, files|error}；兼容旧数组返回）
    if (state.indir) {
      try {
        const res = await api.listAudio(state.indir);
        if (res && res.ok === false) {
          state.files = [];
          toast('读取文件夹失败：' + (res.error || '无法读取文件夹'), 4000);
        } else {
          const list = Array.isArray(res) ? res : (res && Array.isArray(res.files) ? res.files : []);
          state.files = list.map(p => ({ path: p, name: baseName(p) }));
        }
      } catch (e) {
        state.files = [];
        toast('读取文件夹失败：' + ((e && e.message) || e), 4000);
      }
    } else {
      state.files = [];
    }
    if (!state.batch) {
      const seen = new Set(state.files.map(f => normPath(f.path)));
      for (const p of state.manualFiles) {
        const key = normPath(p);
        if (!seen.has(key)) { seen.add(key); state.files.push({ path: p, name: baseName(p) }); }
      }
    }
    if (!Array.isArray(state.hiddenFiles)) state.hiddenFiles = [];
    if (state.hiddenFiles.length) {
      const hs = new Set(state.hiddenFiles.map(normPath));
      state.files = state.files.filter(f => !hs.has(normPath(f.path)));
    }
    state.selected = pickSelectedIndex(state.files, state.selectedPath);
    state.selectedPath = state.selected != null ? state.files[state.selected].path : '';
    if (!(state.multiPick instanceof Set)) state.multiPick = new Set();
  } else {
    // preview params（白名单校验，坏参数不再让所有面板消失 / 出现 NaN）
    if (q.has('theme') && THEMES.some(t => t.id === q.get('theme'))) state.theme = q.get('theme');
    if (q.has('glass') && ['none', 'frosted', 'liquid'].includes(q.get('glass'))) state.glass = q.get('glass');
    if (q.has('mode') && ['fast', 'auto'].includes(q.get('mode'))) state.mode = q.get('mode');
    if (q.has('format') && ['flac', 'wav'].includes(q.get('format'))) state.format = q.get('format');
    if (q.has('tab') && ['mix', 'tutorial', 'settings'].includes(q.get('tab'))) state.tab = q.get('tab');
    if (q.has('monet')) state.monet = q.get('monet') !== '0';
    if (q.has('alpha')) {
      const n = Number(q.get('alpha'));
      if (Number.isFinite(n)) state.cardAlpha = Math.min(100, Math.max(40, n));
    }
    if (q.has('reduce')) state.reduceMotion = q.get('reduce') === '1';
    state.files = SAMPLE_FILES.slice();
    state.indir = '/home/ye/Music';
    state.selected = 0;
    for (const [key, kind] of [['wallpaper', 'wallpaper'], ['card0', 0], ['card1', 1], ['card2', 2], ['card3', 3]]) {
      if (!q.get(key)) continue;
      const data = q.get(key);
      try {
        const info = await analyzeImage(data);
        if (kind === 'wallpaper') {
          state.images.wallpaper = data;
          state.seeds.wallpaper = info?.seed || null;
          state.sizes.wallpaper = info ? { w: info.w, h: info.h } : null;
        } else {
          state.images.cards[kind] = data;
          state.seeds.cards[kind] = info?.seed || null;
          state.sizes.cards[kind] = info ? { w: info.w, h: info.h } : null;
        }
      } catch (e) { /* ignore */ }
    }
  }
}

// ---------------------------------------------------------------------------
// Drag & drop (Electron: expose dropped paths via api.onDrop if available)
// ---------------------------------------------------------------------------
let _dropBound = false;
function bindDnD() {
  if (_dropBound) return; // 幂等：重复调用不叠加双份事件
  _dropBound = true;
  if (api && typeof api.onDrop === 'function') {
    api.onDrop(async (info) => {
      document.body.classList.remove('dragging');
      if (!info) return;
      if (info.rejected && !info.dir && !(info.files && info.files.length) && !info.image) {
        toast(`已忽略 ${info.rejected} 个不支持或不可读的文件`);
        return;
      }
      if (state.running) { toast('正在运行，完成后再拖入'); return; }
      try {
        if (info.dir) {
          const prev = state.indir;
          state.indir = info.dir;
          renderSettingsControls();
          $('#indir').value = state.indir;
          const ok = await refreshFiles(true);
          if (!ok) { state.indir = prev; renderSettingsControls(); toast('拖入的文件夹不可读，已保留原文件夹', 3600); return; }
          save(); // 拖入目录也要落盘（原来只有 files 分支 save）
          const ignored = info.ignored ? `（已忽略 ${info.ignored} 个不支持的文件）` : '';
          toast(`已切换音源文件夹：${state.files.length} 首${ignored}。勾选批量可处理整个文件夹`);
        } else if (info.files && info.files.length) {
          const wasBatch = state.batch;
          let added = 0;
          const manual = Array.isArray(state.manualFiles) ? state.manualFiles : (state.manualFiles = []);
          const known = new Set([...state.files.map(f => normPath(f.path)), ...manual.map(normPath)]);
          for (const p of info.files) {
            if (!isAudioPath(p)) continue;
            const key = normPath(p);
            if (known.has(key)) continue;
            known.add(key);
            state.files.push({ path: p, name: baseName(p) });
            manual.push(p);
            state.selected = state.files.length - 1;
            state.selectedPath = p;
            added++;
          }
          if (state.selected == null && state.files.length) {
            state.selected = 0;
            state.selectedPath = state.files[0].path;
          }
          if (state.batch) { state.batch = false; renderSettingsControls(); }
          renderFiles();
          save();
          const notes = [added ? `已添加 ${added} 首` : '这些文件已在列表里'];
          if (info.ignored) notes.push(`已忽略 ${info.ignored} 个不支持的文件`);
          if (wasBatch) notes.push('已退出批量');
          toast(notes.join('，'));
        } else if (info.image) {
          const data = await api.imageDataUrl(info.image);
          if (data) { await setImage('wallpaper', data, info.image); toast('已设为壁纸'); }
          else toast('无法读取这张图片');
        } else if (info.rejected) {
          toast(`已忽略 ${info.rejected} 个不支持或不可读的文件`);
        }
      } catch (e) {
        toast('拖入失败：' + (e.message || e));
      }
    });
  }
  let dragDepth = 0;
  document.addEventListener('dragenter', (e) => {
    e.preventDefault();
    dragDepth++;
    if (state.running) return;
    document.body.classList.add('dragging');
  });
  document.addEventListener('dragleave', () => {
    dragDepth = Math.max(0, dragDepth - 1);
    if (!dragDepth) document.body.classList.remove('dragging');
  });
  document.addEventListener('dragover', (e) => e.preventDefault());
  document.addEventListener('drop', (e) => { e.preventDefault(); dragDepth = 0; document.body.classList.remove('dragging'); });
}

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------
// .switch-row 的文字标签点击也切换开关（label 里包的是 span[role=switch]，不会自动转发点击）
function bindRowSwitchLabels() {
  $$('.switch-row').forEach((row) => {
    row.addEventListener('click', (e) => {
      if (e.target && e.target.closest && e.target.closest('.switch')) return; // 点开关本身交给它的 click
      const sw = row.querySelector('.switch');
      if (sw) sw.click();
    });
  });
}

// 卡片入场/位移动画结束后补画一次液态玻璃（动画中间态测到的 rect 会造成取景错位）
function bindGlassRepaintHooks() {
  $$('.card').forEach((card) => {
    card.addEventListener('animationend', (e) => { if (e.target === card) scheduleGlass(); });
    card.addEventListener('transitionend', (e) => { if (e.target === card && e.propertyName === 'transform') scheduleGlass(); });
  });
}

async function init() {
  // 预览/截图：?still=1 关掉过渡，避免在颜色过渡中途截到旧色
  const qs = new URLSearchParams(location.search);
  if (qs.get('still') === '1') {
    const st = document.createElement('style');
    st.textContent = '*,*::before,*::after{transition:none !important;animation:none !important}';
    document.head.appendChild(st);
  }
  // icons
  $$('[data-icon]').forEach(el => { el.textContent = ICONS[el.dataset.icon] || ICONS.help_outline; });
  // 图标字体字形对读屏是私用区乱码：统一从无障碍树隐藏（按钮本身都有文字或 aria-label）
  $$('.ms').forEach(el => el.setAttribute('aria-hidden', 'true'));
  setupSpringVars();
  if (isAppShell && !api) {
    state._ipcBroken = true;
    setStatus('窗口接口未就绪（window.upmix 缺失），无法运行。', 'err');
  }

  await loadSettings();
  // 记住启动时所在的亮/暗主题，顶栏「切换明暗」才能回到原来的那一档
  rememberThemeFamily();

  renderThemeGrid();
  renderSettingsControls();
  applyWallpaper();
  applyTheme();
  applyCardImages();

  // 系统“减少动态效果”偏好在运行时切换也要生效
  if (reduceMQ) {
    const onRM = () => applyTheme();
    if (reduceMQ.addEventListener) reduceMQ.addEventListener('change', onRM);
    else if (reduceMQ.addListener) reduceMQ.addListener(onRM);
  }

  syncAllParams();
  bindSwitches();
  bindSettings();
  bindDnD();
  bindRunEvents();
  initStagger();
  bindRowSwitchLabels();
  bindGlassRepaintHooks();

  setMode(state.mode);
  renderFiles();
  updateRunButton();

  // topbar fields
  $('#indir').value = state.indir || '';
  $('#outdir').value = state.outdir || '';
  renderOutdirLabel();

  // restore tab
  if (state.tab && state.tab !== 'mix') switchTab(state.tab);
  else { $$('.view').forEach(v => v.classList.toggle('is-active', v.id === 'view-mix')); moveDockIndicator(); }

  // events
  window.addEventListener('resize', () => { scheduleGlass(); moveDockIndicator(); });
  $('.views').addEventListener('scroll', scheduleGlass, { passive: true });
  document.fonts.ready.then(() => { scheduleGlass(); moveDockIndicator(); updateSegmented(); });
  setTimeout(() => { scheduleGlass(); moveDockIndicator(); }, 250);
  // 快捷键：Ctrl+1/2/3 切页
  window.addEventListener('keydown', (e) => {
    if (e.ctrlKey && ['1', '2', '3'].includes(e.key)) {
      e.preventDefault();
      switchTab(['mix', 'tutorial', 'settings'][Number(e.key) - 1]);
    }
  });
  // 关窗前把 300ms 节流里没落盘的设置补写一次
  window.addEventListener('beforeunload', () => {
    try { if (state.multiPick instanceof Set) state.multiPick.clear(); } catch (e) { /* ignore */ }
    if (api) { clearTimeout(saveTimer); try { api.saveSettings(snapshot()); } catch (e) { /* ignore */ } }
  });

}

init().catch((e) => {
  try { setStatus('初始化失败：' + ((e && e.message) || e), 'err'); } catch (err) { /* ignore */ }
  reportClientError('init failed: ' + ((e && e.stack) || e));
});
