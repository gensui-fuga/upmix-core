// ============================================================================
// Upmix Desktop renderer — Material You + Liquid Glass
// Electron IPC (window.upmix) when available; otherwise mock/preview mode
// ============================================================================
import { ICONS } from './icons.js';
import { themeFromSourceColor, argbFromHex, hexFromArgb } from './vendor/mcu.js';

const $ = (s, el = document) => el.querySelector(s);
const $$ = (s, el = document) => [...el.querySelectorAll(s)];

const api = window.upmix || null;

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
  manualFiles: [],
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
function toast(msg) {
  const el = $('#toast');
  el.textContent = msg;
  el.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove('show'), 1900);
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
  if (!n) return '#0B57D0';
  let best = 0;
  for (let i = 1; i < 12; i++) if (bins[i] > bins[best]) best = i;
  if (bins[best] < 0.02 * n) {
    return rgbToHex(avg[0] / n, avg[1] / n, avg[2] / n);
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
  const dark = DARK_THEMES.has(state.theme);
  html.dataset.theme = state.theme;
  html.dataset.glass = state.glass;

  const root = html.style;
  let accent, onAccent, soft, softInk;
  if (state.monet) {
    const seed = effectiveSeed() || preset.accent;
    state.seedHex = seed;
    const theme = themeFromSourceColor(argbFromHex(seed));
    const s = dark ? theme.schemes.dark : theme.schemes.light;
    accent = hexFromArgb(s.primary);
    onAccent = hexFromArgb(s.onPrimary);
    soft = hexFromArgb(s.primaryContainer);
    softInk = hexFromArgb(s.onPrimaryContainer);
    root.setProperty('--accent-soft', soft);
    root.setProperty('--accent-soft-ink', softInk);
  } else {
    accent = preset.accent;
    onAccent = dark ? '#0F1B24' : '#ffffff';
    state.seedHex = accent;
    root.setProperty('--accent-soft', dark ? 'rgba(255,255,255,.14)' : 'rgba(' + hexToRgb(accent).join(',') + ',.12)');
    root.setProperty('--accent-soft-ink', accent);
  }
  const [ar, ag, ab] = hexToRgb(accent);
  root.setProperty('--accent', accent);
  root.setProperty('--accent-rgb', `${ar}, ${ag}, ${ab}`);
  root.setProperty('--on-accent', onAccent);

  // glass transparency
  const a = state.cardAlpha / 100;
  root.setProperty('--card-a', '1');
  root.setProperty('--frost-a', (0.62 * a).toFixed(3));
  root.setProperty('--dock-a', (state.glass === 'none' ? 0.95 : 0.56 * a + 0.04).toFixed(2));
  // 液态玻璃：表面色叠得越实，文字对比越稳（暗色主题尤其需要——浅色壁纸透上来会压对比）
  const darkTheme = DARK_THEMES.has(state.theme);
  root.setProperty('--glass-tint-a', ((darkTheme ? 0.42 : 0.30) * a + (darkTheme ? 0.18 : 0.10)).toFixed(3));

  // motion
  root.setProperty('--motion', state.reduceMotion ? '0.01' : String(state.speed));
  html.classList.toggle('reduce-motion', state.reduceMotion);

  // seed readout
  $('#seed-hex').textContent = state.seedHex.toUpperCase();
  $('#seed-dot').style.background = state.seedHex;
  $('#monet-state').textContent = state.monet ? (effectiveSeed() ? '来自图片' : '默认') : '已关闭';
  // quick theme button icon
  $('#btn-quick-theme').innerHTML = `<span class="ms">${ICONS[dark ? 'light_mode' : 'dark_mode']}</span>`;
  // 主题/取色变了 → 默认壁纸（也是液态玻璃折射的底）需要重画；用户自己设了壁纸就不动
  if (!state.images.wallpaper) applyWallpaper();
  scheduleGlass();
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
  scheduleGlass();
}

