//! Command-line interface for upmix-core.
//!
//! Modes: `fast` (STFT) or `auto` (Demucs stem separation). Runs on a single
//! file, or over a whole directory with `--batch`. Output goes next to the
//! source, or into `--outdir`. Source metadata (tags, lyrics, cover art) is
//! carried into the output.

use crate::io::pcm::AudioBuffer;
use crate::io::wav;
use crate::upmix::{NormalizeMode, UpmixConfig, Upmixer};
use anyhow::{bail, Context, Result};
use clap::Parser;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Parser, Debug)]
#[command(
    name = "upmix-core",
    version,
    about = "Stereo -> 5.1 upmixer (fast STFT or auto stem-separation)"
)]
pub struct Cli {
    /// 输入文件（flac/wav/mp3/m4a/ogg/opus…，其他格式交给自带 ffmpeg），必须
    /// 是立体声。用 --batch 时省略此项。
    pub input: Option<PathBuf>,

    /// 处理这个目录下的所有音频文件。
    #[arg(long)]
    pub batch: Option<PathBuf>,

    /// Output directory (default: next to each source file).
    #[arg(long)]
    pub outdir: Option<PathBuf>,

    /// Output file for single-input mode. Format follows the extension.
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Processing mode: `fast` (STFT) or `auto` (Demucs stem separation).
    #[arg(long, default_value = "fast")]
    pub mode: String,

    /// Path to the `demucs` executable (only with --external-demucs).
    #[arg(long, default_value = "demucs")]
    pub demucs: String,

    /// 用外挂的 Python demucs 而不是内置引擎（需要自己装 demucs）。
    #[arg(long)]
    pub external_demucs: bool,

    /// 只把内置分离的模型下载到本地缓存，不处理音频。打包时用。
    #[arg(long)]
    pub prepare_model: bool,

    /// Demucs model name (auto mode).
    #[arg(long, default_value = "htdemucs")]
    pub model: String,

    /// Parallel jobs for demucs (auto mode). Default: all cores.
    #[arg(long)]
    pub jobs: Option<usize>,

    /// Cache directory for separated stems (auto mode); reused on re-runs.
    #[arg(long)]
    pub stem_cache: Option<PathBuf>,

    // ---- fast-mode tuning ----
    #[arg(long, default_value_t = 4096)]
    pub win_size: usize,
    #[arg(long, default_value_t = -3.0, allow_negative_numbers = true)]
    pub lfe_gain_db: f64,
    #[arg(long, default_value_t = 150.0)]
    pub lfe_high_hz: f64,
    #[arg(long, default_value_t = -3.0, allow_negative_numbers = true)]
    pub surround_gain_db: f64,
    #[arg(long, default_value_t = 12.0)]
    pub surround_delay_ms: f64,
    #[arg(long, default_value_t = 200.0)]
    pub surround_low_hz: f64,
    #[arg(long, default_value_t = 2.0, allow_negative_numbers = true)]
    pub vocal_boost_db: f64,
    /// Headroom mode: peak | none | limiter.
    #[arg(long, default_value = "peak")]
    pub normalize: String,
    #[arg(long)]
    pub no_decorrelate: bool,

    // ---- auto-mode routing ----
    /// auto 模式：人声居中量（0 = 不推中置；默认 1.0）。
    #[arg(long, default_value_t = 1.0)]
    pub vocal_center: f64,
    /// auto 模式：人声宽度（默认 0.30）。
    #[arg(long, default_value_t = 0.30)]
    pub vocal_width: f64,
    /// auto 模式：鼓组居中量（默认 0.15）。
    #[arg(long, default_value_t = 0.15)]
    pub drum_center: f64,
    /// auto 模式：other 轨环绕量（默认 0.60）。
    #[arg(long, default_value_t = 0.60)]
    pub other_surround: f64,
    /// auto 模式：LFE 增益 dB（默认 -3）。
    #[arg(long, default_value_t = -3.0, allow_negative_numbers = true)]
    pub auto_lfe_gain_db: f64,
    /// auto 模式：LFE 分频 Hz（默认 150）。
    #[arg(long, default_value_t = 150.0)]
    pub auto_lfe_hz: f64,

