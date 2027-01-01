//! 内置源分离：纯 Rust + ONNX Runtime，替代外挂的 Python `demucs`。
//!
//! 优先走**离线路径**：从可执行文件旁边的 `models/` 读 manifest.json + *.onnx，
//! 直接用 `stem_splitter_core::core::engine` 推理，全程不联网、不需要 Python。
//!
//! 本地没有可用模型时直接报错（不联网、不自动下载）：要装模型先跑
//! `upmix-core --prepare-model` 把它落到 models/。旧注释声称会回退到
//! `split_file` 联网下载，实际代码从未这样做。

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::io::pcm::AudioBuffer;
use stem_splitter_core::model::model_manager::ModelHandle;

/// 引擎的加载结果，只算一次。
static ENGINE_ONCE: OnceLock<Result<(), String>> = OnceLock::new();

/// 只跑一次的闸门。
///
/// 抽成独立函数是为了能测：`separate()` 里用的是同一个机制，测试用局部的
/// `OnceLock` + 计数器闭包，验的是这段真代码而不是复刻品。
fn run_once(
    slot: &OnceLock<Result<(), String>>,
    f: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    slot.get_or_init(f).clone()
}

/// 真正把推理引擎拉起来：定后端 → 建 ORT 会话。
///
/// **为什么必须只调一次**：`stem_splitter_core::core::engine::preload()` 里
/// 只有 `ORT_INIT` 那一步是 `OnceCell`；其余每次都跑——包括
/// `ep::create_best_session()`，它会重新加载模型、重新探测执行提供者，然后
/// 因为 `SESSION` 早已设置而被 `OnceCell::set(..).ok()` **静默丢弃**。
///
/// 单个文件只建一次会话，看不出问题；批量模式是每个文件建一次、丢一次。
/// 用户实测（Windows + 自动分离）正是"单个能转、批量跑到第二个文件整窗消失"
/// ——反复建/毁 ORT 会话把内存吃穿，分配失败直接 abort，窗口瞬间没了。
/// 顺带这里也是批量慢的元凶：本来每个文件都在白读一遍 200MB 模型。
fn load_engine(handle: &ModelHandle) -> Result<(), String> {
    // CPU 指令集守卫——放在建 ORT 会话**之前**。
    //
    // 官方预编译的 onnxruntime.dll / .so（ort-sys 下载的那份）以 AVX2 为基线，
    // mlas kernel 直接用 _mm256 指令。pre-AVX2 的 CPU（Sandy/Ivy Bridge、
    // J1900 这类）上会话能建成功，第一条 AVX2 指令一跑就是 SIGILL——
    // 整个进程瞬间消失，没有任何报错，用户只会说「闪退」。
    // legacy-cpu 包用 -march=x86-64-v2 重编的 ORT 没这个问题，但那个包
    // 目前只打 Linux；Windows 的 pre-AVX2 机器拿到主线包跑自动模式就踩这里。
    // 用指令集探测在崩溃前把话说明白：这是死在硬件能力上，不是程序 bug。
    #[cfg(target_arch = "x86_64")]
    {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return Err(
                "这台 CPU 没有 AVX2，主线包的分离引擎跑不了（跑到这里会直接崩溃，\
                 也就是「闪退」）。可以：① GUI 用「快速」模式，它不走分离引擎，不受影响；\
                 ② Linux 用 upmix-core-legacy-bin；Windows 的 legacy 版还没打包。"
                    .to_string(),
            );
        }
    }
    // CI 靠数这一行来验"引擎到底加载了几次"：旧代码每个文件都会走到这里
    // （2 个文件 = 2 行），修好后一次批量只有 1 行。设了环境变量才打印，
    // 正常使用没有任何输出。
    if std::env::var_os("UPMIX_TRACE_ENGINE").is_some() {
        eprintln!("upmix-engine-load");
    }
    // 后端选择必须在 preload 之前落地：ORT 的 EP 是在建会话时定的。
    match crate::backend::apply_pending() {
        Ok(b) => {
            if b != crate::backend::Backend::Auto {
                eprintln!("ℹ️  推理后端：{}", crate::backend::describe());
            }
        }
        Err(e) => {
            // 选择不可行时回退自动，绝不让推理挂掉。
            eprintln!("warning: {e}；本次改用自动选择");
        }
    }
    stem_splitter_core::core::engine::preload(handle)
        .map_err(|e| format!("加载 ONNX 模型失败: {e}"))
}

