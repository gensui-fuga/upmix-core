//! Shared application UI (desktop). Tabs: Mix / Tutorial / Settings.

use eframe::egui;
use egui::RichText;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Instant;

use upmix_core::{UpmixConfig, Upmixer};

use crate::picker::{PickAction, PickOutcome, PickTarget, Picker};
use crate::theme::{self, Theme};

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Mix,
    Tutorial,
    Settings,
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Fast,
    Auto,
}

/// 玻璃材质——照着 FlClash 的液态玻璃开关 + 毛玻璃味做的四档。
/// 无 = 不透明平面；毛玻璃 = 半透明 + 背景模糊感（无高光）；液态玻璃 = 再加
/// 顶部高光 + 边缘亮线 + 悬浮阴影；极致 = 更通透 + 一层顶部柔光。
#[derive(PartialEq, Clone, Copy)]
enum GlassMode {
    None,
    Frosted,
    Liquid,
    Ultra,
}

impl GlassMode {
    fn id(self) -> &'static str {
        match self {
            GlassMode::None => "none",
            GlassMode::Frosted => "frosted",
            GlassMode::Liquid => "liquid",
            GlassMode::Ultra => "ultra",
        }
    }
    fn from_id(s: &str) -> Self {
        match s.trim() {
            "none" => GlassMode::None,
            "frosted" => GlassMode::Frosted,
            "liquid" => GlassMode::Liquid,
            "ultra" => GlassMode::Ultra,
            // 旧配置没有这个键，或旧版 "standard" → 液态玻璃
            _ => GlassMode::Liquid,
        }
    }
}

enum Msg {
    Progress(usize, usize),
    Stage(String),
    /// 不影响主产物、但需要让用户知道的事（例如 stems 没写成）。
    Warn(String),
    Done(Result<PathBuf, String>),
}

pub struct App {
    files: Vec<PathBuf>,
    selected: Option<usize>,
    /// 通过「选择文件…」加入、或命令行传入的文件。它们不一定在 `indir`
    /// 目录里，重新扫描不能被 `scan_dir` 冲掉。
    manual: Vec<PathBuf>,

    mode: Mode,
    tab: Tab,

    theme: Theme,
    theme_idx: usize,
    accent: egui::Color32,

    // fast params
    lfe_gain_db: f32,
    surround_gain_db: f32,
    surround_delay_ms: f32,
    vocal_boost_db: f32,
    win_size: usize,

    // auto params
    keep_stems: bool,
    /// auto 模式的路由参数（对应 core/src/auto.rs 的 StemRouting）。0.5 以来
    /// 这张「参数」卡片只有 keep_stems 一个勾选框，其余全焊死在默认值——
    /// 「参数」名不副实。这里把真正影响听感的六个旋钮摆出来。
    auto_vocal_center: f32,
    auto_vocal_width: f32,
    auto_drum_center: f32,
    auto_other_surround: f32,
    auto_lfe_gain_db: f32,
    auto_lfe_hz: f32,

    // input
    indir: String,

    // output
    outdir: String,
    batch: bool,

    // 推理后端（自动 / CPU / GPU）。改动在下次任务生效，已跑过推理则需重启。
    backend: upmix_core::backend::Backend,
    gpu_device: u32,
    /// 后端能力探测结果的缓存。
    ///
    /// egui 是立即模式：`backend_card` 每帧都会跑。而 `Caps::detect()` 要
    /// read_dir("/sys/class/drm") 再逐卡读 vendor/device 文件——放在每帧就是
    /// 每秒几十次目录扫描。这些信息（编进来的 feature、显卡列表、驱动在不在）
    /// 运行期不会变，探一次存着就够。用户在设置页点"重新探测"才刷新。
    caps: upmix_core::backend::Caps,

    // wallpaper
    wallpaper: Option<egui::TextureHandle>,
    wallpaper_path: String,
    wallpaper_msg: Option<String>,
    /// 材质卡片的透明度 0.0–1.0（仅对有材质层的主题生效）。
    card_alpha: f32,
    /// 玻璃材质：无 / 毛玻璃 / 液态玻璃 / 极致。
    glass: GlassMode,
    /// 莫奈取色：开启后壁纸/卡片图片的种子色决定强调色。
    monet: bool,
    /// 从当前壁纸里取出的种子色。
    wallpaper_seed: Option<egui::Color32>,
    /// 四张卡片（0 音源 / 1 模式 / 2 参数 / 3 运行）的自定义图片路径。
    card_img_paths: [String; 4],
    /// 四张卡片图片加载后的纹理。
    card_imgs: [Option<egui::TextureHandle>; 4],
    /// 上一次尝试加载的路径（避免每帧重试）。
    card_img_loaded: [String; 4],
    /// 卡片图加载失败原因（设置页显示）。
    card_img_err: [Option<String>; 4],
    /// 卡片图片里取出的种子色（Monet 来源之一）。
    card_seed: Option<egui::Color32>,
    /// 本轮运行里不影响成功与否的警告（结束后并入状态文字）。
    warnings: Vec<String>,
    /// 上次已写入配置的组合，避免每帧落盘。
    last_saved: Option<(String, [u8; 4], u8, u8, bool, [String; 4])>,
    /// 应用内文件 / 目录选择器。`Some` 时弹窗（不调外部文件管理器）。
    picker: Option<crate::picker::Picker>,

    status: String,
    status_ok: Option<bool>,
    progress: f32,
    indeterminate: bool,
    running: bool,
    rx: Option<Receiver<Msg>>,
    started: Option<Instant>,
}

impl App {
    pub fn new(initial: Option<PathBuf>) -> Self {
        let indir = default_music_dir();
        let mut files = scan_dir(&indir);
        let mut selected = None;
        let mut manual = Vec::new();
        if let Some(p) = &initial {
            if !files.contains(p) {
                files.insert(0, p.clone());
            }
            selected = files.iter().position(|f| f == p);
            manual.push(p.clone());
        }
        let theme = theme::washi();
        let card_alpha = theme.card.to_srgba_unmultiplied()[3] as f32 / 255.0;
        let mut app = Self {
            files,
            selected,
            manual,
            mode: Mode::Fast,
            tab: Tab::Mix,
            accent: theme.accent,
            theme,
            theme_idx: 0,
            lfe_gain_db: -3.0,
            surround_gain_db: -3.0,
            surround_delay_ms: 12.0,
            vocal_boost_db: 2.0,
            win_size: 4096,
            keep_stems: false,
            // 与 StemRouting::default() 逐项对齐（core/src/auto.rs），别猜。
            auto_vocal_center: 1.0,
            auto_vocal_width: 0.30,
            auto_drum_center: 0.15,
            auto_other_surround: 0.60,
            auto_lfe_gain_db: -3.0,
            auto_lfe_hz: 150.0,
            indir,
            outdir: String::new(),
            batch: false,
            backend: upmix_core::backend::Backend::Auto,
            gpu_device: 0,
            caps: upmix_core::backend::Caps::detect(),
            wallpaper: None,
            wallpaper_path: String::new(),
            wallpaper_msg: None,
            card_alpha,
            glass: GlassMode::Liquid,
            monet: true,
            wallpaper_seed: None,
            card_img_paths: std::array::from_fn(|_| String::new()),
            card_imgs: std::array::from_fn(|_| None),
            card_img_loaded: std::array::from_fn(|_| String::new()),
            card_img_err: std::array::from_fn(|_| None),
            card_seed: None,
            warnings: Vec::new(),
            last_saved: None,
            picker: None,
            status: "选择一首歌，然后开始。".into(),
            status_ok: None,
            progress: 0.0,
            indeterminate: false,
            running: false,
            rx: None,
            started: None,
        };
        // 读上次的主题 / 强调色 / 透明度。
        if let Some((id, accent, alpha, glass, monet, paths)) = load_config() {
            app.set_theme_by_id(&id);
            if let Some(a) = accent {
                app.accent = egui::Color32::from_rgba_unmultiplied(a[0], a[1], a[2], a[3]);
            }
            if let Some(v) = alpha {
                app.card_alpha = v.clamp(0.0, 1.0);
            }
            app.glass = GlassMode::from_id(&glass);
            app.monet = monet;
            app.card_img_paths = paths.clone();
            app.last_saved = Some((
                id,
                app.accent.to_srgba_unmultiplied(),
                (app.card_alpha * 255.0) as u8,
                app.glass as u8,
                app.monet,
                paths,
            ));
        }
        app
    }

