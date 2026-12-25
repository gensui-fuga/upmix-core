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
  liquid: 'standard',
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
  fast: { lfeGain: -3, surGain: -3, surDelay: 12, vocal: 2, win: 4096 },
  auto: { vocalCenter: 1, vocalWidth: 0.3, drumCenter: 0.15, otherSurround: 0.6, lfeGain: -3, lfeHz: 150 },
  wallpaperPath: '',
  cardPaths: ['', '', '', ''],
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

/** 应用主题：dataset + Monet 生成的 M3 色板变量 */
function applyTheme() {
  const html = document.documentElement;
  const preset = THEMES.find(t => t.id === state.theme) || THEMES[1];
  const dark = DARK_THEMES.has(state.theme);
  html.dataset.theme = state.theme;
  html.dataset.glass = state.glass;
  html.dataset.liquid = state.liquid;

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
  const glassA = state.glass === 'none' ? 1
    : state.glass === 'frosted' ? 0.84 * a
    : state.liquid === 'ultra' ? 0.72 * a : 0.82 * a;
  root.setProperty('--card-a', glassA.toFixed(3));
  root.setProperty('--dock-a', (state.glass === 'none' ? 0.9 : 0.7).toFixed(2));
  root.setProperty('--lens-tint-a', (state.glass === 'liquid' ? (state.liquid === 'ultra' ? 0.56 : 0.66) * a + 0.06 : 0.5).toFixed(3));

  // motion
  root.setProperty('--motion', state.reduceMotion ? '0.01' : String(state.speed));
  html.classList.toggle('reduce-motion', state.reduceMotion);

  // seed readout
  $('#seed-hex').textContent = state.seedHex.toUpperCase();
  $('#seed-dot').style.background = state.seedHex;
  $('#monet-state').textContent = state.monet ? (effectiveSeed() ? '来自图片' : '默认') : '已关闭';
  // quick theme button icon
  $('#btn-quick-theme').innerHTML = `<span class="ms">${ICONS[dark ? 'light_mode' : 'dark_mode']}</span>`;
}

// ---------------------------------------------------------------------------
// Wallpaper / card images
// ---------------------------------------------------------------------------
function applyWallpaper() {
  const wp = state.images.wallpaper;
  const el = $('#wallpaper');
  if (wp) {
    el.style.backgroundImage = `url("${wp}")`;
    el.style.backgroundSize = 'cover';
    el.style.backgroundPosition = 'center';
  } else {
    el.style.backgroundImage = '';
    el.style.backgroundSize = '';
    el.style.backgroundPosition = '';
  }
  $('#wallpaper-name').textContent = state.wallpaperPath ? state.wallpaperPath.split('/').pop() : (wp ? '自定义图片' : '渐变（默认）');
  updateThumb('wallpaper', wp);
}