function updateThumb(kind, url) {
  const el = kind === 'wallpaper' ? $('#thumb-wallpaper') : $(`#thumb-card-${kind}`);
  if (!el) return;
  el.style.backgroundImage = url ? `url("${url}")` : '';
  const nameEl = kind === 'wallpaper' ? $('#wallpaper-name') : $(`#card-name-${kind}`);
  if (kind !== 'wallpaper' && nameEl) nameEl.textContent = url ? (state.cardPaths[kind].split('/').pop() || '自定义图片') : '未设置';
  if (kind === 'wallpaper' && nameEl) nameEl.textContent = url ? (state.wallpaperPath ? state.wallpaperPath.split('/').pop() : '自定义图片') : '主题壁纸（默认）';
}

function applyCardImages() {
  CARD_IDS.forEach((id, i) => {
    const card = document.getElementById(id);
    if (!card) return;
    const img = state.images.cards[i];
    // 液态玻璃且设了卡片图：由 .lens-bg 展示（带折射），不再叠 card-bg/scrim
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

  // 色散：R/B 沿法线镜像方向错开（只在 bevel 带内）
  float partMask = (1.0 - smoothstep(0.0, bevel * 1.8, inset)) * smoothstep(0.0, 1.5, inset);
  vec2 part = n.yx * 0.5 * u_shape.w * partMask * (0.6 + 0.4 * abs(n.y));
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

  float aa = smoothstep(0.8, -0.8, dist);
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

/** 背景源 → { img, blur, w, h }。blur 用 canvas 2D filter 预模糊（对应 FlClash hazeBlur 15.6dp）。 */
function glassBundle(src) {
  if (GLASS.tex.has(src)) return GLASS.tex.get(src);
  const p = (async () => {
    const img = await loadImage(src);
    const w = img.naturalWidth || img.width, h = img.naturalHeight || img.height;
    const b = document.createElement('canvas');
    b.width = w; b.height = h;
    const g = b.getContext('2d');
    const rad = Math.max(6, Math.round(Math.min(w, h) * 0.024)); // ≈15.6/750*1000 口径
    g.filter = `blur(${rad}px)`;
    g.drawImage(img, 0, 0, w, h);
    g.filter = 'none';
    return { img, blur: b, w, h };
  })();
  GLASS.tex.set(src, p);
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
  if (!canvas || state.glass !== 'liquid') return;
  rect = card.getBoundingClientRect();
  const w = card.offsetWidth, h = card.offsetHeight;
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
  $$('.card > .lens').forEach((el) => el.remove());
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

function bindPointerShine() {
  document.addEventListener('pointermove', (e) => {
    const t = e.target;
    const card = t && t.closest ? t.closest('.card') : null;
    if (!card) return;
    const r = card.getBoundingClientRect();
    card.style.setProperty('--mx', (((e.clientX - r.left) / Math.max(1, r.width)) * 100).toFixed(1) + '%');
    card.style.setProperty('--my', (((e.clientY - r.top) / Math.max(1, r.height)) * 100).toFixed(1) + '%');
  }, { passive: true });
}

// ---------------------------------------------------------------------------
// File list
// ---------------------------------------------------------------------------
function fmtCount(n) { return `${n} 首`; }

function renderFiles() {
  const list = $('#file-list');
  if (!state.files.length) {
    list.innerHTML = `<div class="file-empty"><span class="ms">${ICONS.library_music}</span>还没有音频文件${state.indir ? '' : '，选择或拖入一个文件夹'}</div>`;
    updateRunButton();
    return;
  }
  list.innerHTML = '';
  state.files.forEach((f, i) => {
    const row = document.createElement('div');
    const sel = !state.batch && state.selected === i;
    row.className = 'file-row' + (sel ? ' sel' : '');
    row.setAttribute('role', 'option');
    row.setAttribute('aria-selected', String(sel));
    row.title = f.path;
    row.style.setProperty('--ri', i);
    const ext = (f.name.split('.').pop() || 'AUDIO').toUpperCase();
    row.innerHTML = `<span class="ms">${ICONS.library_music}</span><span class="fname">${escapeHtml(f.name)}</span><span class="ftag">${escapeHtml(ext)}</span>` +
      (sel ? `<span class="fcheck"><span class="ms">${ICONS.check}</span></span>` : '');
    row.addEventListener('click', () => {
      if (state.running) { toast('正在运行，完成后再切换文件'); return; }
      state.selected = i;
      state.selectedPath = f.path;
      if (state.batch) { state.batch = false; renderSettingsControls(); }
      renderFiles();
      save();
    });
    row.tabIndex = 0;
    row.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); row.click(); }
    });
    list.appendChild(row);
  });
  if (state.batch) {
    const k = document.createElement('div');
    k.className = 'file-row sel';
    k.innerHTML = `<span class="ms">${ICONS.check}</span><span class="fname">批量：处理文件夹内 ${fmtCount(state.files.length)}</span>`;
    list.prepend(k);
  }
  updateRunButton();
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

let _refreshSeq = 0;
function pickSelectedIndex(files, preferPath) {
  if (!files.length) return null;
  let idx = preferPath ? files.findIndex(f => f.path === preferPath) : -1;
  if (idx < 0 && state.selected != null && state.selected < files.length) idx = state.selected;
  return idx >= 0 ? idx : 0;
}

async function refreshFiles(silent = true) {
  const seq = ++_refreshSeq;
  const prefer = state.selectedPath || (state.files[state.selected] && state.files[state.selected].path) || '';
  if (api) {
    let scanned;
    try {
      const list = await api.listAudio(state.indir || await api.home());
      if (seq !== _refreshSeq) return; // 过期结果：后面又发起了新刷新，丢掉旧的
      scanned = list.map(p => ({ path: p, name: p.split(/[\\/]/).pop() }));
    } catch (e) {
      if (seq !== _refreshSeq) return;
      scanned = [];
      toast('读取文件夹失败：' + e.message);
    }
    // 手动 +文件 加入的曲目持久保存；非批量模式 = 目录扫描 + 手动（去重）。批量模式只按文件夹。
    const manual = Array.isArray(state.manualFiles) ? state.manualFiles : [];
    const merged = scanned.slice();
    if (!state.batch) {
      for (const p of manual) {
        if (!merged.some(f => f.path === p)) merged.push({ path: p, name: p.split(/[\\/]/).pop() });
      }
    }
    state.files = merged;
    state.selected = pickSelectedIndex(state.files, prefer);
    state.selectedPath = state.selected != null ? state.files[state.selected].path : '';
    renderFiles();
    if (!silent) toast(`找到 ${state.files.length} 首`);
  } else {
    if (seq !== _refreshSeq) return;
    state.files = SAMPLE_FILES.slice();
    state.selected = 0;
    state.selectedPath = state.files[0]?.path || '';
    renderFiles();
  }
}

// ---------------------------------------------------------------------------
// Run button / progress
// ---------------------------------------------------------------------------
function canStart() {
  if (state.running) return true;
  if (state.batch) return !!state.indir;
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
  btn.disabled = !ok;
  if (state.running) {
    btn.classList.add('running');
    btn.innerHTML = `<span class="ms">${ICONS.stop}</span><span id="run-label">停止（取消当前任务）</span>`;
  } else {
    btn.classList.remove('running');
    btn.innerHTML = `<span class="ms">${ICONS.play_arrow}</span><span id="run-label">开始重混 → 5.1</span>`;
    const sel = state.batch ? null : state.files[state.selected];
    const modeName = state.mode === 'fast' ? '快速 STFT' : '自动分离 Demucs';
    if (state.batch && !state.indir) setStatus('批量模式：先选择一个音乐文件夹。', '');
    else if (!state.files.length) setStatus('选择一首歌，然后开始。', '');
    else if (state.batch) setStatus(`文件夹内 ${state.files.length} 首（批量）· ${modeName}`, '');
    else if (sel) setStatus(`已选：${sel.name} · ${modeName}`, '');
    else setStatus('选择一首歌，然后开始。', '');
  }
}

function collectOptions() {
  const input = state.batch ? null : state.files[state.selected]?.path;
  return {
    input,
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

async function startRun() {
  if (state.running) {
    if (api) { await api.cancelUpmix(); }
    else { simulateStop(); }
    return;
  }
  if (!canStart()) return;
  state.running = true;
  clearTimeout(state._hideTimer);
  state._lastOut = null;
  state._lastLine = null;
  state._batch = null;
  updateRunButton();
  const prog = $('#progress');
  prog.hidden = false;
  prog.classList.add('indeterminate');
  setStatus('准备中…', 'run');
  if (!api) { simulateRun(); return; }
  try {
    const res = await api.runUpmix(collectOptions());
    if (res && res.error) {
      state.running = false;
      prog.hidden = true;
      prog.classList.remove('indeterminate');
      updateRunButton();
      setStatus('失败：' + res.error, 'err');
    }
  } catch (e) {
    state.running = false;
    prog.hidden = true;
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
      prog.querySelector('#progress-fill').style.width = '100%';
      updateRunButton();
      setStatus(text, 'ok');
      setTimeout(() => { prog.hidden = true; prog.querySelector('#progress-fill').style.width = '0%'; }, 1400);
    } else {
      setStatus(text, 'run');
    }
  }, t)));
}
function simulateStop() {
  simTimers.forEach(clearTimeout); simTimers = [];
  state.running = false;
  const prog = $('#progress');
  prog.hidden = true; prog.classList.remove('indeterminate');
  prog.querySelector('#progress-fill').style.width = '0%';
  updateRunButton();
  setStatus('已取消。', '');
}