    /// 重新扫描 `indir`，并把手动加入的文件并回来；当前选中项按路径保留。
    ///
    /// 以前每次扫描都会 `selected = None`，而「选择文件…」加进来的文件在
    /// 下一次扫描就被 `scan_dir` 的结果覆盖没了 —— 用户刚选好要转的歌，
    /// 跑完一轮或点一下扫描，列表里就找不到了。
    fn rescan(&mut self) {
        let prev = self.selected.and_then(|i| self.files.get(i).cloned());
        let mut files = scan_dir(&self.indir);
        for m in &self.manual {
            if m.exists() && !files.contains(m) {
                files.push(m.clone());
            }
        }
        files.sort();
        files.dedup();
        self.files = files;
        self.selected = prev.and_then(|p| self.files.iter().position(|f| *f == p));
    }

    /// 加载/刷新四张卡片的自定义背景图（路径变了才重新解码），并把第一张卡片
    /// 图片的种子色并入莫奈取色。
    fn sync_card_images(&mut self, ctx: &egui::Context) {
        let mut new_seed = false;
        for i in 0..4 {
            let p = self.card_img_paths[i].trim().to_string();
            if self.card_img_loaded[i] == p {
                continue;
            }
            self.card_img_loaded[i] = p.clone();
            if p.is_empty() {
                self.card_imgs[i] = None;
                self.card_img_err[i] = None;
                continue;
            }
            match theme::load_card_image(ctx, &expand(&p)) {
                Ok((tex, seed)) => {
                    self.card_imgs[i] = Some(tex);
                    self.card_img_err[i] = None;
                    if self.card_seed.is_none() {
                        self.card_seed = Some(seed);
                        new_seed = true;
                    }
                }
                Err(e) => {
                    self.card_imgs[i] = None;
                    self.card_img_err[i] = Some(e);
                }
            }
        }
        if new_seed && self.monet {
            if let Some(s) = self.card_seed {
                self.accent = theme::monet_accent(s, self.theme.dark);
            }
        }
    }

    fn fast_config(&self) -> UpmixConfig {
        UpmixConfig {
            win_size: self.win_size,
            lfe_gain_db: self.lfe_gain_db as f64,
            surround_gain_db: self.surround_gain_db as f64,
            surround_delay_ms: self.surround_delay_ms as f64,
            vocal_boost_db: self.vocal_boost_db as f64,
            ..Default::default()
        }
    }

    fn start(&mut self) {
        let inputs: Vec<PathBuf> = if self.batch {
            self.files.clone()
        } else {
            match self.selected {
                Some(i) => vec![self.files[i].clone()],
                None => {
                    self.status = "先选择一首歌。".into();
                    self.status_ok = Some(false);
                    return;
                }
            }
        };
        if inputs.is_empty() {
            self.status = "没有可处理的文件。".into();
            self.status_ok = Some(false);
            return;
        }
        let outdir = self.outdir.trim().to_string();
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.running = true;
        self.progress = 0.0;
        self.status_ok = None;
        self.warnings.clear();
        self.started = Some(Instant::now());

        match self.mode {
            Mode::Fast => {
                let cfg = self.fast_config();
                self.indeterminate = false;
                self.status = format!("快速重混 {} 个文件…", inputs.len());
                std::thread::spawn(move || {
                    let res = run_batch_fast(&inputs, &outdir, cfg, tx.clone());
                    let _ = tx.send(Msg::Done(res));
                });
            }
            Mode::Auto => {
                let keep = self.keep_stems;
                // StemRouting 从界面值组装。lfe_hz 用 clamp 不用 slider 范围
                // 兜底：字段是 f32，手输不会发生，但 mode 切换等路径仍可能
                // 带进来极端值，route() 对 0/负分频没有定义。
                let routing = upmix_core::auto::StemRouting {
                    vocal_center: self.auto_vocal_center as f64,
                    vocal_width: self.auto_vocal_width as f64,
                    drum_center: self.auto_drum_center as f64,
                    other_surround: self.auto_other_surround as f64,
                    lfe_gain_db: self.auto_lfe_gain_db as f64,
                    lfe_hz: self.auto_lfe_hz.clamp(20.0, 500.0) as f64,
                    ..Default::default()
                };
                self.indeterminate = true;
                self.status = format!("自动分离 {} 个文件（Demucs，较慢）…", inputs.len());
                std::thread::spawn(move || {
                    let res = run_batch_auto(&inputs, &outdir, keep, routing, tx.clone());
                    let _ = tx.send(Msg::Done(res));
                });
            }
        }
    }

    fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut done = None;
        // 必须区分 Empty 和 Disconnected。worker 线程一旦 panic，tx 被 drop，
        // try_recv 返回 Disconnected；旧代码用 `while let Ok(..)` 把两种情况
        // 一起吞掉，done 永远是 None、running 永远是 true —— 进度条冻住、
        // 「开始重混」永久置灰，除了重启程序没有任何恢复路径。
        let mut worker_died = false;
        loop {
            match rx.try_recv() {
                Ok(Msg::Progress(a, b)) => {
                    self.progress = if b > 0 { a as f32 / b as f32 } else { 0.0 };
                    self.indeterminate = false;
                }
                Ok(Msg::Stage(s)) => {
                    self.status = s;
                    // 阶段文字不是成功/失败结论，别继承上一轮的颜色。
                    self.status_ok = None;
                }
                Ok(Msg::Warn(s)) => self.warnings.push(s),
                Ok(Msg::Done(r)) => done = Some(r),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    worker_died = true;
                    break;
                }
            }
        }
        if worker_died && done.is_none() {
            // worker 崩了且没来得及发 Done。这里必须把界面解锁并给出可读说明，
            // 不能让用户对着一个永远不动的进度条。
            self.running = false;
            self.rx = None;
            self.indeterminate = false;
            self.progress = 0.0;
            self.started = None;
            self.status =
                "后台线程异常退出（多半是处理某个文件时 panic）。本次任务已中止，\
                 可以直接重新开始；先单独试那个可疑文件更容易定位。"
                    .to_string();
            self.status_ok = Some(false);
            return;
        }
        if let Some(r) = done {
            self.running = false;
            self.rx = None;
            self.progress = 1.0;
            let secs = self
                .started
                .take()
                .map(|s| s.elapsed().as_secs_f32())
                .unwrap_or(0.0);
            match r {
                Ok(p) => {
                    self.status = format!("完成 · {secs:.1}s → {}", p.display());
                    if self.mode == Mode::Auto && self.keep_stems {
                        self.status.push_str(&format!(
                            " · stems 在 {}",
                            stems_cache_dir().display()
                        ));
                    }
                    self.status_ok = Some(true);
                }
                Err(e) if e.starts_with("完成 ") => {
                    // 批量里有文件被跳过，但其余成功了——别把整批说成"失败"，
                    // 也别标成绿色让它看起来一切正常。
                    self.status = format!("{e} · {secs:.1}s");
                    if self.mode == Mode::Auto && self.keep_stems {
                        self.status.push_str(&format!(
                            " · stems 在 {}",
                            stems_cache_dir().display()
                        ));
                    }
                    self.status_ok = Some(false);
                }
                Err(e) => {
                    // 「全部失败：…」不再套一层「失败：」，并统一带耗时。
                    let text = if e.starts_with("全部失败") {
                        e
                    } else {
                        format!("失败：{e}")
                    };
                    self.status = format!("{text} · {secs:.1}s");
                    self.status_ok = Some(false);
                }
            }
            if !self.warnings.is_empty() {
                self.status
                    .push_str(&format!("；警告：{}", self.warnings.join("；")));
                self.warnings.clear();
            }
            // 重扫但保留选中与手动加入的文件。旧代码在这里 `selected = None`
            // 且直接用 scan_dir 覆盖 files：手动选进来的歌一跑完就消失了。
            self.rescan();
        }
    }

    fn match_selected(&self) -> bool {
        if self.batch {
            return !self.files.is_empty();
        }
        self.files
            .iter()
            .enumerate()
            .any(|(i, f)| self.selected == Some(i) && f.exists())
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll();
        self.sync_card_images(ui.ctx());
        if self.running {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(80));
        }
        // 液态玻璃档位写入主题：Card::show / layered() 用它决定是否叠高光与半透明。
        self.theme.glass = self.glass as u8;
        // 透明度可调：保留卡片原色（霓虹是紫的），只改 alpha。
        // 玻璃档位再把 alpha 压一档（标准 0.92 / 极致 0.78）；「无」= 预设值。
        if self.theme.layered() || self.glass != GlassMode::None {
            let [r, g, b, _] = self.theme.card.to_srgba_unmultiplied();
            let glass_f = match self.glass {
            GlassMode::None => 1.0,
            GlassMode::Frosted => 0.82,
            GlassMode::Liquid => 0.88,
            GlassMode::Ultra => 0.76,
            };
            let a = (self.card_alpha.clamp(0.0, 1.0) * glass_f * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            self.theme.card = egui::Color32::from_rgba_unmultiplied(r, g, b, a);
        }
        theme::apply(ui.ctx(), &self.theme, self.accent);
        match self.wallpaper.clone() {
            Some(tex) => theme::paint_wallpaper(ui, &self.theme, &tex),
            None => theme::paint_backdrop(ui, &self.theme),
        }

        // 拖进窗口：音频文件 → 加入列表并选中；目录 → 设为音源目录；
        // 其他（图片等）→ 壁纸。旧代码把任何拖入的文件都当壁纸，拖一首歌
        // 进来只会得到「加载失败：打不开图片」，还得自己回去点选择文件。
        let dropped: Vec<std::path::PathBuf> = ui.ctx().input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        // 运行中忽略拖入：三张卡片已 disable，拖放不能绕过去改音源/状态。
        if !self.running {
            for p in &dropped {
                if p.is_dir() {
                    self.indir = p.to_string_lossy().into_owned();
                    self.manual.clear();
                    self.selected = None;
                    self.rescan();
                    self.status = format!("音源目录：{}（{} 首）", self.indir, self.files.len());
                    self.status_ok = None;
                } else if upmix_core::fileio::is_input_path(p) {
                    if !self.manual.iter().any(|m| m == p) {
                        self.manual.push(p.clone());
                    }
                    self.rescan();
                    if let Some(i) = self.files.iter().position(|f| f == p) {
                        self.selected = Some(i);
                    }
                    self.status = format!("已加入：{}", file_name(p));
                    self.status_ok = None;
                } else {
                    self.set_wallpaper(ui.ctx(), p);
                }
            }
        }

        // 主题 / 强调色 / 透明度一变就存盘，下次启动直接恢复。
        // 但拖动透明度滑块时每一帧的值都不同，逐帧落盘会在一次 3 秒的拖动里写
        // 上百次 ~/.config/upmix-gui/config.txt。所以拖动过程中不写，松手那一帧
        // 签名仍然不同，自然补上一次。
        let sig = (
            self.theme.id.to_string(),
            self.accent.to_srgba_unmultiplied(),
            (self.card_alpha * 255.0) as u8,
            self.glass as u8,
            self.monet,
            self.card_img_paths.clone(),
        );
        let dragging = ui.ctx().input(|i| i.pointer.primary_down());
        if self.last_saved.as_ref() != Some(&sig) && !dragging {
            save_config(
                self.theme.id,
                self.accent,
                self.card_alpha,
                self.glass.id(),
                self.monet,
                &self.card_img_paths,
            );
            self.last_saved = Some(sig);
        }

        // 应用内文件 / 目录选择器（不调外部文件管理器）。见 picker.rs 顶部注释。
        if self.picker.is_some() {
            // 先克隆主题，避免同时可变借用 self.picker 和不可变借用 self.theme。
            let theme = self.theme.clone();
            let got = self
                .picker
                .as_mut()
                .map(|p| (p.target(), p.show(ui.ctx(), &theme)));
            if let Some((target, act)) = got {
                match act {
                    PickAction::Pending => {}
                    PickAction::Cancel => self.picker = None,
                    PickAction::Done(out) => {
                        self.picker = None;
                        self.apply_pick(target, out);
                    }
                }
            }
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(egui::Color32::TRANSPARENT))
            .show(ui, |ui| {
                // header
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Upmix").size(28.0).color(self.theme.ink));
                    ui.add_space(12.0);
                    for (t, label) in [
                        (Tab::Mix, "重混"),
                        (Tab::Tutorial, "教程"),
                        (Tab::Settings, "设置"),
                    ] {
                        if ui.selectable_label(self.tab == t, label).clicked() {
                            self.tab = t;
                        }
                    }
                });
                ui.add_space(4.0);
                theme::hairline(ui, &self.theme);
                ui.add_space(10.0);

                // 每个 tab 各自的滚动位置：共用同一个 ScrollArea id 时，切页
                // 会停留在上一页的滚动偏移上（比如从教程底部切回重混）。
                egui::ScrollArea::vertical()
                    .id_salt(self.tab as u8)
                    .show(ui, |ui| match self.tab {
                    Tab::Mix => self.tab_mix(ui),
                    Tab::Tutorial => tab_tutorial(ui, &self.theme),
                    Tab::Settings => self.tab_settings(ui),
                    });
                ui.add_space(10.0);
            });
    }
}