    /// 给 GUI 用的结构化进度：stderr 每行 `@@upmix {"stage":"…","progress":0.42}`。
    #[arg(long)]
    pub progress: bool,

    /// Keep intermediate separated stems (auto mode).
    #[arg(long)]
    pub keep_stems: bool,

    /// Output extension/container: flac | wav.
    #[arg(long, default_value = "flac")]
    pub format: String,

    /// Skip files whose output already exists (batch).
    #[arg(long)]
    pub skip_existing: bool,

    /// 推理后端：auto | cpu | cuda | directml | coreml。
    /// auto 交给程序自己探测（失败会退回 CPU，最稳）；其余为强制指定，
    /// 当前构建不支持或本机没有对应硬件时会直接报错并说明原因。
    #[arg(long, default_value = "auto")]
    pub backend: String,

    /// CUDA 用第几块显卡（从 0 开始，仅 --backend cuda 时有意义）。
    #[arg(long)]
    pub gpu_device: Option<u32>,

    #[arg(short, long)]
    pub quiet: bool,
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn write_any(path: &Path, buf: &AudioBuffer, source: Option<&Path>) -> Result<()> {
    // 这里曾经有一份和 fileio::write_any 平行的实现，结果两边各自演化：
    // 这个版本把 WAV 的 source 参数丢了，于是 `--format wav` 出来的文件永远
    // 没有标签。统一走 fileio，别再分叉。
    crate::fileio::write_any(path, buf, source)
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();

    // 打包用：把内置分离的模型先下到本地缓存就退出（CI 用它把模型收进发行包）。
    if cli.prepare_model {
        let out = cli
            .outdir
            .clone()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("models"));
        crate::builtin_sep::prepare_model(&out)?;
        eprintln!("[model] 已写入 {}", out.display());
        return Ok(());
    }