function bindRunEvents() {
  if (!api) return;
  api.onUpmixEvent((ev) => {
    if (!ev) return;
    if (ev.type === 'started') {
      setStatus('运行中…', 'run');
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
            $('#progress-fill').style.width = Math.round(Math.max(0, Math.min(1, p.progress)) * 100) + '%';
          } else {
            prog.classList.add('indeterminate');
          }
          if (p.stage) setStatus(String(p.stage), 'run');
        } catch (e) { /* malformed line: ignore */ }
      } else if (t) {
        setStatus(t.length > 120 ? t.slice(0, 120) + '…' : t, 'run');
      }
    } else if (ev.type === 'done') {
      state.running = false;
      const prog = $('#progress');
      prog.classList.remove('indeterminate');
      updateRunButton();
      if (ev.cancelled || ev.signal) {
        state._lastOut = null;
        prog.hidden = true;
        prog.querySelector('#progress-fill').style.width = '0%';
        setStatus('已取消。', '');
      } else if (ev.code === 0) {
        prog.querySelector('#progress-fill').style.width = '100%';
        const out = state._lastOut;
        const batch = state._batch;
        state._lastOut = null;
        state._batch = null;
        if (batch && batch.failed > 0) {
          setStatus(`完成：${batch.ok} 成功，${batch.failed} 失败 · 详细日志见设置 → 诊断日志`, batch.ok ? 'run' : 'err');
        } else {
          setStatus(out ? `完成：${out}` : (ev.message || '完成。'), 'ok');
        }
        state._hideTimer = setTimeout(() => {
          if (state.running) return;
          prog.hidden = true; prog.querySelector('#progress-fill').style.width = '0%';
        }, 1500);
      } else {
        prog.hidden = true;
        const msg = ev.message || state._lastLine || `upmix-core 退出码 ${ev.code}`;
        setStatus('失败：' + msg + ' · 详细日志见设置 → 诊断日志', 'err');
      }
    } else if (ev.type === 'error') {
      state.running = false;
      $('#progress').hidden = true;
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
  $$('#seg-mode button').forEach(b => b.classList.toggle('on', b.dataset.mode === mode));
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
        // 批量 = 整个文件夹：打开时重扫目录（手动 +文件 加入的散文件不参与批量）
        refreshFiles(true);
        renderFiles();
      },
    },
    'sw-keep-stems': { get: () => state.keepStems, set: v => { state.keepStems = v; } },
    'sw-monet': { get: () => state.monet, set: v => { state.monet = v; applyTheme(); } },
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
function renderThemeGrid() {
  const grid = $('#theme-grid');
  grid.innerHTML = '';
  THEMES.forEach(t => {
    const b = document.createElement('button');
    b.className = 'theme-tile' + (state.theme === t.id ? ' on' : '');
    b.innerHTML = `<div class="sw" style="background:linear-gradient(135deg, ${t.sw[0]} 0%, ${t.sw[1]} 55%, ${t.sw[2]} 100%)"></div><div class="nm">${t.name}</div>`;
    b.addEventListener('click', () => {
      state.theme = t.id;
      applyTheme();
      renderThemeGrid();
      save();
    });
    grid.appendChild(b);
  });
}