impl App {
    fn tab_mix(&mut self, ui: &mut egui::Ui) {
        // 运行中锁定模式 / 音源 / 参数：以前这些控件照样能点、能拖，但正在跑的
        // 任务用的是启动那一刻的快照——界面显示新值、实际还是旧值，用户以为
        // 改的参数生效了。灰掉它们，等这轮结束再改。
        let running = self.running;

        // mode
        theme::card_img(&self.theme, self.card_imgs[1].clone()).show(ui, |ui| {
            if running {
                ui.disable();
            }
            ui.set_width(ui.available_width());
            ui.label(RichText::new("模式").size(16.0).color(self.theme.ink));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.mode, Mode::Fast, "快速（STFT）");
                ui.selectable_value(&mut self.mode, Mode::Auto, "自动分离（Demucs）");
            });
            ui.add_space(4.0);
            let hint = match self.mode {
                Mode::Fast => "秒级完成。用相位/相关性估计，人声居中、环绕包围感，质量受限于立体声信息。",
                Mode::Auto => "真源分离：把 vocals/drums/bass/other 拆开再摆位，最接近原生 5.1；CPU 上约 5× 实时（4 分钟歌 ≈ 20 分钟）。",
            };
            ui.label(RichText::new(hint).size(12.5).color(self.theme.ink3));
        });

        ui.add_space(12.0);

        // source
        theme::card_img(&self.theme, self.card_imgs[0].clone()).show(ui, |ui| {
            if running {
                ui.disable();
            }
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("音源").size(16.0).color(self.theme.ink));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("⟳ 扫描").clicked() {
                        self.rescan();
                        self.status = format!("已扫描：{} 首", self.files.len());
                        self.status_ok = None;
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("音乐文件夹").color(self.theme.ink2));
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.indir)
                        .hint_text("要转换的目录，回车或点走即扫描")
                        .desired_width(ui.available_width()),
                );
                // 只认 Enter 的话：改完路径直接点「开始重混」→ lost_focus 但
                // 没按 Enter，列表还是旧的，跑的是旧目录里的歌。失焦一律重扫。
                if resp.lost_focus() {
                    self.rescan();
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("选择文件…").clicked() {
                    // 起始目录：优先当前选中那首歌所在的地方。
                    let start = self
                        .files
                        .get(self.selected.unwrap_or(0))
                        .cloned()
                        .unwrap_or_else(|| expand(&self.indir));
                    self.picker = Some(Picker::new(PickTarget::Files, start));
                }
                if ui.button("选择文件夹…").clicked() {
                    self.picker = Some(Picker::new(PickTarget::InputDir, expand(&self.indir)));
                }
            });
            ui.add_space(2.0);
            theme::hairline(ui, &self.theme);
            ui.add_space(6.0);
            if self.files.is_empty() {
                let msg = if expand(&self.indir).is_dir() {
                    "这个目录里没有音频文件（.flac / .wav）。".to_string()
                } else {
                    format!("目录不存在：{}", self.indir.trim())
                };
                ui.label(RichText::new(msg).color(self.theme.ink3));
                ui.label(
                    RichText::new("可以把音频文件或文件夹直接拖进窗口，或用上面的按钮选。")
                        .size(12.0)
                        .color(self.theme.ink3),
                );
            }
            egui::ScrollArea::vertical()
                .id_salt("filelist")
                .max_height(150.0)
                .show(ui, |ui| {
                    for (i, p) in self.files.iter().enumerate() {
                        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                        let sel = self.selected == Some(i);
                        // hover 给出完整路径：扫描会收两层子目录，不同目录里的
                        // 同名歌只看文件名根本分不清。
                        let resp = ui
                            .selectable_label(
                                sel,
                                RichText::new(name).color(if sel {
                                    self.accent
                                } else {
                                    self.theme.ink
                                }),
                            )
                            .on_hover_text(p.display().to_string());
                        if resp.clicked() {
                            self.selected = Some(i);
                        }
                    }
                });
            ui.add_space(6.0);
            ui.checkbox(&mut self.batch, "批量处理列表全部");
            ui.horizontal(|ui| {
                ui.label(RichText::new("输出目录").color(self.theme.ink2));
                // 给右边的「选择…」留位置，否则 available_width() 会把按钮挤出可视区。
                let w = (ui.available_width() - 84.0).max(120.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.outdir)
                        .hint_text("留空 = 源文件旁")
                        .desired_width(w),
                );
                if ui.button("选择…").clicked() {
                    let start = if self.outdir.trim().is_empty() {
                        expand(&self.indir)
                    } else {
                        expand(&self.outdir)
                    };
                    self.picker = Some(Picker::new(PickTarget::OutputDir, start));
                }
            });
        });

        ui.add_space(12.0);

        // params
        theme::card_img(&self.theme, self.card_imgs[2].clone()).show(ui, |ui| {
            if running {
                ui.disable();
            }
            ui.set_width(ui.available_width());
            ui.label(RichText::new("参数").size(16.0).color(self.theme.ink));
            ui.add_space(2.0);
            theme::hairline(ui, &self.theme);
            ui.add_space(6.0);
            match self.mode {
                Mode::Fast => {
                    ui.add(
                        egui::Slider::new(&mut self.lfe_gain_db, -18.0..=6.0)
                            .text("LFE 低频增益")
                            .suffix(" dB"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.surround_gain_db, -12.0..=0.0)
                            .text("环绕增益")
                            .suffix(" dB"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.surround_delay_ms, 0.0..=30.0)
                            .text("环绕延迟")
                            .suffix(" ms"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.vocal_boost_db, 0.0..=6.0)
                            .text("人声聚焦")
                            .suffix(" dB"),
                    );
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("STFT 窗").color(self.theme.ink2));
                        for w in [1024usize, 2048, 4096, 8192] {
                            ui.selectable_value(&mut self.win_size, w, w.to_string());
                        }
                    });
                }
                Mode::Auto => {
                    // 内置引擎的模型是写死的（core/src/builtin_sep.rs 里
                    // ensure_model("htdemucs_ort_v1")），而且上游
                    // stem-splitter-core 的模型注册表（include_str! 编进二进制，
                    // 用户改不了）也只有这一个条目——传 htdemucs_ft 会直接
                    // "Model not found in registry"。与其摆一个选完照样跑
                    // htdemucs 的假下拉框，不如说清楚。真要 ft 走命令行：
                    // upmix-core --mode auto --external-demucs --model htdemucs_ft
                    // （需要自己 pip install demucs）。
                    ui.label(
                        RichText::new("分离模型：htdemucs（ONNX 版，内置固定）")
                            .color(self.theme.ink2),
                    );
                    ui.label(
                        RichText::new(
                            "纯 CPU 推理，不需要 Python、不联网。htdemucs_ft（微调集成版，\
                             质量更好但慢约 4 倍）没有公开的 ONNX 转换，内置引擎跑不了；\
                             要它请用命令行 --external-demucs --model htdemucs_ft \
                             配自己装的 demucs。",
                        )
                        .size(12.0)
                        .color(self.theme.ink3),
                    );
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(2.0);
                    // 路由参数（StemRouting）。改的是分离完之后怎么组装 5.1，
                    // 不影响分离本身——随便调，不用重跑分离。
                    ui.label(RichText::new("路由").color(self.theme.ink2));
                    ui.add(
                        egui::Slider::new(&mut self.auto_vocal_center, 0.0..=1.5)
                            .text("人声 → 中置")
                            .suffix(" ×"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.auto_vocal_width, 0.0..=1.0)
                            .text("人声 → 左右（宽度）")
                            .suffix(" ×"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.auto_drum_center, 0.0..=1.0)
                            .text("鼓 → 中置")
                            .suffix(" ×"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.auto_other_surround, 0.0..=1.5)
                            .text("侧向 → 环绕")
                            .suffix(" ×"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.auto_lfe_gain_db, -18.0..=6.0)
                            .text("LFE 增益")
                            .suffix(" dB"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.auto_lfe_hz, 60.0..=250.0)
                            .text("LFE 分频点")
                            .suffix(" Hz"),
                    );
                    ui.checkbox(&mut self.keep_stems, "保留分离出的 stems");
                    ui.label(
                        RichText::new("路由：人声→中置，鼓/贝斯低频→LFE，other 侧向→环绕。\
                                       路由在分离之后生效；内置引擎不缓存 stems，\
                                       每次运行都会重新分离，调参试听要等它跑完。\
                                       要复用分离结果请用命令行的 --stem-cache。\
                                       勾选「保留 stems」会写到系统临时目录 \
                                       upmix-stem-cache/（<歌名>_vocals.wav 等 4 个）。")
                            .size(12.0)
                            .color(self.theme.ink3),
                    );
                }
            }
        });

        ui.add_space(12.0);

        // run
        theme::card_img(&self.theme, self.card_imgs[3].clone()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let enabled = !self.running && self.match_selected();
            let btn = ui.add_enabled(
                enabled,
                egui::Button::new(
                    RichText::new("▶  开始重混  →  5.1")
                        .size(16.0)
                        .color(self.theme.card),
                )
                .fill(self.accent)
                .corner_radius(10)
                .min_size(egui::vec2(ui.available_width(), 44.0)),
            );
            let pressed = btn.clicked();
            // 悬停/按下用透明度过渡（120ms / 80ms），只改绘制不改布局——命中区
            // 仍按静止尺寸算（借鉴 prism_ui 的 ElasticPress 思路，不自绘几何）。
            if enabled {
                let hover_t = ui
                    .ctx()
                    .animate_bool_with_time(egui::Id::new("upmix_start_hover"), btn.hovered(), 0.12);
                if hover_t > 0.0 {
                    ui.painter().rect_filled(
                        btn.rect,
                        egui::CornerRadius::same(10),
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, (hover_t * 22.0) as u8),
                    );
                }
                let press_t = ui.ctx().animate_bool_with_time(
                    egui::Id::new("upmix_start_press"),
                    btn.is_pointer_button_down_on(),
                    0.08,
                );
                if press_t > 0.0 {
                    ui.painter().rect_filled(
                        btn.rect,
                        egui::CornerRadius::same(10),
                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, (press_t * 28.0) as u8),
                    );
                }
            }
            // 禁用按钮默认点了毫无反应。把「为什么不能点」写在悬停提示里。
            let why = if self.running {
                "任务正在运行，等这一轮跑完"
            } else if self.batch {
                if self.files.is_empty() {
                    "列表里没有音频文件，先扫描或把文件拖进窗口"
                } else {
                    ""
                }
            } else if self.selected.is_none() {
                "先在列表里选一首歌，或勾「批量处理列表全部」"
            } else if !self.match_selected() {
                "选中的文件不在了，点「⟳ 扫描」刷新"
            } else {
                ""
            };
            if !why.is_empty() {
                let _ = btn.on_disabled_hover_text(why);
            }
            if pressed {
                self.start();
            }
            if self.running {
                ui.add_space(8.0);
                if self.indeterminate {
                    ui.add(egui::ProgressBar::new(1.0).animate(true).text("分离中…"));
                } else {
                    // 进度条平滑跟随（180ms），不会一格格跳。
                    let shown = ui.ctx().animate_value_with_time(
                        egui::Id::new("upmix_progress_anim"),
                        self.progress.clamp(0.0, 1.0),
                        0.18,
                    );
                    ui.add(egui::ProgressBar::new(shown).show_percentage());
                }
            }
            ui.add_space(6.0);
            let color = match self.status_ok {
                Some(true) => self.theme.ok,
                Some(false) => self.theme.danger,
                None => self.theme.ink2,
            };
            // .wrap()：错误说明可能好几行长（比如「CPU 没有 AVX2」那条），
            // 不换行会被水平截断，用户永远看不到关键的那半句。
            ui.add(
                egui::Label::new(RichText::new(&self.status).size(13.0).color(color))
                    .wrap(),
            );
        });
    }

    /// 按 id 切换主题（washi/millennium/neon/dream/ink/plain）。
    ///
    /// **不写盘**：只改内存；落盘交给 ui() 里带拖动节流的统一保存。旧版在这里
    /// 直接 persist()：启动时先读配置 → set_theme_by_id 把主题预设的强调色/
    /// 透明度写回磁盘 → App::new 才把自定义值赋回内存，磁盘上留下的是默认值，
    /// 下次启动自定义强调色/透明度就丢了。
    pub fn set_theme_by_id(&mut self, id: &str) -> bool {
        for (i, t) in theme::presets().iter().enumerate() {
            if t.id == id {
                self.theme_idx = i;
                self.theme = t.clone();
                self.accent = t.accent;
                self.card_alpha = t.card.to_srgba_unmultiplied()[3] as f32 / 255.0;
                if self.monet {
                    if let Some(s) = self.wallpaper_seed {
                        self.accent = theme::monet_accent(s, t.dark);
                    }
                }
                return true;
            }
        }
        false
    }

    /// 把当前主题/强调色/透明度/玻璃档位/莫奈开关记为「已保存」而不写盘。
    /// 给启动时的环境变量覆盖（UPMIX_THEME / UPMIX_WALLPAPER）用：它们只应影响本次运行。
    pub fn pin_current_as_saved(&mut self) {
        self.last_saved = Some((
            self.theme.id.to_string(),
            self.accent.to_srgba_unmultiplied(),
            (self.card_alpha * 255.0) as u8,
            self.glass as u8,
            self.monet,
            self.card_img_paths.clone(),
        ));
    }

    /// 把当前主题 / 强调色 / 透明度写进配置。
    pub fn persist(&mut self) {
        save_config(
            self.theme.id,
            self.accent,
            self.card_alpha,
            self.glass.id(),
            self.monet,
            &self.card_img_paths,
        );
        self.pin_current_as_saved();
    }

    /// 把应用内选择器的结果写回对应字段。
    fn apply_pick(&mut self, target: PickTarget, out: PickOutcome) {
        // 任务运行中忽略选择器结果：否则会绕过三张卡片的 disable 改掉列表/选中/状态。
        if self.running {
            return;
        }
        match (target, out) {
            (PickTarget::Files, PickOutcome::Files(paths)) => {
                // 手动选的文件记进 manual：它们未必在 indir 目录里，rescan 时
                // 不能像以前那样被 scan_dir 的结果直接覆盖掉。
                let total = paths.len();
                let mut added: Vec<PathBuf> = Vec::new();
                for p in paths {
                    if !self.manual.iter().any(|m| m == &p) {
                        self.manual.push(p.clone());
                        added.push(p);
                    }
                }
                self.rescan();
                let n_added = added.len();
                if !self.batch && n_added == 1 {
                    // 只选了一首就直接选中它（与拖入单个文件一致）；否则开始按钮
                    // 仍是灰的、或仍指向旧歌。
                    if let Some(i) = self.files.iter().position(|f| *f == added[0]) {
                        self.selected = Some(i);
                    }
                }
                if n_added > 1 && !self.batch {
                    // 一次选多个文件，目的通常就是全部处理。不自动勾上的话，
                    // 没选中单项时「开始」按钮还是灰的，用户得自己再找复选框。
                    self.batch = true;
                    self.status = format!(
                        "已加入 {n_added} 个文件，自动勾选「批量处理列表全部」（共 {} 首）",
                        self.files.len()
                    );
                } else if n_added == 0 {
                    self.status = format!("这 {total} 个文件已经在列表里了");
                } else {
                    self.status =
                        format!("已加入 {n_added} 个文件，列表共 {} 首", self.files.len());
                }
                self.status_ok = None;
            }
            (PickTarget::InputDir, PickOutcome::Dir(d)) => {
                self.indir = d.to_string_lossy().into_owned();
                self.manual.clear();
                self.rescan();
                self.status = format!("已切换音源目录：{} 首", self.files.len());
                self.status_ok = None;
            }
            (PickTarget::OutputDir, PickOutcome::Dir(d)) => {
                self.outdir = d.to_string_lossy().into_owned();
                self.status = format!("输出目录：{}", self.outdir);
                self.status_ok = None;
            }
            // 选择器只会在匹配的模式下产出对应结果，这里只是兜底。
            _ => {}
        }
    }

    pub fn set_wallpaper(&mut self, ctx: &egui::Context, path: &Path) {
        match theme::load_wallpaper(ctx, path) {
            Ok((tex, seed)) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("?")
                    .to_string();
                self.wallpaper = Some(tex);
                self.wallpaper_path = path.to_string_lossy().into_owned();
                self.wallpaper_seed = Some(seed);
                if self.monet {
                    self.accent = theme::monet_accent(seed, self.theme.dark);
                }
                self.wallpaper_msg = Some(if self.monet {
                    format!("壁纸已加载：{name}（Monet 取色已应用到强调色）")
                } else {
                    format!("壁纸已加载：{name}")
                });
            }
            Err(e) => {
                self.wallpaper_msg = Some(format!("加载失败：{e}"));
            }
        }
    }

    fn tab_settings(&mut self, ui: &mut egui::Ui) {
        let mut dirty = false;
        theme::card(&self.theme).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("主题").size(16.0).color(self.theme.ink));
            ui.add_space(2.0);
            theme::hairline(ui, &self.theme);
            ui.add_space(6.0);
            let presets = theme::presets();
            ui.horizontal_wrapped(|ui| {
                for (i, t) in presets.iter().enumerate() {
                    let sel = self.theme_idx == i;
                    if ui.selectable_label(sel, t.name).clicked() {
                        self.theme_idx = i;
                        self.theme = t.clone();
                        self.accent = t.accent;
                        self.card_alpha = t.card.to_srgba_unmultiplied()[3] as f32 / 255.0;
                        if self.monet {
                            if let Some(s) = self.wallpaper_seed {
                                self.accent = theme::monet_accent(s, t.dark);
                            }
                        }
                        dirty = true;
                    }
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("强调色").color(self.theme.ink2));
                if ui.color_edit_button_srgba(&mut self.accent).changed() {
                    dirty = true;
                }
                if ui.small_button("恢复默认").clicked() {
                    self.accent = self.theme.accent;
                    dirty = true;
                }
            });
            if self.theme.layered() {
                ui.add_space(6.0);
                if ui
                    .add(
                        egui::Slider::new(&mut self.card_alpha, 0.0..=1.0)
                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0))
                            .text("卡片透明度"),
                    )
                    .changed()
                {
                    dirty = true;
                }
                if ui.small_button("重置透明度").clicked() {
                    // 必须取「预设里」的默认 alpha。self.theme.card 的 alpha 在
                    // ui() 开头（见上面 layered() 那段）就已经被 card_alpha 覆写
                    // 过了，拿它当默认值等于把 card_alpha 赋给它自己 —— 这个按钮
                    // 以前是永久空操作，点了没任何反应。
                    if let Some(t) = theme::presets().iter().find(|t| t.id == self.theme.id) {
                        self.card_alpha = t.card.to_srgba_unmultiplied()[3] as f32 / 255.0;
                        dirty = true;
                    }
                }
            }
            ui.add_space(4.0);
            // ---- 玻璃材质：无 / 毛玻璃 / 液态玻璃 / 极致 ----
            ui.label(RichText::new("玻璃材质").color(self.theme.ink2));
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                for (m, label) in [
                    (GlassMode::None, "无"),
                    (GlassMode::Frosted, "毛玻璃"),
                    (GlassMode::Liquid, "液态玻璃"),
                    (GlassMode::Ultra, "极致"),
                ] {
                    if ui.selectable_label(self.glass == m, label).clicked() {
                        self.glass = m;
                        dirty = true;
                    }
                }
            });
            ui.label(
                RichText::new("毛玻璃：半透明卡片 + 背景模糊感；液态玻璃：再加顶部高光、边缘亮线与悬浮阴影；极致更通透。无 = 平面不透明。")
                    .size(12.0)
                    .color(self.theme.ink3),
            );
            ui.add_space(6.0);
            // ---- 莫奈取色（Material You Monet）：从壁纸/卡片图片挑种子色派生强调色 ----
            if ui
                .checkbox(&mut self.monet, "莫奈取色（Monet）")
                .on_hover_text("Material You 的做法：从壁纸和卡片图片里挑主色，派生出强调色")
                .changed()
            {
                if self.monet {
                    if let Some(s) = self.wallpaper_seed {
                        self.accent = theme::monet_accent(s, self.theme.dark);
                    }
                } else {
                    self.accent = self.theme.accent;
                }
                dirty = true;
            }
            if let Some(seed) = self.card_seed.or(self.wallpaper_seed) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("种子色").size(12.0).color(self.theme.ink3));
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 4.0, seed);
                });
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new("素白 = Google 风（蓝白灰 + 蓝强调色）；和纸 = 暖纸 + 朱红；千禧：银色铬金属；霓虹：黑紫底 + 发光描边；梦核：粉彩柔光；墨夜：深灰暗色。都可用下面的壁纸增强。")
                    .size(12.0)
                    .color(self.theme.ink3),
            );
        });
        if dirty {
            // 不在这里写盘：清掉 last_saved，让 ui() 顶部的统一保存（带
            // 「拖动中不写、松手补一次」节流）负责，避免拖滑块每帧 fs::write。
            self.last_saved = None;
        }

        ui.add_space(12.0);

        // 每张卡片的自定义背景图（本地图片路径，留空 = 不使用）。
        theme::card(&self.theme).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("卡片自定义图片").size(16.0).color(self.theme.ink));
            ui.add_space(2.0);
            theme::hairline(ui, &self.theme);
            ui.add_space(6.0);
            for (i, name) in ["音源", "模式", "参数", "运行"].iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(*name).color(self.theme.ink2).size(13.0));
                    let w = (ui.available_width() - 6.0).max(120.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.card_img_paths[i])
                            .hint_text("本地图片路径，留空 = 不使用")
                            .desired_width(w),
                    );
                });
                if let Some(e) = &self.card_img_err[i] {
                    ui.label(
                        RichText::new(format!("加载失败：{e}"))
                            .size(12.0)
                            .color(self.theme.danger),
                    );
                }
            }
            ui.label(
                RichText::new("每张卡片可单独换图；图片主色也会进入莫奈取色。卡片悬浮：双层阴影 + 顶部高光 + 边缘亮线。")
                    .size(12.0)
                    .color(self.theme.ink3),
            );
        });

        ui.add_space(12.0);

        // 推理后端。GUI 本身是 egui 画的，开销可忽略；这里选的是**跑神经网络
        // 源分离**用哪套执行后端。
        self.backend_card(ui);

        ui.add_space(12.0);

        // wallpaper
        let mut do_load = false;
        let mut do_clear = false;
        theme::card(&self.theme).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("背景壁纸").size(16.0).color(self.theme.ink));
            ui.add_space(2.0);
            theme::hairline(ui, &self.theme);
            ui.add_space(6.0);
            ui.label(
                RichText::new("选一张图当背景，液态玻璃会透出它的颜色（这就是 iOS 的“颜色由周围内容决定”）。也可以直接把图片拖进窗口。")
                    .size(12.5)
                    .color(self.theme.ink3),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("图片路径").color(self.theme.ink2));
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.wallpaper_path)
                        .hint_text("/home/ye/Pictures/wall.jpg")
                        .desired_width(ui.available_width()),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    do_load = true;
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("加载壁纸").clicked() {
                    do_load = true;
                }
                if ui.button("移除壁纸").clicked() {
                    do_clear = true;
                }
            });
            if let Some(m) = &self.wallpaper_msg {
                ui.add_space(4.0);
                let c = if self.wallpaper.is_some() { self.theme.ok } else { self.theme.ink3 };
                ui.label(RichText::new(m).size(12.5).color(c));
            }
        });
        if do_clear {
            self.wallpaper = None;
            self.wallpaper_msg = Some("已移除壁纸".into());
        }
        if do_load {
            let p = std::path::PathBuf::from(self.wallpaper_path.trim());
            self.set_wallpaper(ui.ctx(), &p);
        }
    }

    /// 推理后端选择卡片。
    ///
    /// 只列**当前构建真的能跑**的选项：发行包用的是纯 CPU 版 ONNX Runtime，
    /// stem-splitter-core 又是 default-features=false 编译的，所以 CUDA 在这里
    /// 会被明确标成不可用并给出原因——而不是让用户点了以后在推理中途吃一个
    /// "Failed to activate forced execution provider"。
    fn backend_card(&mut self, ui: &mut egui::Ui) {
        let theme = self.theme.clone();
        // 用缓存的能力快照，不要每帧去扫 /sys/class/drm（egui 是立即模式）。
        let caps = self.caps.clone();
        let avail = upmix_core::backend::availability(&caps);
        let mut chosen: Option<upmix_core::backend::Backend> = None;
        let mut rescan = false;
        // 闭包里不能碰 self：card().show() 的闭包已经借走了 self.theme 相关，
        // 再在里面 &mut self.gpu_device 会是两个可变借用。先快照出来。
        let cur = self.backend;
        let mut dev = self.gpu_device;

        theme::card(&theme).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("推理后端").size(16.0).color(theme.ink));
            ui.add_space(2.0);
            theme::hairline(ui, &theme);
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "选哪套引擎跑**神经网络**源分离（「自动分离」模式）。快速模式是纯 CPU 数学，和这里无关。",
                )
                .size(12.5)
                .color(theme.ink3),
            );
            ui.add_space(6.0);

            for (b, reason) in &avail {
                let usable = reason.is_none();
                ui.horizontal(|ui| {
                    let sel = cur == *b;
                    // egui 0.36 里没有 SelectableLabel 这个 widget 了，用
                    // add_enabled_ui + selectable_label（后者一直有）。
                    let clicked = ui
                        .add_enabled_ui(usable, |ui| ui.selectable_label(sel, b.label()).clicked())
                        .inner;
                    if clicked && usable {
                        chosen = Some(*b);
                    }
                    if let Some(r) = reason {
                        ui.label(RichText::new(format!("不可用：{r}")).size(11.5).color(theme.ink3));
                    }
                });
            }

            // 本机检测到的显卡（只读展示，帮助用户判断该选什么）。
            ui.add_space(6.0);
            if caps.gpus.is_empty() {
                ui.label(RichText::new("没检测到独立显卡信息").size(11.5).color(theme.ink3));
            } else {
                let names: Vec<String> = caps
                    .gpus
                    .iter()
                    .map(|g| {
                        format!(
                            "{} {} ({:04x}:{:04x})",
                            g.card,
                            g.vendor_name(),
                            g.vendor_id,
                            g.device_id
                        )
                    })
                    .collect();
                ui.label(
                    RichText::new(format!("本机显卡：{}", names.join("、")))
                        .size(11.5)
                        .color(theme.ink3),
                );
            }

            // CUDA 设备号。只有真的选了 CUDA 才有意义——stem-splitter-core 的
            // EpKind 没有设备字段，只能靠 CUDA_VISIBLE_DEVICES 限定。
            if cur == upmix_core::backend::Backend::Cuda {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("显卡序号").color(theme.ink2).size(12.5));
                    ui.add(egui::DragValue::new(&mut dev).range(0..=7));
                    ui.label(
                        RichText::new("（0 是第一块，靠 CUDA_VISIBLE_DEVICES 限定）")
                            .size(11.5)
                            .color(theme.ink3),
                    );
                });
            }

            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "改动在**下次任务**生效；如果本次已经跑过自动分离，需要重启程序（ONNX Runtime 的会话只能建一次）。",
                )
                .size(11.5)
                .color(theme.ink3),
            );

            // 插了显卡、装了驱动之后要能刷新——探测结果是缓存的，不每帧扫。
            ui.add_space(4.0);
            if ui
                .button(RichText::new("重新探测硬件").size(12.0))
                .on_hover_text("插拔显卡或装了驱动之后点这里；不然用的是启动时的结果")
                .clicked()
            {
                rescan = true;
            }
        });

        self.gpu_device = dev;
        if rescan {
            self.caps = upmix_core::backend::Caps::detect();
            let n = self.caps.gpus.len();
            self.status = format!("已重新探测：发现 {n} 块显卡");
            self.status_ok = Some(true);
        }
        if let Some(b) = chosen {
            match upmix_core::backend::set_backend(b, Some(self.gpu_device)) {
                Ok(()) => {
                    self.backend = b;
                    self.status = format!("推理后端已切到：{}", b.label());
                    self.status_ok = Some(true);
                }
                Err(e) => {
                    self.status = format!("切不了：{e}");
                    self.status_ok = Some(false);
                }
            }
        }
    }
}