function updateThumb(kind, url) {
  const el = kind === 'wallpaper' ? $('#thumb-wallpaper') : $(`#thumb-card-${kind}`);
  if (!el) return;
  el.style.backgroundImage = url ? `url("${url}")` : '';
  const nameEl = kind === 'wallpaper' ? $('#wallpaper-name') : $(`#card-name-${kind}`);
  if (kind !== 'wallpaper' && nameEl) nameEl.textContent = url ? (state.cardPaths[kind].split('/').pop() || '自定义图片') : '未设置';
  if (kind === 'wallpaper' && nameEl) nameEl.textContent = url ? (state.wallpaperPath ? state.wallpaperPath.split('/').pop() : '自定义图片') : '渐变（默认）';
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
// Liquid lens layers (mirror of wallpaper with SVG displacement refraction)
// ---------------------------------------------------------------------------
function coverSize(iw, ih, vw, vh) {
  const s = Math.max(vw / iw, vh / ih);
  return { w: iw * s, h: ih * s };
}

function lensLayerFor(card) {
  let lens = card.querySelector(':scope > .lens');
  if (!lens) {
    lens = document.createElement('div');
    lens.className = 'lens';
    lens.innerHTML = '<div class="lens-bg"></div><div class="lens-tint"></div><div class="lens-top"></div>';
    card.prepend(lens);
  }
  return lens;
}

function applyGlassLayers() {
  CARD_IDS.forEach((id, i) => {
    const card = document.getElementById(id);
    if (!card) return;
    const img = state.images.cards[i];
    const wall = state.images.wallpaper;
    const wantLens = state.glass === 'liquid' && (img || wall);
    card.classList.toggle('has-lens', wantLens);
    card.classList.toggle('fallback-blur', state.glass === 'liquid' && !wantLens);
    if (wantLens) {
      const lens = lensLayerFor(card);
      const bg = lens.querySelector('.lens-bg');
      bg.style.backgroundImage = `url("${img || wall}")`;
    }
  });
  updateLenses();
}

let lensRaf = 0;
function scheduleLenses() {
  if (lensRaf) return;
  lensRaf = requestAnimationFrame(() => { lensRaf = 0; updateLenses(); });
}

function updateLenses() {
  const vw = window.innerWidth, vh = window.innerHeight;
  CARD_IDS.forEach((id, i) => {
    const card = document.getElementById(id);
    if (!card || !card.classList.contains('has-lens')) return;
    const lens = card.querySelector(':scope > .lens');
    if (!lens) return;
    const bg = lens.querySelector('.lens-bg');
    const img = state.images.cards[i];
    if (img) {
      // 卡片自己的图片：铺满卡片（cover），不随滚动移动
      bg.style.backgroundSize = 'cover';
      bg.style.backgroundPosition = 'center';
      bg.style.backgroundPositionX = '50%';
      return;
    }
    const w = state.sizes.wallpaper;
    if (!w) return;
    const r = card.getBoundingClientRect();
    const cs = coverSize(w.w, w.h, vw, vh);
    const offX = (vw - cs.w) / 2, offY = (vh - cs.h) / 2;
    // lens 覆盖卡片 border-box（inset:-1px），左上角在 r.left-1, r.top-1
    bg.style.backgroundSize = `${cs.w}px ${cs.h}px`;
    bg.style.backgroundPosition = `${offX - (r.left - 1)}px ${offY - (r.top - 1)}px`;
  });
}

// SVG filter defs（lens displacement map 由 canvas 生成）
function buildLensMap(strength) {
  const n = 256;
  const c = document.createElement('canvas');
  c.width = n; c.height = n;
  const ctx = c.getContext('2d');
  const im = ctx.createImageData(n, n);
  for (let y = 0; y < n; y++) {
    for (let x = 0; x < n; x++) {
      const nx = (x / (n - 1)) * 2 - 1;
      const ny = (y / (n - 1)) * 2 - 1;
      const r = Math.hypot(nx, ny);
      const edge = Math.max(0, Math.min(1, (r - 0.42) / 0.58));
      const k = edge * edge * strength;
      let dx = 0, dy = 0;
      const rr = Math.max(r, 1e-6);
      // bevel 采样朝向边缘（向内收）→ 形成透镜放大
      dx = -(nx / rr) * k;
      dy = -(ny / rr) * k;
      const R = Math.max(0, Math.min(255, 128 + dx * 127));
      const G = Math.max(0, Math.min(255, 128 + dy * 127));
      const B = 128;
      const o = (y * n + x) * 4;
      im.data[o] = R; im.data[o + 1] = G; im.data[o + 2] = B; im.data[o + 3] = 255;
    }
  }
  ctx.putImageData(im, 0, 0);
  return c.toDataURL('image/png');
}

function installSvgFilters() {
  const map = buildLensMap(1);
  const mapStrong = buildLensMap(1);
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('width', '0'); svg.setAttribute('height', '0');
  svg.style.position = 'absolute'; svg.setAttribute('aria-hidden', 'true');
  svg.innerHTML = `<defs>
    <filter id="liquid-refraction" x="-2%" y="-2%" width="104%" height="104%" color-interpolation-filters="sRGB">
      <feImage href="${map}" preserveAspectRatio="none" result="map"/>
      <feDisplacementMap in="SourceGraphic" in2="map" scale="26" xChannelSelector="R" yChannelSelector="G" result="disp"/>
      <feGaussianBlur in="disp" stdDeviation="0.6"/>
    </filter>
    <filter id="liquid-refraction-strong" x="-2%" y="-2%" width="104%" height="104%" color-interpolation-filters="sRGB">
      <feImage href="${mapStrong}" preserveAspectRatio="none" result="map"/>
      <feDisplacementMap in="SourceGraphic" in2="map" scale="44" xChannelSelector="R" yChannelSelector="G" result="disp"/>
      <feGaussianBlur in="disp" stdDeviation="1.1"/>
    </filter>
  </defs>`;
  document.body.appendChild(svg);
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
      if (state.running) return;
      state.selected = i;
      if (state.batch) state.batch = false;
      renderFiles();
      save();
    });
    list.appendChild(row);
  });
  if (state.batch) {
    const k = document.createElement('div');
    k.className = 'file-row sel';
    k.innerHTML = `<span class="ms">${ICONS.check}</span><span class="fname">批量：处理全部 ${fmtCount(state.files.length)}</span>`;
    list.prepend(k);
  }
  updateRunButton();
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