function renderSettingsControls() {
  // glass
  $$('#seg-glass button').forEach(b => b.classList.toggle('on', b.dataset.glass === state.glass));
  // monet sources
  $$('#monet-sources button').forEach(b => {
    const on = b.dataset.src === 'wallpaper' ? state.monetWallpaper : state.monetCards;
    b.classList.toggle('on', on);
  });
  $('#sw-monet').classList.toggle('on', state.monet);
  $('#sw-reduce').classList.toggle('on', state.reduceMotion);
  $('#sw-batch').classList.toggle('on', state.batch);
  $('#sw-keep-stems').classList.toggle('on', state.keepStems);
  // speed
  $$('#seg-speed button').forEach(b => b.classList.toggle('on', Number(b.dataset.speed) === state.speed));
  // format
  $$('#seg-format button').forEach(b => b.classList.toggle('on', b.dataset.fmt === state.format));
  // alpha
  const rng = $('#rng-alpha');
  if (rng) {
    rng.value = state.cardAlpha;
    rng.style.setProperty('--fill', `${((state.cardAlpha - 40) / 60) * 100}%`);
    $('#val-alpha').textContent = `${state.cardAlpha}%`;
  }
  // fields
  const indir = $('#indir'); if (indir && document.activeElement !== indir) indir.value = state.indir;
  const outdir = $('#outdir'); if (outdir && document.activeElement !== outdir) outdir.value = state.outdir;
  // win chips
  $$('#chips-win button').forEach(b => b.classList.toggle('on', Number(b.dataset.win) === state.fast.win));
  updateSegmented();
}