fn tab_tutorial(ui: &mut egui::Ui, t: &Theme) {
    theme::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("教程 · 怎么用它把歌变成 5.1").size(18.0).color(t.ink));
        ui.add_space(6.0);
        theme::hairline(ui, t);
        ui.add_space(8.0);

        let h = |ui: &mut egui::Ui, s: &str| {
            ui.add_space(6.0);
            ui.label(RichText::new(s).size(15.0).color(t.accent));
            ui.add_space(2.0);
        };
        let p = |ui: &mut egui::Ui, s: &str| {
            ui.label(RichText::new(s).size(13.5).color(t.ink));
        };

        h(ui, "① 选音源");
        p(ui, "把 .flac / .wav 放进音乐目录，或点「⟳ 扫描」，在列表里选中一首。也可以把文件或文件夹直接拖进窗口。");

        h(ui, "② 选模式");
        p(ui, "· 快速（STFT）：几秒完成。用左右声道相位差估计空间，人声自动居中、环绕有包围感。适合日常、批量。");
        p(ui, "· 自动分离（Demucs）：先用神经网络把歌拆成人声/鼓/贝斯/其他，再按原生 5.1 规则摆位。质量最好，但 CPU 上约 5× 实时（4 分钟歌约 20 分钟）。");

        h(ui, "③ 调参数");
        p(ui, "LFE 低频增益：控制低频冲击力（默认 -3 dB，回放会补 +10 dB）。");
        p(ui, "环绕增益 / 延迟：控制后方包围感的强弱与延迟（Haas 效应）。");
        p(ui, "人声聚焦：把中频人声往中置推。");
        p(ui, "STFT 窗：越大频率分辨率越高，越小瞬态越好。4096 是平衡点。");

        h(ui, "④ 开始");
        p(ui, "点「开始重混 → 5.1」，输出默认写在源文件旁（填了输出目录则写那里）：<名字>_5.1.flac（6 声道 FL FR FC LFE BL BR）。");

        h(ui, "通道是怎么摆的");
        p(ui, "FL/FR 前置＝音乐主体与立体声宽度；C 中置＝人声/主音；LFE＝20–120 Hz 低频；BL/BR 环绕＝环境、混响、扩散场。");
        p(ui, "下混兼容：把它折回立体声，电平和原曲基本一致，不会忽大忽小。");

        h(ui, "命令行也一样");
        p(ui, "快速：upmix-core 歌.flac -o 出.flac");
        p(ui, "自动：upmix-core 歌.flac -o 出.flac --mode auto --keep-stems");

        ui.add_space(6.0);
    });
}