async function refreshFiles(silent = true) {
  if (api) {
    try {
      const files = await api.listAudio(state.indir || await api.home());
      state.files = files.map(p => ({ path: p, name: p.split(/[\\/]/).pop() }));
      if (state.selected == null || state.selected >= state.files.length) state.selected = state.files.length ? 0 : null;
      renderFiles();
      if (!silent) toast(`找到 ${state.files.length} 首`);
    } catch (e) {
      state.files = [];
      renderFiles();
      toast('读取文件夹失败：' + e.message);
    }
  } else {
    state.files = SAMPLE_FILES.slice();
    state.selected = 0;
    renderFiles();
  }
}

// ---------------------------------------------------------------------------
// Run button / progress
// ---------------------------------------------------------------------------
function canStart() {
  if (state.running) return true;
  if (!state.files.length) return false;
  return state.batch || (state.selected != null && state.selected < state.files.length);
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
    if (!state.files.length) setStatus('选择一首歌，然后开始。', '');
    else if (state.batch) setStatus(`已选 ${state.files.length} 首（批量）· ${state.mode === 'fast' ? '快速 STFT' : '自动分离 Demucs'}`, '');
    else if (sel) setStatus(`已选：${sel.name} · ${state.mode === 'fast' ? '快速 STFT' : '自动分离 Demucs'}`, '');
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
  state._setupProgress = true;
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
      if (ev.code === 0) {
        prog.querySelector('#progress-fill').style.width = '100%';
        setStatus(ev.message || '完成。', 'ok');
        setTimeout(() => { prog.hidden = true; prog.querySelector('#progress-fill').style.width = '0%'; }, 1500);
      } else {
        prog.hidden = true;
        setStatus('失败：' + (ev.message || `upmix-core 退出码 ${ev.code}`), 'err');
      }
    } else if (ev.type === 'error') {
      state.running = false;
      $('#progress').hidden = true;
      updateRunButton();
      setStatus('失败：' + ev.message, 'err');
    }
  });
}

// ---------------------------------------------------------------------------
// Params / controls wiring
// ---------------------------------------------------------------------------
function setMode(mode) {
  state.mode = mode;
  $$('#seg-mode button').forEach(b => b.classList.toggle('on', b.dataset.mode === mode));
  $('#params-fast').hidden = mode !== 'fast';
  $('#params-auto').hidden = mode !== 'auto';
  $('#mode-hint').textContent = mode === 'fast'
    ? '秒级完成 · 相位/相关性估计，人声居中、环绕包围感'
    : '分离出 vocals / drums / bass / other 四轨再路由，质量更好；首次运行需准备模型';
  $('#param-hint').textContent = mode === 'fast'
    ? '快速模式：STFT 窗口越大越平滑（延迟也越高）；负 dB 为衰减。'
    : '自动模式：路由在分离之后生效；内置引擎不缓存 stems（想复用可把 stems 保留下来）。';
  updateRunButton();
  save();
  updateSegmented();
}