function bindSettings() {
  $$('#seg-glass button').forEach(b => b.addEventListener('click', () => {
    state.glass = b.dataset.glass;
    applyTheme(); applyCardImages(); renderSettingsControls(); save();
  }));
  $$('#monet-sources button').forEach(b => b.addEventListener('click', () => {
    if (b.dataset.src === 'wallpaper') state.monetWallpaper = !state.monetWallpaper;
    else state.monetCards = !state.monetCards;
    applyTheme(); renderSettingsControls(); save();
  }));
  const alpha = $('#rng-alpha');
  alpha.addEventListener('input', () => {
    state.cardAlpha = Number(alpha.value);
    alpha.style.setProperty('--fill', `${((state.cardAlpha - 40) / 60) * 100}%`);
    $('#val-alpha').textContent = `${state.cardAlpha}%`;
    applyTheme();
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
    state.theme = DARK_THEMES.has(state.theme) ? 'plain' : 'ink';
    applyTheme(); renderThemeGrid(); renderSettingsControls(); save();
  });
  // fields
  $('#indir').addEventListener('change', (e) => {
    if (state.running) { toast('正在运行，完成后再改文件夹'); e.target.value = state.indir; return; }
    state.indir = e.target.value.trim();
    refreshFiles(false);
    save();
  });
  $('#indir').addEventListener('keydown', (e) => { if (e.key === 'Enter') e.target.blur(); });
  $('#outdir').addEventListener('change', (e) => { state.outdir = e.target.value.trim(); $('#btn-outdir').textContent = state.outdir ? `输出：${state.outdir.split('/').pop() || state.outdir}` : '输出：源文件旁'; save(); });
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
  state.indir = p;
  renderSettingsControls();
  await refreshFiles();
  save();
}