/// 四个 stem 的 PCM（都是 44.1kHz 立体声）。
pub struct StemAudio {
    pub vocals: AudioBuffer,
    pub drums: AudioBuffer,
    pub bass: AudioBuffer,
    pub other: AudioBuffer,
}

/// 把模型（manifest.json + *.onnx）拉到 `out_dir`，打包时用。
pub fn prepare_model(out_dir: &Path) -> Result<()> {
    let handle = stem_splitter_core::model::model_manager::ensure_model("htdemucs_ort_v1", None)
        .map_err(|e| anyhow::anyhow!("下载模型失败: {e}"))?;
    std::fs::create_dir_all(out_dir)?;
    let name = handle
        .local_path
        .file_name()
        .context("模型文件没有文件名")?;
    std::fs::copy(&handle.local_path, out_dir.join(name))
        .with_context(|| format!("拷贝 {}", handle.local_path.display()))?;
    let json = serde_json::to_string_pretty(&handle.manifest)?;
    std::fs::write(out_dir.join("manifest.json"), json)?;
    Ok(())
}

/// 引擎 `run_window_demucs` 写死的输入窗口长度（见 stem-splitter-core
/// engine.rs 的 DEMUCS_T）；manifest.window 不一致时会在推理第一窗才报错。
const ENGINE_WINDOW: usize = 343_980;

/// 模型目录候选：优先程序旁边，再当前目录。
fn model_candidates() -> Vec<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join("models"));
        }
    }
    cands.push(PathBuf::from("models"));
    cands
}

/// 从本地目录装配一个 ModelHandle（manifest + onnx/ort）。
///
/// 错误带上目录/文件路径与具体原因：旧实现全用 `.ok()?` 吞成一句话
/// “models/ 里的 manifest.json 或 *.onnx 读不了”，不知道是哪个目录、缺什么。
fn local_handle(dir: &Path) -> Result<ModelHandle> {
    let manifest_path = dir.join("manifest.json");
    let manifest_txt = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("读取 {} 失败", manifest_path.display()))?;
    let manifest: stem_splitter_core::ModelManifest = serde_json::from_str(&manifest_txt)
        .with_context(|| format!("解析 {} 失败", manifest_path.display()))?;

    // 优先按 manifest 的 entry/artifacts 定位模型文件；兼容 prepare_model 把文件
    // 拷成 `<name>-<sha8>.<ext>` 的布局（文件名与 artifacts[].file 不同但含 sha8）。
    let artifact = manifest.resolve_primary_artifact().ok();
    let mut model_file: Option<PathBuf> = None;
    if let Some(a) = &artifact {
        let direct = dir.join(&a.file);
        if direct.is_file() {
            model_file = Some(direct);
        } else {
            let prefix: String = a.sha256.chars().take(8).collect();
            if prefix.len() == 8 {
                if let Ok(rd) = std::fs::read_dir(dir) {
                    let mut hits: Vec<PathBuf> = rd
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.is_file()
                                && p.file_name()
                                    .and_then(|n| n.to_str())
                                    .map(|n| {
                                        !n.eq_ignore_ascii_case("manifest.json")
                                            && n.contains(&prefix)
                                    })
                                    .unwrap_or(false)
                        })
                        .collect();
                    hits.sort();
                    if hits.len() == 1 {
                        model_file = hits.pop();
                    }
                }
            }
        }
    }
    if model_file.is_none() {
        // 没有 artifacts/entry 信息（或 entry 名对不上本地文件名）时：只有目录里
        // 恰好一个非 manifest.json 的模型文件才接受；多个文件不瞎选。
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("读取模型目录 {} 失败", dir.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| !n.eq_ignore_ascii_case("manifest.json"))
                        .unwrap_or(false)
            })
            .collect();
        files.sort();
        match files.len() {
            0 => anyhow::bail!("{} 里没有模型文件（只有 manifest.json）", dir.display()),
            1 => model_file = files.pop(),
            n => {
                if artifact.is_some() {
                    anyhow::bail!(
                        "{} 有 {n} 个候选模型文件，按 manifest entry='{}' 无法唯一定位",
                        dir.display(),
                        manifest.entry
                    );
                }
                eprintln!(
                    "warning: {} 有 {n} 个候选模型文件且 manifest 未指定 entry，取字典序第一个 {}",
                    dir.display(),
                    files[0].display()
                );
                model_file = Some(files.remove(0));
            }
        }
    }
    let model_file =
        model_file.ok_or_else(|| anyhow::anyhow!("{} 里找不到模型文件", dir.display()))?;
    // 文件大小做便宜的一致性校验（sha256 需要新增依赖，本工作区没引 sha2，未做）。
    if let Some(a) = &artifact {
        if a.size_bytes > 0 {
            let got = std::fs::metadata(&model_file).map(|m| m.len()).unwrap_or(0);
            if got != a.size_bytes {
                anyhow::bail!(
                    "模型文件 {} 大小 {} 与 manifest 声明的 {} 不一致（不完整/被替换）",
                    model_file.display(),
                    got,
                    a.size_bytes
                );
            }
        }
    }
    Ok(ModelHandle {
        manifest,
        local_path: model_file,
    })
}