/// 用户主目录：Windows 优先 USERPROFILE（通常没有 HOME），Unix 优先 HOME。
fn home_path() -> Option<PathBuf> {
    let first = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(first)
        .or_else(|| std::env::var_os("HOME"))
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// 展开 `~/`（Linux/macOS）或 `~\` 风格路径；拼接一律交给 PathBuf，Windows 会自己用 `\`。
pub(crate) fn expand(path: &str) -> PathBuf {
    let p = path.trim();
    if p == "~" {
        if let Some(h) = home_path() {
            return h;
        }
    }
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(h) = home_path() {
            return h.join(rest);
        }
    }
    if let Some(rest) = p.strip_prefix("~\\") {
        if let Some(h) = home_path() {
            return h.join(rest);
        }
    }
    PathBuf::from(p)
}

/// 自动分离保留的 stems 写到哪（和 `run_one_auto` 里实际使用的一致）。
fn stems_cache_dir() -> PathBuf {
    std::env::temp_dir().join("upmix-stem-cache")
}

// ---- 配置持久化：记住主题 / 强调色 / 透明度 ----

fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("APPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("upmix-gui").join("config.txt"))
}

/// 读配置：主题 id、强调色、透明度、玻璃材质、莫奈开关、四张卡片图片。
fn load_config() -> Option<(String, Option<[u8; 4]>, Option<f32>, String, bool, [String; 4])> {
    let txt = std::fs::read_to_string(config_path()?).ok()?;
    let mut theme = String::new();
    let mut accent: Option<[u8; 4]> = None;
    let mut alpha: Option<f32> = None;
    let mut glass = String::new();
    let mut monet = true;
    let mut card_imgs: [String; 4] = std::array::from_fn(|_| String::new());
    for line in txt.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "theme" => theme = v.to_string(),
            "accent" => {
                let n: Vec<u8> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if n.len() == 4 {
                    let mut a = [0u8; 4];
                    a.copy_from_slice(&n);
                    accent = Some(a);
                }
            }
            "card_alpha" => alpha = v.parse().ok(),
            "liquid_glass" => glass = v.to_string(),
            "monet" => monet = v != "0" && v != "false",
            other => {
                if let Some(idx) = other.strip_prefix("card_img_") {
                    if let Ok(i) = idx.parse::<usize>() {
                        if i < 4 {
                            card_imgs[i] = v.to_string();
                        }
                    }
                }
            }
        }
    }
    if theme.is_empty() {
        None
    } else {
        Some((theme, accent, alpha, glass, monet, card_imgs))
    }
}