async function pickFiles() {
  if (state.running) { toast('正在运行，完成后再添加文件'); return; }
  if (!api) { toast('预览模式无法选择文件'); return; }
  try {
    const paths = await api.pickFiles();
    if (!paths || !paths.length) return;
    let added = 0;
    for (const p of paths) {
      if (!state.files.some((f) => f.path === p)) {
        state.files.push({ path: p, name: p.split(/[\\/]/).pop() });
        if (!Array.isArray(state.manualFiles)) state.manualFiles = [];
        if (!state.manualFiles.includes(p)) state.manualFiles.push(p);
        state.selectedPath = p;
        added++;
      }
    }
    if (state.selected == null && state.files.length) state.selected = 0;
    // 批量按整个文件夹处理；手动加的文件属于单曲选择模式
    if (state.batch) { state.batch = false; renderSettingsControls(); }
    renderFiles();
    save();
    toast(added ? `已加入 ${added} 首` : '这些文件已经在列表里');
  } catch (e) {
    toast('选择失败：' + (e.message || e));
  }
}

async function pickOutFolder() {
  if (!api) { toast('预览模式无文件夹选择'); return; }
  const p = await api.pickFolder();
  if (!p) return;
  state.outdir = p;
  renderSettingsControls();
  $('#btn-outdir').textContent = `输出：${p.split('/').pop() || p}`;
  save();
}

function chooseImage(kind) {
  const picker = $('#file-picker');
  picker.value = '';
  picker.onchange = async () => {
    const f = picker.files && picker.files[0];
    if (!f) return;
    const dataUrl = await new Promise((res, rej) => {
      const fr = new FileReader();
      fr.onload = () => res(fr.result);
      fr.onerror = () => rej(new Error('读取失败'));
      fr.readAsDataURL(f);
    });
    await setImage(kind, dataUrl, f.name);
  };
  picker.click();
}

async function setImage(kind, dataUrl, name) {
  const info = await analyzeImage(dataUrl);
  if (kind === 'wallpaper') {
    state.images.wallpaper = dataUrl;
    state.wallpaperPath = name || '';
    state.seeds.wallpaper = info?.seed || null;
    state.sizes.wallpaper = info ? { w: info.w, h: info.h } : null;
    state.savedImages.wallpaper = await compressImage(dataUrl);
    applyWallpaper();
  } else {
    const i = Number(kind);
    state.images.cards[i] = dataUrl;
    state.cardPaths[i] = name || '';
    state.seeds.cards[i] = info?.seed || null;
    state.sizes.cards[i] = info ? { w: info.w, h: info.h } : null;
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
  state.tab = tab;
  $$('.view').forEach(v => v.classList.toggle('is-active', v.id === `view-${tab}`));
  $$('.dock-item').forEach(b => b.classList.toggle('is-active', b.dataset.tab === tab));
  $$('.view').forEach(v => { if (v.id === `view-${tab}`) { v.style.animation = 'none'; void v.offsetWidth; v.style.animation = ''; } });
  $('.views').scrollTop = 0;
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
  const {
    files, running, images, sizes, seeds, seedHex,
    defaultWall, _lastOut, _wallKey, _wallUrl, // 运行时缓存/大字符串，不入 settings.json
    ...persist
  } = state;
  return persist;
}

function save() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(async () => {
    if (!api) return;
    try { await api.saveSettings(snapshot()); } catch (e) { /* ignore */ }
  }, 300);
}