    let normalize = match cli.normalize.as_str() {
        "peak" => NormalizeMode::Peak,
        "none" => NormalizeMode::None,
        "limiter" => NormalizeMode::Limiter,
        other => bail!("unknown --normalize mode '{other}' (peak|none|limiter)"),
    };
    if !matches!(cli.mode.as_str(), "fast" | "auto") {
        bail!("unknown --mode '{}' (fast|auto)", cli.mode);
    }
    if !matches!(cli.format.as_str(), "flac" | "wav") {
        bail!("unknown --format '{}' (flac|wav)", cli.format);
    }
    // Stft::new 里是 assert（会 panic）。CLI 收外部输入，这里提前给明白的报错。
    if !cli.win_size.is_power_of_two() || !(256..=65536).contains(&cli.win_size) {
        bail!(
            "--win-size 必须是 2 的幂且在 256..=65536 之间（当前 {}）",
            cli.win_size
        );
    }
    if cli.batch.is_some() {
        if cli.input.is_some() {
            bail!("--batch 与位置参数 INPUT 不能同时给（批量只处理 --batch 目录）");
        }
        if cli.output.is_some() {
            bail!("--batch 与 --output 不能同时给（批量输出用 --outdir）");
        }
    }
    if !cli.lfe_gain_db.is_finite()
        || !cli.surround_gain_db.is_finite()
        || !cli.vocal_boost_db.is_finite()
        || !cli.lfe_high_hz.is_finite()
        || !cli.surround_delay_ms.is_finite()
        || !cli.surround_low_hz.is_finite()
    {
        bail!("fast 模式数值参数必须是有限数（不能是 NaN / Inf）");
    }
    if !(-60.0..=24.0).contains(&cli.lfe_gain_db) || !(-60.0..=24.0).contains(&cli.surround_gain_db) {
        bail!("--lfe-gain-db / --surround-gain-db 需在 -60..=24 dB");
    }
    if !(-24.0..=24.0).contains(&cli.vocal_boost_db) {
        bail!("--vocal-boost-db 需在 -24..=24 dB");
    }
    if !(20.0..=20000.0).contains(&cli.lfe_high_hz) || !(20.0..=20000.0).contains(&cli.surround_low_hz) {
        bail!("--lfe-high-hz / --surround-low-hz 需在 20..=20000 Hz");
    }
    if !(0.0..=200.0).contains(&cli.surround_delay_ms) {
        bail!("--surround-delay-ms 需在 0..=200 ms");
    }
    for (name, v, lo, hi) in [
        ("--vocal-center", cli.vocal_center, 0.0, 2.0),
        ("--vocal-width", cli.vocal_width, 0.0, 1.0),
        ("--drum-center", cli.drum_center, 0.0, 1.0),
        ("--other-surround", cli.other_surround, 0.0, 2.0),
        ("--auto-lfe-gain-db", cli.auto_lfe_gain_db, -60.0, 24.0),
        ("--auto-lfe-hz", cli.auto_lfe_hz, 20.0, 20000.0),
    ] {
        if !v.is_finite() || v < lo || v > hi {
            bail!("{name} 需在 {lo}..={hi} 之间（当前 {v}）");
        }
    }
    // 后端选择：只接受已知 id，并且要求当前构建/本机真的可行——否则宁可现在
    // 报错，也不要等到推理中途吃一个 "Failed to activate forced execution
    // provider"。
    match crate::backend::Backend::from_id(&cli.backend) {
        Some(b) => crate::backend::set_backend(b, cli.gpu_device)
            .map_err(|e| anyhow::anyhow!("--backend {} 不可用：{e}", cli.backend))?,
        None => bail!(
            "unknown --backend '{}' (auto|cpu|cuda|directml|coreml)",
            cli.backend
        ),
    }

    let t0 = Instant::now();
    if let Some(dir) = &cli.batch {
        run_batch(&cli, normalize, dir, t0)
    } else if let Some(input) = cli.input.clone() {
        let out = cli
            .output
            .clone()
            .unwrap_or_else(|| default_output(&input, cli.outdir.as_deref(), &cli.format));
        if same_file_path(&input, &out) {
            bail!(
                "输出路径与输入相同，会覆盖源文件：{}（用 --output 或 --outdir 换个位置）",
                out.display()
            );
        }
        process_one(&cli, normalize, &input, &out, true, t0)?;
        Ok(())
    } else {
        bail!("provide an input file, or --batch <dir>")
    }
}

fn default_output(input: &Path, outdir: Option<&Path>, format: &str) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let name = format!("{stem}_5.1.{format}");
    match outdir {
        Some(d) => d.join(name),
        None => input.with_file_name(name),
    }
}

/// 批量内输出路径去重：同一目录里同时有 `song.flac` 和 `song.wav` 时，两者
/// 的默认输出都叫 `song_5.1.flac`，不去重就会静默互相覆盖（GUI 的
/// `out_path_for` 早就有 (2) 后缀处理，CLI 这边一直漏着）。冲突时按 GUI
/// 同一套规则改成 `song (2)_5.1.flac`、`song (3)_5.1.flac`。
fn unique_output(
    mut out: PathBuf,
    input: &Path,
    format: &str,
    used: &mut std::collections::HashSet<PathBuf>,
) -> PathBuf {
    if used.contains(&out) {
        let dir = out
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let stem = input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("output");
        let mut n = 2u32;
        loop {
            out = dir.join(format!("{stem} ({n})_5.1.{format}"));
            if !used.contains(&out) {
                break;
            }
            n += 1;
        }
    }
    used.insert(out.clone());
    out
}