fn save_config(
    theme_id: &str,
    accent: egui::Color32,
    alpha: f32,
    glass: &str,
    monet: bool,
    card_imgs: &[String; 4],
) {
    let Some(p) = config_path() else { return };
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    let [r, g, b, a] = accent.to_srgba_unmultiplied();
    let body = format!(
        "theme={theme_id}\naccent={r},{g},{b},{a}\ncard_alpha={alpha}\nliquid_glass={glass}\nmonet={}\ncard_img_0={}\ncard_img_1={}\ncard_img_2={}\ncard_img_3={}\n",
        if monet { 1 } else { 0 },
        card_imgs[0].replace('\n', " "),
        card_imgs[1].replace('\n', " "),
        card_imgs[2].replace('\n', " "),
        card_imgs[3].replace('\n', " "),
    );
    std::fs::write(p, body).ok();
}

/// 某个输入对应的输出路径。
///
/// `used` 用来消解同名冲突。批量选目录时很容易选进两个都含 `song.flac` 的子
/// 目录（或者同一目录下同时有 `song.flac` 和 `song.wav`），它们的输出都叫
/// `song_5.1.flac`——直接写会**静默互相覆盖**，而界面还报「完成 2 首」，
/// 用户最后只拿到一个文件。第二个起加 `(2)`、`(3)` 后缀。
fn out_path_for(input: &Path, outdir: &str, used: &mut HashSet<PathBuf>) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("track");
    let dir = if outdir.is_empty() {
        input
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
    } else {
        // 必须展开 `~`：输入目录走的是 expand()，输出目录以前直接 PathBuf::from，
        // 于是填 `~/Music/5.1` 会在当前工作目录下建一个字面名为 `~` 的目录，
        // 文件写到 <CWD>/~/Music/5.1/ 里，用户在自己指定的位置找不到。
        expand(outdir)
    };
    let mut path = dir.join(format!("{stem}_5.1.flac"));
    let mut n = 2u32;
    while used.contains(&path) {
        path = dir.join(format!("{stem} ({n})_5.1.flac"));
        n += 1;
    }
    used.insert(path.clone());
    path
}

fn prepare(out_path: &Path) {
    if let Some(p) = out_path.parent() {
        std::fs::create_dir_all(p).ok();
    }
}