async function loadSettings() {
  const q = new URLSearchParams(location.search);
  if (api) {
    try {
      const s = await api.loadSettings();
      if (s && typeof s === 'object') {
        Object.assign(state, structuredClone(DEFAULTS), s);
        // 手改坏/旧版 settings 的兜底校验
        if (!THEMES.some(t => t.id === state.theme)) state.theme = DEFAULTS.theme;
        if (!['none', 'frosted', 'liquid'].includes(state.glass)) state.glass = DEFAULTS.glass;
        if (!['fast', 'auto'].includes(state.mode)) state.mode = DEFAULTS.mode;
        if (!['flac', 'wav'].includes(state.format)) state.format = DEFAULTS.format;
        state.fast = { ...DEFAULTS.fast, ...(s.fast && typeof s.fast === 'object' ? s.fast : {}) };
        state.auto = { ...DEFAULTS.auto, ...(s.auto && typeof s.auto === 'object' ? s.auto : {}) };
        state.savedImages = { wallpaper: '', cards: ['', '', '', ''], ...(s.savedImages && typeof s.savedImages === 'object' ? s.savedImages : {}) };
        if (!Array.isArray(state.savedImages.cards) || state.savedImages.cards.length !== 4) state.savedImages.cards = ['', '', '', ''];
        if (!Array.isArray(state.cardPaths) || state.cardPaths.length !== 4) state.cardPaths = ['', '', '', ''];
        state.seeds = { wallpaper: null, cards: [null, null, null, null] };
        state.sizes = { wallpaper: null, cards: [null, null, null, null] };
        if (!Array.isArray(state.manualFiles)) state.manualFiles = [];
        if (typeof state.selectedPath !== 'string') state.selectedPath = '';
      }
      if (!state.indir) state.indir = await api.home();
    } catch (e) { /* defaults */ }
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
    try { state.files = (await api.listAudio(state.indir)).map(p => ({ path: p, name: p.split(/[\\/]/).pop() })); } catch (e) { state.files = []; }
    if (!state.batch) {
      for (const p of state.manualFiles) {
        if (!state.files.some(f => f.path === p)) state.files.push({ path: p, name: p.split(/[\\/]/).pop() });
      }
    }
    state.selected = pickSelectedIndex(state.files, state.selectedPath);
    state.selectedPath = state.selected != null ? state.files[state.selected].path : '';
  } else {
    // preview params
    for (const k of ['theme', 'glass', 'mode', 'format', 'tab']) if (q.has(k)) state[k] = q.get(k);
    if (q.has('monet')) state.monet = q.get('monet') !== '0';
    if (q.has('alpha')) state.cardAlpha = Number(q.get('alpha'));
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
function bindDnD() {
  if (api && api.onDrop) {
    api.onDrop(async (info) => {
      document.body.classList.remove('dragging');
      if (!info) return;
      if (state.running) { toast('正在运行，完成后再拖入'); return; }
      try {
        if (info.dir) {
          state.indir = info.dir;
          $('#indir').value = state.indir;
          await refreshFiles(true);
          toast(`已切换音源文件夹：${state.files.length} 首`);
          if (info.files && info.files.length) toast(`已切换文件夹（拖入的 ${info.files.length} 个文件未加入）`);
        } else if (info.files && info.files.length) {
          let added = 0;
          for (const p of info.files) {
            if (!state.files.some((f) => f.path === p)) {
              state.files.push({ path: p, name: p.split(/[\\/]/).pop() });
              if (!Array.isArray(state.manualFiles)) state.manualFiles = [];
              if (!state.manualFiles.includes(p)) state.manualFiles.push(p);
              added++;
            }
          }
          if (state.selected == null && state.files.length) {
            state.selected = 0;
            state.selectedPath = state.files[0].path;
          }
          if (state.batch) { state.batch = false; renderSettingsControls(); }
          renderFiles();
          save();
          toast(added ? `已添加 ${added} 首` : '这些文件已在列表里');
        } else if (info.image) {
          const data = await api.imageDataUrl(info.image);
          if (data) await setImage('wallpaper', data, info.image);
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
  setupSpringVars();
  bindPointerShine();

  await loadSettings();

  renderThemeGrid();
  renderSettingsControls();
  applyWallpaper();
  applyTheme();
  applyCardImages();

  syncAllParams();
  bindSwitches();
  bindSettings();
  bindDnD();
  bindRunEvents();
  initStagger();

  setMode(state.mode);
  renderFiles();
  updateRunButton();

  // topbar fields
  $('#indir').value = state.indir || '';
  $('#outdir').value = state.outdir || '';
  if (state.outdir) $('#btn-outdir').textContent = `输出：${state.outdir.split('/').pop() || state.outdir}`;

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
    if (api) { try { api.saveSettings(snapshot()); } catch (e) { /* ignore */ } }
  });

}

init();