/// 两个路径是否指向同一个文件（存在就 canonicalize；输出还不存在就 canonicalize 父目录拼文件名）。
fn same_file_path(a: &Path, b: &Path) -> bool {
    fn canon(p: &Path) -> Option<PathBuf> {
        if let Ok(c) = p.canonicalize() {
            return Some(c);
        }
        let parent = p.parent().filter(|s| !s.as_os_str().is_empty()).unwrap_or(Path::new("."));
        Some(parent.canonicalize().ok()?.join(p.file_name()?))
    }
    match (canon(a), canon(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

fn run_batch(cli: &Cli, normalize: NormalizeMode, dir: &Path, t0: Instant) -> Result<()> {
    let mut files: Vec<PathBuf> = Vec::new();
    for e in std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .flatten()
    {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let ext = ext_of(&p);
        // 和 GUI 目录扫描对齐：批量只收纯音频；视频/大容器（mp4/mka/ac3/dts/wma）与隐藏文件跳过
        // （要处理这些请显式指定文件）。
        if matches!(ext.as_str(), "mp4" | "mka" | "ac3" | "dts" | "wma") {
            continue;
        }
        if p.file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.starts_with('.'))
            .unwrap_or(false)
        {
            continue;
        }
        // 以前只放行 flac/wav，把 mp3/m4a/ogg 全挡在批量之外——和“所有格式都要
        // 有元数据”矛盾。现在用统一列表。
        if !crate::fileio::is_input_ext(&ext) {
            continue;
        }
        // skip our own outputs
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if stem.ends_with("_5.1") {
            continue;
        }
        files.push(p);
    }
    files.sort();
    if files.is_empty() {
        bail!(
            "{} 里没有找到音频文件（支持 flac/wav/mp3/m4a/ogg/opus 等；批量只扫顶层，不递归子目录）",
            dir.display()
        );
    }
    eprintln!("batch: {} file(s) in {}", files.len(), dir.display());

    let mut ok = 0usize;
    let mut failed = 0usize;
    // --skip-existing 只跳过「批处理开始前就已经存在」的输出。
    // 不能在处理每个文件时现查 exists()：同 stem 的 song.flac 刚写过 song_5.1.flac，
    // 轮到 song.wav 时就会把这份「本批刚写出的」误当成旧文件跳过。
    let pre_existing: Vec<bool> = files
        .iter()
        .map(|input| {
            cli.skip_existing
                && default_output(input, cli.outdir.as_deref(), &cli.format).exists()
        })
        .collect();
    // 本批已经定下的输出路径（去重 + 防止 skip-existing 被后续同名文件覆盖）。
    let mut used: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for (i, input) in files.iter().enumerate() {
        let base = default_output(input, cli.outdir.as_deref(), &cli.format);
        if pre_existing[i] {
            // 记进 used：后面的 song.wav 即使要走 (2) 也不能回头覆盖这个已存在的 base。
            used.insert(base.clone());
            eprintln!(
                "[{}/{}] skip (exists): {}",
                i + 1,
                files.len(),
                base.display()
            );
            continue;
        }
        let out = unique_output(base, input, &cli.format, &mut used);
        eprintln!("[{}/{}] {}", i + 1, files.len(), input.display());
        match process_one(cli, normalize, input, &out, false, Instant::now()) {
            Ok(()) => ok += 1,
            Err(e) => {
                failed += 1;
                eprintln!("  ! failed: {e}");
            }
        }
    }
    eprintln!(
        "batch done: {ok} ok, {failed} failed, {:.1} s total",
        t0.elapsed().as_secs_f64()
    );
    Ok(())
}

/// JSON 字符串转义（进度协议用；只处理必要的几类字符）。
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// `--progress`：给 GUI 的结构化进度行。批处理时只发阶段文字（不冒充总进度）。
fn emit_progress(cli: &Cli, stage: &str, progress: Option<f64>) {
    if !cli.progress {
        return;
    }
    let p = if cli.batch.is_some() { None } else { progress };
    match p {
        Some(p) => eprintln!(
            "@@upmix {{\"stage\":\"{}\",\"progress\":{:.4}}}",
            json_escape(stage),
            p.clamp(0.0, 1.0)
        ),
        None => eprintln!("@@upmix {{\"stage\":\"{}\"}}", json_escape(stage)),
    }
}

fn probe_bits(path: &Path) -> Option<u32> {
    match ext_of(path).as_str() {
        "wav" | "wave" => hound::WavReader::open(path)
            .ok()
            .map(|r| r.spec().bits_per_sample as u32),
        "flac" => claxon::FlacReader::open(path)
            .ok()
            .map(|r| r.streaminfo().bits_per_sample),
        _ => None,
    }
}

fn process_one(
    cli: &Cli,
    normalize: NormalizeMode,
    input: &Path,
    out_path: &Path,
    verbose: bool,
    t0: Instant,
) -> Result<()> {
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    // 先写同目录临时文件再 rename：中途失败/被取消不会留下半截成品，也不会碰坏已有的同名输出。
    let name = out_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let tmp = out_path.with_file_name(format!(".upmix-part-{}-{}", std::process::id(), name));
    let res = match cli.mode.as_str() {
        "fast" => run_fast(cli, normalize, input, &tmp, out_path, verbose, t0),
        "auto" => run_auto(cli, input, &tmp, out_path, verbose, t0),
        _ => unreachable!(),
    };
    match res {
        Ok(()) => {
            std::fs::rename(&tmp, out_path)
                .with_context(|| format!("rename {} -> {}", tmp.display(), out_path.display()))?;
            // 写临时文件时侧车歌词被拷成了临时名（.upmix-part-…lrc），改名后按最终名重拷并删掉临时 lrc。
            crate::metadata::copy_sidecar_lyrics(out_path, input);
            let _ = std::fs::remove_file(tmp.with_extension("lrc"));
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

// ---------------------------------------------------------------- fast mode

fn run_fast(
    cli: &Cli,
    normalize: NormalizeMode,
    input: &Path,
    out_path: &Path,
    report_path: &Path,
    verbose: bool,
    t0: Instant,
) -> Result<()> {
    let cfg = UpmixConfig {
        win_size: cli.win_size,
        lfe_gain_db: cli.lfe_gain_db,
        lfe_high_hz: cli.lfe_high_hz,
        surround_gain_db: cli.surround_gain_db,
        surround_delay_ms: cli.surround_delay_ms,
        surround_low_hz: cli.surround_low_hz,
        vocal_boost_db: cli.vocal_boost_db,
        normalize,
        decorrelate: !cli.no_decorrelate,
        ..Default::default()
    };

    let buf = crate::fileio::read_any(input)?;
    buf.validate()?;
    if buf.num_channels() != 2 {
        bail!(
            "input must be stereo, found {} channels",
            buf.num_channels()
        );
    }
    emit_progress(cli, "重混中", Some(0.05));
    let mut last_frac = 0.0f64;
    let output = Upmixer::new(cfg).process_with_progress(&buf, |done, total| {
        if total > 0 {
            let frac = done as f64 / total as f64;
            if frac - last_frac >= 0.02 || frac >= 1.0 - 1e-9 {
                last_frac = frac;
                emit_progress(cli, "重混中", Some(0.05 + frac * 0.85));
            }
        }
    })?;
    emit_progress(cli, "写入输出", Some(0.92));
    write_any(out_path, &output, Some(input))?;
    emit_progress(cli, "完成", Some(1.0));
    if verbose || !cli.quiet {
        report(report_path, &output, t0);
    }
    Ok(())
}

// ---------------------------------------------------------------- auto mode

fn run_auto(
    cli: &Cli,
    input: &Path,
    out_path: &Path,
    report_path: &Path,
    verbose: bool,
    t0: Instant,
) -> Result<()> {
    let base_tmp = cli.stem_cache.clone().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("upmix-stems-{}", std::process::id()))
    });
    // 每个输入单独一个子目录（路径哈希）：同批多个文件、同名不同路径、同 stem 不同扩展名
    // 都不能共用同一份 stems/缓存。
    let tmp = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        input.to_string_lossy().hash(&mut h);
        let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("track");
        base_tmp.join(format!("{}-{:016x}", stem, h.finish()))
    };
    std::fs::create_dir_all(&tmp).ok();
    emit_progress(cli, "读取音频", Some(0.02));

    // 源采样率：wav/flac 读头（便宜）；其它格式只有内置分支顺手拿得到。
    let mut src_sr_hint = probe_sample_rate(input).filter(|&r| r > 0);
    if src_sr_hint.is_none() && cli.external_demucs {
        src_sr_hint = crate::fileio::read_any(input)
            .ok()
            .map(|b| b.sample_rate)
            .filter(|&r| r > 0);
    }
    let src_bits_hint = probe_bits(input).unwrap_or(24);

    // 默认走内置引擎（纯 Rust + ONNX Runtime），不依赖 Python / pip。
    // 想用外挂的 demucs 就加 --external-demucs。
    let wanted = if cli.external_demucs {
        if !cli.quiet {
            eprintln!(
                "[auto] separating stems with external demucs '{}' …",
                cli.model
            );
        }
        Some(demucs_separate_dir(cli, input, &tmp)?)
    } else {
        if !cli.quiet {
            eprintln!("[auto] separating with the built-in engine (htdemucs, no Python) …");
        }
        None
    };
    emit_progress(
        cli,
        if cli.external_demucs {
            "外挂 demucs 分离中…"
        } else {
            "内置模型分离中（推理较慢，进度条暂为不确定态）"
        },
        None,
    );

    let (vocals, drums, bass, other) = match wanted {
        Some(dir) => {
            // demucs 默认把 stem 存成 16-bit；按源位深标记回去，
            // 免得 24/32-bit 源被静默降位深。
            let tag = |mut b: AudioBuffer| {
                b.bits_per_sample = src_bits_hint;
                b
            };
            (
                tag(wav::read(&dir.join("vocals.wav"))?),
                tag(wav::read(&dir.join("drums.wav"))?),
                tag(wav::read(&dir.join("bass.wav"))?),
                tag(wav::read(&dir.join("other.wav"))?),
            )
        }
        None => {
            let stem_names = ["vocals.wav", "drums.wav", "bass.wav", "other.wav"];
            if cli.stem_cache.is_some() && stem_names.iter().all(|n| tmp.join(n).exists()) {
                // 显式 --stem-cache 且四轨 WAV 都在：复用上次结果，跳过模型（此前该参数对内置引擎无效）。
                if !cli.quiet {
                    eprintln!("[auto] reusing cached stems in {}", tmp.display());
                }
                emit_progress(cli, "复用 stems 缓存", Some(0.50));
                let tag = |mut b: AudioBuffer| {
                    b.bits_per_sample = src_bits_hint;
                    b
                };
                (
                    tag(wav::read(&tmp.join("vocals.wav"))?),
                    tag(wav::read(&tmp.join("drums.wav"))?),
                    tag(wav::read(&tmp.join("bass.wav"))?),
                    tag(wav::read(&tmp.join("other.wav"))?),
                )
            } else {
                // 内置离线引擎：读进来、非 44.1k 就先重采样，直接跑模型（不联网、不经文件）。
                let src = crate::fileio::read_any(input)?;
                let src_bits = src.bits_per_sample;
                src_sr_hint = Some(src.sample_rate);
                if !(4000..=768_000).contains(&src.sample_rate) {
                    bail!(
                        "源采样率 {} Hz 超出支持范围（4000–768000）",
                        src.sample_rate
                    );
                }
                let feed = if src.sample_rate == 44100 {
                    src
                } else {
                    if !cli.quiet {
                        eprintln!(
                            "[auto] resampling {} Hz -> 44100 Hz for the model",
                            src.sample_rate
                        );
                    }
                    resample(&src, 44100)
                };
                if feed.num_channels() < 2 {
                    bail!("input must be stereo for auto mode");
                }
                let s = crate::builtin_sep::separate(&feed)?;
                if cli.keep_stems || cli.stem_cache.is_some() {
                    // 以前内置分支不写盘，却还会打印 “stems kept in …”。现在真的写出来。
                    for (name, b) in [
                        ("vocals", &s.vocals),
                        ("drums", &s.drums),
                        ("bass", &s.bass),
                        ("other", &s.other),
                    ] {
                        let p = tmp.join(format!("{name}.wav"));
                        write_any(&p, b, None)
                            .with_context(|| format!("写 stems {} 失败", p.display()))?;
                    }
                }
                emit_progress(cli, "路由 5.1", Some(0.72));
                // 模型内部固定 44.1k/32bit。把“位深”标回源值，采样率后面再重采样回源；
                // 否则 24bit/192k 的原文件会被降成 32bit/44.1k。
                let tag = |mut b: AudioBuffer| {
                    b.bits_per_sample = src_bits;
                    b
                };
                (tag(s.vocals), tag(s.drums), tag(s.bass), tag(s.other))
            }
        }
    };
    let stem_sr = vocals.sample_rate;
    let bits = vocals.bits_per_sample;
    let src_sr = src_sr_hint.filter(|&r| r > 0).unwrap_or(stem_sr);
    if !(4000..=768_000).contains(&src_sr) {
        bail!("源采样率 {src_sr} Hz 超出支持范围（4000–768000）");
    }

    let stems = crate::auto::Stems {
        sample_rate: stem_sr,
        bits_per_sample: bits,
        vocals,
        drums,
        bass,
        other,
    };
    let routing = crate::auto::StemRouting {
        vocal_center: cli.vocal_center,
        vocal_width: cli.vocal_width,
        drum_center: cli.drum_center,
        other_surround: cli.other_surround,
        lfe_gain_db: cli.auto_lfe_gain_db,
        lfe_hz: cli.auto_lfe_hz,
        ..Default::default()
    };
    if !(routing.lfe_hz.is_finite() && routing.lfe_hz > 0.0 && routing.lfe_hz < stem_sr as f64 * 0.45)
        || !routing.lfe_gain_db.is_finite()
    {
        bail!(
            "auto 模式参数不合法：lfe_hz 需在 (0, {:.0}) Hz 内（当前 {}），lfe_gain_db 需为有限数（当前 {}）",
            stem_sr as f64 * 0.45,
            routing.lfe_hz,
            routing.lfe_gain_db
        );
    }
    let mut mixed = crate::auto::route(&stems, &routing)?;

    if src_sr != stem_sr {
        if !cli.quiet {
            eprintln!("[auto] resampling {} Hz -> {} Hz", stem_sr, src_sr);
        }
        mixed = resample(&mixed, src_sr);
    }

    let peak = mixed.peak();
    if peak > 1.0 {
        mixed.apply_gain(1.0 / peak);
    }
    emit_progress(cli, "写入输出", Some(0.9));
    write_any(out_path, &mixed, Some(input))?;
    emit_progress(cli, "完成", Some(1.0));

    if cli.stem_cache.is_none() && !cli.keep_stems {
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::remove_dir(&base_tmp);
    }
    // `--keep-stems` 以前只把四轨留在临时目录里、一个字都不说，用户根本
    // 不知道东西在哪。留在哪个目录必须打出来。
    if cli.keep_stems && !cli.quiet {
        eprintln!("[auto] stems kept in {}", tmp.display());
    }
    if verbose || !cli.quiet {
        report(report_path, &mixed, t0);
    }
    Ok(())
}

fn find_stems_dir(root: &Path, input: &Path, model: &str) -> Result<PathBuf> {
    let track = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("track");
    fn walk(dir: &Path, track: &str, model: &str) -> Option<PathBuf> {
        for e in std::fs::read_dir(dir).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() {
                // 缓存键必须带上模型名（demucs 的输出是 <out>/<model>/<track>/），
                // 且四轨都要在——半成品不算命中，换模型也不能复用旧 stems。
                if p.file_name().and_then(|n| n.to_str()) == Some(track)
                    && p.parent()
                        .and_then(|q| q.file_name())
                        .and_then(|n| n.to_str())
                        == Some(model)
                    && p.join("vocals.wav").exists()
                    && p.join("drums.wav").exists()
                    && p.join("bass.wav").exists()
                    && p.join("other.wav").exists()
                {
                    return Some(p);
                }
                if let Some(f) = walk(&p, track, model) {
                    return Some(f);
                }
            }
        }
        None
    }
    walk(root, track, model).with_context(|| format!("no stems found under {}", root.display()))
}