fn run_batch_fast(
    inputs: &[PathBuf],
    outdir: &str,
    cfg: UpmixConfig,
    tx: Sender<Msg>,
) -> Result<PathBuf, String> {
    let total = inputs.len();
    // 进度按「整批」算：第 i 首占 [i/total, (i+1)/total] 这段区间。
    // 旧代码直接把单首的 (a,b) 发出去，批量时进度条每首歌从 0% 重新爬，
    // 用户看到 0→100→0→100 来回跳，根本不知道整批还剩多久。
    let total_units = total.max(1) * 1000;
    let mut last = PathBuf::new();
    // 批量不能因为一个坏文件就全停：以前这里用 `?`，只要有一首是单声道
    // （或读取失败），后面的歌一首都不会处理，用户只看到一条报错。
    // 现在逐个处理，坏的记下来继续，最后统一报告。
    let mut skipped: Vec<String> = Vec::new();
    // 同名输出冲突的登记表，见 out_path_for 的注释。
    let mut used: HashSet<PathBuf> = HashSet::new();
    for (i, input) in inputs.iter().enumerate() {
        let _ = tx.send(Msg::Stage(format!(
            "快速重混 [{}/{}] {}",
            i + 1,
            total,
            file_name(input)
        )));
        let buf = match upmix_core::fileio::read_any(input) {
            Ok(b) => b,
            Err(e) => {
                skipped.push(format!("{}：读不了（{e}）", file_name(input)));
                continue;
            }
        };
        if buf.num_channels() != 2 {
            skipped.push(format!(
                "{}：{} 声道，需要立体声",
                file_name(input),
                buf.num_channels()
            ));
            continue;
        }
        // 声道/编码没问题，剩下的错误（写盘失败等）不该被吞——但也不该
        // 终止整批，同样记下来继续。
        let processed = Upmixer::new(cfg.clone())
            .process_with_progress(&buf, |a, b| {
                let frac = if b > 0 {
                    (a.min(b) as u128 * 1000 / b as u128) as usize
                } else {
                    0
                };
                let _ = tx.send(Msg::Progress(i * 1000 + frac, total_units));
            })
            .map_err(|e| e.to_string());
        let out = match processed {
            Ok(o) => o,
            Err(e) => {
                skipped.push(format!("{}：重混失败（{e}）", file_name(input)));
                continue;
            }
        };
        let out_path = out_path_for(input, outdir, &mut used);
        prepare(&out_path);
        match upmix_core::fileio::write_any(&out_path, &out, Some(input)) {
            Ok(()) => last = out_path,
            Err(e) => skipped.push(format!("{}：写盘失败（{e}）", file_name(input))),
        }
    }
    if skipped.is_empty() {
        return Ok(last);
    }
    // 全失败才算错；部分成功就把跳过的原因带回去给用户看。
    if last.as_os_str().is_empty() {
        Err(format!("全部失败：{}", skipped.join("；")))
    } else {
        Err(format!(
            "完成 {} 首，跳过 {} 首 -> {}",
            total - skipped.len(),
            skipped.len(),
            skipped.join("；")
        ))
    }
}

fn run_batch_auto(
    inputs: &[PathBuf],
    outdir: &str,
    keep: bool,
    routing: upmix_core::auto::StemRouting,
    tx: Sender<Msg>,
) -> Result<PathBuf, String> {
    let total = inputs.len();
    let mut last = PathBuf::new();
    let mut skipped: Vec<String> = Vec::new();
    // 同名输出冲突的登记表，见 out_path_for 的注释。
    let mut used: HashSet<PathBuf> = HashSet::new();
    for (i, input) in inputs.iter().enumerate() {
        let _ = tx.send(Msg::Stage(format!(
            "自动分离 [{}/{}] {}",
            i + 1,
            total,
            file_name(input)
        )));
        // 同上：一个文件坏了不能把整批带走。
        match run_one_auto(input, outdir, keep, &routing, &tx, &mut used) {
            Ok(p) => last = p,
            Err(e) => skipped.push(format!("{}：{e}", file_name(input))),
        }
    }
    if skipped.is_empty() {
        return Ok(last);
    }
    if last.as_os_str().is_empty() {
        Err(format!("全部失败：{}", skipped.join("；")))
    } else {
        Err(format!(
            "完成 {} 首，跳过 {} 首 -> {}",
            total - skipped.len(),
            skipped.len(),
            skipped.join("；")
        ))
    }
}

fn run_one_auto(
    input: &Path,
    outdir: &str,
    keep: bool,
    routing: &upmix_core::auto::StemRouting,
    tx: &Sender<Msg>,
    used: &mut HashSet<PathBuf>,
) -> Result<PathBuf, String> {
    let tmp = stems_cache_dir();
    std::fs::create_dir_all(&tmp).ok();
    let track = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("track");

    // 内置引擎：纯 Rust + ONNX Runtime，不需要 Python、不联网。
    let _ = tx.send(Msg::Stage("读取音频 …".into()));
    let src = upmix_core::fileio::read_any(input).map_err(|e| e.to_string())?;
    if src.num_channels() < 2 {
        return Err("auto 模式需要立体声输入".to_string());
    }
    let src_bits = src.bits_per_sample;
    let src_sr = src.sample_rate;
    let feed = if src_sr == 44100 {
        src
    } else {
        let _ = tx.send(Msg::Stage(format!("重采样 {} Hz -> 44100 Hz …", src_sr)));
        upmix_core::dsp::resample::resample(&src, 44100)
    };
    let _ = tx.send(Msg::Stage("内置分离（htdemucs，无 Python）…".into()));
    let sep = upmix_core::builtin_sep::separate(&feed).map_err(|e| e.to_string())?;

    // 模型内部固定 44.1k/32bit：采样率重采样回源，位深标回源。
    let tag = |mut b: upmix_core::io::pcm::AudioBuffer| {
        b.bits_per_sample = src_bits;
        b
    };
    let (vocals, drums, bass, other) = (
        tag(sep.vocals),
        tag(sep.drums),
        tag(sep.bass),
        tag(sep.other),
    );
    let bits = src_bits;
    let sr = 44100;
    let stems = upmix_core::auto::Stems {
        sample_rate: sr,
        bits_per_sample: bits,
        vocals,
        drums,
        bass,
        other,
    };
    let mut out = upmix_core::auto::route(&stems, routing).map_err(|e| e.to_string())?;
    // 模型出来是 44.1k，重采样回源采样率，保住高采样的源。
    if src_sr != sr {
        let _ = tx.send(Msg::Stage(format!("重采样 {} Hz -> {} Hz …", sr, src_sr)));
        out = upmix_core::dsp::resample::resample(&out, src_sr);
    }
    let peak = out.peak();
    if peak > 1.0 {
        out.apply_gain(1.0 / peak);
    }
    let out_path = out_path_for(input, outdir, used);
    prepare(&out_path);
    upmix_core::fileio::write_any(&out_path, &out, Some(input)).map_err(|e| e.to_string())?;
    // “保留 stems”：把四轨写一份出来，方便回看。
    //
    // 这一步失败**不能**把已经写好的 5.1 输出变成「失败」——主产物早就落盘了。
    // 以前这里一路用 `?`，只要 stems 目录建不出来（磁盘满、权限、路径被占），
    // 整首就会被记成「跳过」，用户以为白跑了，实际上 5.1 文件好好躺在那儿。
    if keep {
        // 用输出名的 stem（已同名消歧：song_5.1 / song (2)_5.1）做前缀，
        // 批量里两首同名的歌不会再互相覆盖 stems。
        let out_tag = out_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| track.to_string());
        let write_stems = || -> Result<(), String> {
            std::fs::create_dir_all(&tmp)
                .map_err(|e| format!("建 stems 目录 {} 失败：{e}", tmp.display()))?;
            for (n, b) in [
                ("vocals", &stems.vocals),
                ("drums", &stems.drums),
                ("bass", &stems.bass),
                ("other", &stems.other),
            ] {
                let p = tmp.join(format!("{out_tag}_{n}.wav"));
                upmix_core::fileio::write_any(&p, b, None)
                    .map_err(|e| format!("写 stems {} 失败：{e}", p.display()))?;
            }
            Ok(())
        };
        if let Err(e) = write_stems() {
            // 让人知道，但主产物算成功。
            // 让人知道，但主产物算成功。用 Warn（不会被 Done 的“完成”文案覆盖）。
            let _ = tx.send(Msg::Warn(format!("stems 没写成（{e}），5.1 输出不受影响")));
            eprintln!("stems 没写成：{e}（5.1 输出不受影响）");
        }
    }
    Ok(out_path)
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?")
        .to_string()
}

fn default_music_dir() -> String {
    // Windows 上 HOME 通常没设（只有 USERPROFILE）；旧代码只看 HOME，
    // 默认目录于是落到 "."（程序的当前目录），不是用户的音乐文件夹。
    if let Some(home) = home_path() {
        let m = home.join("Music");
        if m.is_dir() {
            return m.to_string_lossy().into_owned();
        }
        return home.to_string_lossy().into_owned();
    }
    ".".into()
}

/// 扫描目录里的 .flac/.wav，向下最多两层。
fn scan_dir(dir: &str) -> Vec<PathBuf> {
    let dir = dir.trim();
    if dir.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    collect(&expand(dir), 2, &mut out);
    out.sort();
    out.dedup();
    out
}

fn collect(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth > 1 {
                collect(&p, depth - 1, out);
            }
        } else if let Some(ext) = p.extension().and_then(|x| x.to_str()) {
            if upmix_core::fileio::is_input_ext(ext) {
                // 别把自己的产物当输入。CLI 的批量一直有这道过滤，GUI 漏了：
                // 转完一轮 *_5.1.flac 就躺在源目录里，再点一次批量它们全被扫进来，
                // 每跑一轮文件数翻一倍，批量越跑越像"卡死/闪退"。
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if !stem.ends_with("_5.1") {
                    out.push(p);
                }
            }
        }
    }
}