function bindRange(id, get, set, fmt) {
  const input = $(`#${id}`);
  if (!input) return;
  const sync = () => {
    const v = Number(input.value);
    const min = Number(input.min), max = Number(input.max);
    input.style.setProperty('--fill', `${((v - min) / (max - min)) * 100}%`);
    const out = $(`#v-${id.replace(/^[pa]-/, '')}`) || $(`#v${id.replace(/^[pa]/, '')}`) || $(`#${id.replace(/^p-/, 'v-').replace(/^a-/, 'va-').replace(/^a-/, 'va-')}`);
    const label = document.getElementById(id === 'p-lfe-gain' ? 'v-lfe-gain' : id === 'p-sur-gain' ? 'v-sur-gain' : id === 'p-sur-delay' ? 'v-sur-delay' : id === 'p-vocal' ? 'v-vocal' : 'va-' + id.slice(2));
    if (label) label.textContent = fmt(v);
  };
  input.value = get();
  sync();
  input.addEventListener('input', () => {
    set(Number(input.value));
    sync();
    save();
  });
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
    'sw-batch': { get: () => state.batch, set: v => { state.batch = v; renderFiles(); } },
    'sw-keep-stems': { get: () => state.keepStems, set: v => { state.keepStems = v; } },
    'sw-monet': { get: () => state.monet, set: v => { state.monet = v; applyTheme(); } },
    'sw-reduce': { get: () => state.reduceMotion, set: v => { state.reduceMotion = v; applyTheme(); } },
  };
  Object.entries(toggles).forEach(([id, t]) => {
    const el = document.getElementById(id);
    const sync = () => el.classList.toggle('on', !!t.get());
    sync();
    el._sync = sync;
    el.addEventListener('click', () => { t.set(!t.get()); sync(); save(); });
    el.addEventListener('keydown', (e) => { if (e.key === ' ' || e.key === 'Enter') { e.preventDefault(); el.click(); } });
  });
  state._syncSwitches = () => Object.values(toggles).forEach?.(() => {});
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
  $$('#liquid-extra button').forEach(b => b.classList.toggle('on', b.dataset.liquid === state.liquid));
  $('#liquid-extra').classList.toggle('hide', state.glass !== 'liquid');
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
  $$('#liquid-extra button').forEach(b => b.addEventListener('click', () => {
    state.liquid = b.dataset.liquid;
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
  $('#indir').addEventListener('change', (e) => { state.indir = e.target.value.trim(); refreshFiles(false); save(); });
  $('#indir').addEventListener('keydown', (e) => { if (e.key === 'Enter') e.target.blur(); });
  $('#outdir').addEventListener('change', (e) => { state.outdir = e.target.value.trim(); $('#btn-outdir').textContent = state.outdir ? `输出：${state.outdir.split('/').pop() || state.outdir}` : '输出：源文件旁'; save(); });
  $('#btn-pick-folder').addEventListener('click', pickFolder);
  $('#btn-pick-files').addEventListener('click', pickFiles);
  $('#btn-pick-outdir').addEventListener('click', pickOutFolder);
  $('#btn-rescan').addEventListener('click', () => refreshFiles(false));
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
  if (!api) { toast('预览模式无法选择文件'); return; }
  try {
    const paths = await api.pickFiles();
    if (!paths || !paths.length) return;
    let added = 0;
    for (const p of paths) {
      if (!state.files.some((f) => f.path === p)) {
        state.files.push({ path: p, name: p.split(/[\\/]/).pop() });
        added++;
      }
    }
    if (state.selected == null && state.files.length) state.selected = 0;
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
    applyWallpaper();
  } else {
    const i = Number(kind);
    state.images.cards[i] = dataUrl;
    state.cardPaths[i] = name || '';
    state.seeds.cards[i] = info?.seed || null;
    state.sizes.cards[i] = info ? { w: info.w, h: info.h } : null;
    updateThumb(i, dataUrl);
    applyCardImages();
  }
  applyTheme();
  save();
}

function clearImage(kind) {
  if (kind === 'wallpaper') {
    state.images.wallpaper = null; state.wallpaperPath = ''; state.seeds.wallpaper = null; state.sizes.wallpaper = null;
    applyWallpaper();
  } else {
    const i = Number(kind);
    state.images.cards[i] = null; state.cardPaths[i] = ''; state.seeds.cards[i] = null; state.sizes.cards[i] = null;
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
  const { files, running, images, sizes, seeds, seedHex, _syncSwitches, _setupProgress, ...persist } = state;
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
      if (s) Object.assign(state, { ...DEFAULTS, ...s });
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
    try { state.files = (await api.listAudio(state.indir)).map(p => ({ path: p, name: p.split(/[\\/]/).pop() })); } catch (e) { state.files = []; }
  } else {
    // preview params
    for (const k of ['theme', 'glass', 'liquid', 'mode', 'format', 'tab']) if (q.has(k)) state[k] = q.get(k);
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
      try {
        if (info.dir) {
          state.indir = info.dir;
          $('#indir').value = state.indir;
          await refreshFiles(true);
          toast(`已切换音源文件夹：${state.files.length} 首`);
        } else if (info.files && info.files.length) {
          for (const p of info.files) {
            if (!state.files.some((f) => f.path === p)) {
              state.files.push({ path: p, name: p.split(/[\\/]/).pop() });
            }
          }
          if (state.selected == null && state.files.length) state.selected = 0;
          renderFiles();
          save();
          toast(`已添加 ${info.files.length} 首`);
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
  installSvgFilters();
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
  window.addEventListener('resize', () => { scheduleLenses(); moveDockIndicator(); });
  $('.views').addEventListener('scroll', scheduleLenses, { passive: true });
  document.fonts.ready.then(() => { scheduleLenses(); moveDockIndicator(); updateSegmented(); });
  setTimeout(() => { scheduleLenses(); moveDockIndicator(); }, 250);
  // 快捷键：Ctrl+1/2/3 切页
  window.addEventListener('keydown', (e) => {
    if (e.ctrlKey && ['1', '2', '3'].includes(e.key)) {
      e.preventDefault();
      switchTab(['mix', 'tutorial', 'settings'][Number(e.key) - 1]);
    }
  });

  // re-render file list when batch toggles from switch
  const swBatch = $('#sw-batch');
  if (swBatch) swBatch.addEventListener('click', () => setTimeout(renderFiles, 0));
  const swKeep = $('#sw-keep-stems');
  if (swKeep) swKeep.addEventListener('click', () => setTimeout(renderSettingsControls, 0));
  const swMonet = $('#sw-monet');
  if (swMonet) swMonet.addEventListener('click', () => setTimeout(() => renderSettingsControls(), 0));
  const swReduce = $('#sw-reduce');
  if (swReduce) swReduce.addEventListener('click', () => setTimeout(() => renderSettingsControls(), 0));
}

init();