/// 把 f64 planar 输入转成模型要的 (left, right) f32。
fn to_stereo_f32(buf: &AudioBuffer) -> (Vec<f32>, Vec<f32>) {
    let ch = buf.num_channels();
    let n = buf.data.first().map(|c| c.len()).unwrap_or(0);
    let mut l = Vec::with_capacity(n);
    let mut r = Vec::with_capacity(n);
    for i in 0..n {
        let a = buf.data[0][i];
        let b = if ch > 1 { buf.data[1][i] } else { a };
        l.push(a as f32);
        r.push(b as f32);
    }
    (l, r)
}

/// 跑内置分离，返回四个 stem 的 PCM。
/// 输入必须是 44.1kHz 立体声（调用方负责重采样）。
pub fn separate(buf: &AudioBuffer) -> Result<StemAudio> {
    separate_with_progress(buf, |_, _| {})
}

/// 同 [`separate`]，但每跑完一个窗口回报 `(已完成窗口数, 总窗口数)`（CPU 推理很慢，
/// 让 GUI/CLI 能看到进度而不是一直停在“分离中”）。
pub fn separate_with_progress<F: FnMut(usize, usize)>(
    buf: &AudioBuffer,
    mut progress: F,
) -> Result<StemAudio> {
    if buf.num_frames() == 0 {
        anyhow::bail!("输入音频为空（0 帧），无法分离");
    }
    if buf.num_channels() != 2 {
        anyhow::bail!(
            "内置分离要求立体声输入（当前 {} 声道）；多声道源请先转立体声",
            buf.num_channels()
        );
    }
    if buf.sample_rate != 44100 {
        anyhow::bail!(
            "内置分离要求 44.1kHz 输入（当前 {} Hz，调用方应先重采样）",
            buf.sample_rate
        );
    }

    // 候选目录逐个尝试：不能因为 exe 旁边有个残缺的 models/ 就挡住 cwd/models
    //（旧 model_dir 只看 is_dir）。
    let cands = model_candidates();
    let mut handle: Option<ModelHandle> = None;
    let mut errs: Vec<String> = Vec::new();
    for dir in &cands {
        match local_handle(dir) {
            Ok(h) => {
                handle = Some(h);
                break;
            }
            Err(e) => errs.push(format!("{}: {e:#}", dir.display())),
        }
    }
    let handle = handle.ok_or_else(|| {
        anyhow::anyhow!(
            "找不到可用的 models/（发行包自带它；自己编译先跑 `upmix-core --prepare-model`）。尝试过：{}",
            if errs.is_empty() {
                cands
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join("；")
            } else {
                errs.join("；")
            }
        )
    })?;
    if handle.manifest.sample_rate != 44100 {
        anyhow::bail!(
            "模型 manifest.sample_rate={}（引擎要求 44100）",
            handle.manifest.sample_rate
        );
    }
    if handle.manifest.window != ENGINE_WINDOW {
        anyhow::bail!(
            "模型与引擎版本不匹配：manifest.window={}，引擎固定需要 {ENGINE_WINDOW}（请重新准备模型）",
            handle.manifest.window
        );
    }

    // 引擎只拉一次。以前这里是裸调 preload：批量模式下每个文件都会重建一遍
    // ORT 会话（见 load_engine 的说明），Windows 上第二个文件就闪退。
    run_once(&ENGINE_ONCE, || load_engine(&handle)).map_err(|e| anyhow::anyhow!("{e}"))?;

    let mf = stem_splitter_core::core::engine::manifest();
    if mf.sample_rate != 44100 {
        anyhow::bail!("模型要求 44.1kHz，manifest 里写的是 {}", mf.sample_rate);
    }
    let win = mf.window;
    let hop = mf.hop;
    if !(win > 0 && hop > 0 && hop <= win) {
        anyhow::bail!("manifest 里的 window/hop 不合法: {win}/{hop}");
    }
    let names: Vec<String> = if mf.stems.is_empty() {
        vec![
            "vocals".into(),
            "drums".into(),
            "bass".into(),
            "other".into(),
        ]
    } else {
        mf.stems.clone()
    };
    // 不能按位置 fallback 猜四轨：stems 缺项时旧实现索引越界，换名时把 drums 当
    // vocals 静默错位。必须四个名字都在，否则明确报错（列出实际 stems）。
    let find_stem = |key: &str| -> Result<usize> {
        names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(key))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "模型 manifest.stems={names:?} 缺少 '{key}'；必须包含 vocals/drums/bass/other"
                )
            })
    };
    let (vi, di, bi, oi) = (
        find_stem("vocals")?,
        find_stem("drums")?,
        find_stem("bass")?,
        find_stem("other")?,
    );

    // 内存预警：整首 PCM 在内存里反复以 f32/f64 拷贝，30 分钟级输入会 OOM（Linux 上
    // 通常是直接进程被杀）。先用 MemAvailable 估一下，不够就明确报错而不是被 OOM 干掉。
    if let Some(avail) = available_mem_bytes() {
        // 输入 f64(2×8) + f32 输入(2×4) + 四轨 f32(8×4) + 四轨 f64 输出(8×8) ≈ 120 B/帧
        let est = (buf.num_frames() as u64).saturating_mul(120);
        if est > avail.saturating_sub(avail / 5) {
            anyhow::bail!(
                "自动分离内存不足：{:.1} 分钟音频预计需要约 {:.1} GB，当前可用 {:.1} GB。请改用快速模式，或把音频分段处理。",
                buf.num_frames() as f64 / 44100.0 / 60.0,
                est as f64 / 1e9,
                avail as f64 / 1e9
            );
        }
    }

    let (src_l, src_r) = to_stereo_f32(buf);
    let n = src_l.len();

    let mut out: [Vec<f32>; 8] = std::array::from_fn(|_| vec![0f32; n]);
    // 三角窗 + 重叠相加（hop = win/2）：相邻两窗权重和恒为 1。
    // 旧代码每个窗口只取前 hop 个样本直接拼接（丢弃重叠、无交叉淡化）→ 每窗边界一次硬切。
    let mut weight = vec![0f32; win.max(1)];
    for (i, w) in weight.iter_mut().enumerate() {
        let t = (i as f32 + 0.5) / (win as f32).max(1.0);
        *w = 1.0 - (2.0 * t - 1.0).abs();
    }
    let mut wsum = vec![0f32; n];

    let mut left = vec![0f32; win];
    let mut right = vec![0f32; win];
    let mut pos = 0usize;
    let total_windows = (n + hop - 1) / hop;
    let mut done_windows = 0usize;
    while pos < n {
        for i in 0..win {
            let f = pos + i;
            if f < n {
                left[i] = src_l[f];
                right[i] = src_r[f];
            } else {
                left[i] = 0.0;
                right[i] = 0.0;
            }
        }

        let window = stem_splitter_core::core::engine::run_window_demucs(&left, &right)
            .map_err(|e| anyhow::anyhow!("推理失败: {e}"))?;
        let n_stems = window.shape()[0];
        if [vi, di, bi, oi].iter().any(|&i| i >= n_stems) {
            anyhow::bail!(
                "模型输出只有 {n_stems} 轨，但 manifest 需要 vocals/drums/bass/other 4 轨（索引越界）"
            );
        }
        let t_out = window.shape()[2];
        let take = win.min(t_out).min(n - pos);
        for i in 0..take {
            wsum[pos + i] += weight[i];
        }
        // window 的 shape 是 [stem, 声道, 时间]：声道 0 是 L、1 是 R。
        for (k, src_idx) in [vi, di, bi, oi].iter().enumerate() {
            for i in 0..take {
                let w = weight[i];
                out[k * 2][pos + i] += w * window[(*src_idx, 0, i)];
                out[k * 2 + 1][pos + i] += w * window[(*src_idx, 1, i)];
            }
        }
        pos += hop;
        done_windows += 1;
        progress(done_windows, total_windows);
    }
    // 按权重和归一（中间恒为 1；只有首尾最后/最初半窗会 < 1）。
    for (i, w) in wsum.iter().enumerate() {
        if *w > 1e-6 {
            let inv = 1.0 / *w;
            for ch in out.iter_mut() {
                ch[i] *= inv;
            }
        } else {
            for ch in out.iter_mut() {
                ch[i] = 0.0;
            }
        }
    }

    // 每个 stem 拼成双声道缓冲：data[0] = L，data[1] = R。
    let mk = |l: Vec<f32>, r: Vec<f32>| AudioBuffer {
        sample_rate: 44100,
        bits_per_sample: 32,
        data: vec![
            l.iter().map(|&x| x as f64).collect(),
            r.iter().map(|&x| x as f64).collect(),
        ],
    };

    let mut it = out.into_iter();
    Ok(StemAudio {
        vocals: mk(it.next().unwrap(), it.next().unwrap()),
        drums: mk(it.next().unwrap(), it.next().unwrap()),
        bass: mk(it.next().unwrap(), it.next().unwrap()),
        other: mk(it.next().unwrap(), it.next().unwrap()),
    })
}