/// 外挂 demucs 的分支（只有 --external-demucs 时才走）。
fn demucs_separate_dir(cli: &Cli, input: &Path, tmp: &Path) -> Result<PathBuf> {
    if let Some(dir) = find_stems_dir(tmp, input, &cli.model)
        .ok()
        .filter(|d| d.join("vocals.wav").exists())
    {
        if !cli.quiet {
            eprintln!("[auto] reusing cached stems in {}", dir.display());
        }
        return Ok(dir);
    }
    let mut cmd = Command::new(&cli.demucs);
    cmd.arg("-n").arg(&cli.model).arg("-o").arg(tmp);
    // 国内直连 huggingface.co 基本下不动模型（会一直在 Retry），默认走镜像。
    if std::env::var_os("HF_ENDPOINT").is_none() {
        cmd.env("HF_ENDPOINT", "https://hf-mirror.com");
    }
    if std::env::var_os("HF_HUB_DISABLE_TELEMETRY").is_none() {
        cmd.env("HF_HUB_DISABLE_TELEMETRY", "1");
    }
    if let Some(j) = cli.jobs {
        cmd.arg("-j").arg(j.to_string());
    }
    let status = cmd
        .arg(input)
        .status()
        .with_context(|| format!("could not run '{}' (pip install demucs)", cli.demucs))?;
    if !status.success() {
        bail!("demucs exited with {status}");
    }
    find_stems_dir(tmp, input, &cli.model)
}

/// 读文件的采样率，纯 Rust（FLAC 用 claxon、WAV 用 hound），不依赖 ffprobe。
fn probe_sample_rate(path: &Path) -> Option<u32> {
    match ext_of(path).as_str() {
        "wav" | "wave" => hound::WavReader::open(path)
            .ok()
            .map(|r| r.spec().sample_rate),
        "flac" => claxon::FlacReader::open(path)
            .ok()
            .map(|r| r.streaminfo().sample_rate),
        _ => None,
    }
}

/// 纯 Rust 重采样（实现搬到 `dsp::resample`，GUI 也要用）。
fn resample(buf: &AudioBuffer, target_sr: u32) -> AudioBuffer {
    crate::dsp::resample::resample(buf, target_sr)
}

fn report(out_path: &Path, out: &AudioBuffer, t0: Instant) {
    let peak_db = 20.0 * out.peak().max(1e-12).log10();
    eprintln!(
        "  -> {} ({} ch, {} Hz, {}-bit) peak {:.1} dBFS  [{:.1}s]",
        out_path.display(),
        out.num_channels(),
        out.sample_rate,
        out.bits_per_sample,
        peak_db,
        t0.elapsed().as_secs_f64()
    );
}