/// Linux 上读 /proc/meminfo 的 MemAvailable（字节）；其它平台返回 None（跳过检查）。
fn available_mem_bytes() -> Option<u64> {
    let txt = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in txt.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb * 1024);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 闸门必须只放行一次——批量闪退就是因为它以前没闸门，每个文件都重建
    /// 一遍 ORT 会话。这个测试盯的是 `separate()` 实际使用的那段机制。
    #[test]
    fn run_once_calls_the_loader_exactly_once() {
        let slot: OnceLock<Result<(), String>> = OnceLock::new();
        let calls = AtomicUsize::new(0);

        for _ in 0..5 {
            run_once(&slot, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "加载器被跑了不止一次");

        // 换一个闭包也不能再跑：证明真的在复用第一次的结果。
        run_once(&slot, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "第二次的闭包仍然被执行了");
    }

    /// 失败也要记住：不能每个文件都重来一遍加载模型这种重活。
    #[test]
    fn run_once_caches_failure_without_retrying() {
        let slot: OnceLock<Result<(), String>> = OnceLock::new();
        let calls = AtomicUsize::new(0);
        let boom = |c: &AtomicUsize| -> Result<(), String> {
            c.fetch_add(1, Ordering::SeqCst);
            Err("模型读不了".to_string())
        };

        let e1 = run_once(&slot, || boom(&calls)).unwrap_err();
        let e2 = run_once(&slot, || boom(&calls)).unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "失败后又被重试了一次");
        assert_eq!(e1, "模型读不了");
        assert_eq!(e2, "模型读不了");
    }
}
