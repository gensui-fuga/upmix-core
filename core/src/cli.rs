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
use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches, Parser};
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

    /// 指定若干输入文件逐个处理（GUI 多选/脚本用；不扫描目录）。
    /// 可重复：--inputs a.flac --inputs b.wav
    #[arg(long = "inputs")]
    pub inputs: Vec<PathBuf>,

    /// 不自动把「非标准 flac/wav」输入（如 LX 下载的错后缀/怪封装）先转成无损 FLAC 再上混。
    #[arg(long)]
    pub no_preprocess: bool,

    /// 处理这个目录下的所有音频文件。
    #[arg(long)]
    pub batch: Option<PathBuf>,

    /// Output directory (default: next to each source file).
    /// With --prepare-model: the directory to write the model files into.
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

    /// Demucs model name (auto mode, only used with --external-demucs;
    /// the built-in engine is fixed to htdemucs_ort_v1).
    #[arg(long, default_value = "htdemucs")]
    pub model: String,

    /// Parallel jobs for demucs (auto mode, only used with --external-demucs). Default: all cores.
    #[arg(long)]
    pub jobs: Option<usize>,

    /// Cache directory for separated stems (auto mode); reused on re-runs
    /// (works for both the built-in engine and --external-demucs).
    #[arg(long)]
    pub stem_cache: Option<PathBuf>,

    // ---- fast-mode tuning ----
    #[arg(long, default_value_t = 4096)]
    pub win_size: usize,
    #[arg(long, default_value_t = -3.0, allow_negative_numbers = true)]
    pub lfe_gain_db: f64,
    #[arg(long, default_value_t = 150.0, allow_negative_numbers = true)]
    pub lfe_high_hz: f64,
    #[arg(long, default_value_t = -3.0, allow_negative_numbers = true)]
    pub surround_gain_db: f64,
    #[arg(long, default_value_t = 12.0, allow_negative_numbers = true)]
    pub surround_delay_ms: f64,
    #[arg(long, default_value_t = 200.0, allow_negative_numbers = true)]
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
    #[arg(long, default_value_t = 1.0, allow_negative_numbers = true)]
    pub vocal_center: f64,
    /// auto 模式：人声宽度（默认 0.30）。
    #[arg(long, default_value_t = 0.30, allow_negative_numbers = true)]
    pub vocal_width: f64,
    /// auto 模式：鼓组居中量（默认 0.15）。
    #[arg(long, default_value_t = 0.15, allow_negative_numbers = true)]
    pub drum_center: f64,
    /// auto 模式：other 轨环绕量（默认 0.60）。
    #[arg(long, default_value_t = 0.60, allow_negative_numbers = true)]
    pub other_surround: f64,
    /// auto 模式：LFE 增益 dB（默认 -3）。
    #[arg(long, default_value_t = -3.0, allow_negative_numbers = true)]
    pub auto_lfe_gain_db: f64,
    /// auto 模式：LFE 分频 Hz（默认 150）。
    #[arg(long, default_value_t = 150.0, allow_negative_numbers = true)]
    pub auto_lfe_hz: f64,

    /// 给 GUI 用的结构化进度：stderr 每行 `@@upmix {"stage":"…","progress":0.42}`。
    /// --batch 时 stage 带 `[i/N]` 前缀，progress 是整批的总体进度；耗时不确定的
    /// 分离阶段只发 stage、不带 progress 字段。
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

    /// 推理后端：auto | cpu | cuda | directml | coreml（仅 --mode auto 生效；
    /// fast 模式走 STFT，不使用推理引擎，这一项被忽略）。
    /// auto 交给程序自己探测（失败会退回 CPU，最稳）；其余为强制指定，
    /// 当前构建不支持或本机没有对应硬件时会直接报错并说明原因。
    #[arg(long, default_value = "auto")]
    pub backend: String,

    /// CUDA 用第几块显卡（从 0 开始；仅 --mode auto 下 --backend cuda 或
    /// auto 后端探 CUDA 时有意义）。
    #[arg(long)]
    pub gpu_device: Option<u32>,

    /// 静默：隐藏进度、逐文件行与报告；错误与批量汇总仍输出。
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
    // 用 ArgMatches 而不是 Cli::parse()，是为了知道 --format 是用户显式给的还是
    // 默认值：只有显式冲突（--format flac + -o x.wav）才报错；只给 -o x.wav 而
    // --format 仍是默认 flac 时，格式按扩展名走（正常用法，不能误伤）。
    let matches = Cli::command().get_matches();
    let cli = Cli::from_arg_matches(&matches).expect("clap 已成功解析参数");
    let format_explicit = matches.value_source("format") == Some(ValueSource::CommandLine);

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
        if !cli.inputs.is_empty() {
            bail!("--batch 与 --inputs 不能同时给（--batch 处理整个目录）");
        }
    }
    if !cli.inputs.is_empty() {
        if cli.input.is_some() {
            bail!("--inputs 与位置参数 INPUT 不能同时给");
        }
        if cli.output.is_some() {
            bail!("--inputs 与 --output 不能同时给（多文件输出用 --outdir）");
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
    // 输出路径/格式提前校验：别等整段 STFT 跑完才在写盘时喊 unsupported output
    // format，也别把 --format 与 -o 扩展名的冲突静默按 -o 处理。
    if let Some(out) = &cli.output {
        let ext = ext_of(out);
        match ext.as_str() {
            "flac" | "wav" | "wave" => {}
            "" => bail!("--output 没有扩展名：{}（要 .flac 或 .wav）", out.display()),
            other => bail!("--output 的扩展名 '.{other}' 不支持（要 .flac 或 .wav）"),
        }
        if format_explicit {
            let ext_fmt = if ext == "wave" { "wav" } else { ext.as_str() };
            if ext_fmt != cli.format.as_str() {
                bail!(
                    "--format {} 与 --output 的扩展名 .{} 冲突；去掉 --format（输出格式跟随扩展名）或改输出文件名",
                    cli.format,
                    ext
                );
            }
        }
    }

    // 跨模式参数提示：只在值偏离默认值时提示（默认参数不刷 warning）。
    let note = |m: &str| {
        if !cli.quiet {
            eprintln!("warning: {m}");
        }
    };
    if !cli.prepare_model {
        let eps = 1e-12;
        if cli.mode == "auto" {
            if (cli.lfe_gain_db + 3.0).abs() > eps {
                note("--lfe-gain-db 只在 fast 模式生效；auto 模式请用 --auto-lfe-gain-db");
            }
            if (cli.lfe_high_hz - 150.0).abs() > eps {
                note("--lfe-high-hz 只在 fast 模式生效");
            }
            if (cli.surround_gain_db + 3.0).abs() > eps {
                note("--surround-gain-db 只在 fast 模式生效");
            }
            if (cli.surround_delay_ms - 12.0).abs() > eps {
                note("--surround-delay-ms 只在 fast 模式生效");
            }
            if (cli.surround_low_hz - 200.0).abs() > eps {
                note("--surround-low-hz 只在 fast 模式生效");
            }
            if (cli.vocal_boost_db - 2.0).abs() > eps {
                note("--vocal-boost-db 只在 fast 模式生效");
            }
            if cli.no_decorrelate {
                note("--no-decorrelate 只在 fast 模式生效");
            }
            if cli.win_size != 4096 {
                note("--win-size 只在 fast 模式生效");
            }
            if normalize != NormalizeMode::Peak {
                note("--normalize 只在 fast 模式生效（auto 输出最后统一按峰值归一）");
            }
            if !cli.external_demucs {
                if cli.model != "htdemucs" {
                    note("--model 只对 --external-demucs 生效；内置引擎固定 htdemucs_ort_v1");
                }
                if cli.jobs.is_some() {
                    note("--jobs 只对 --external-demucs 生效；内置引擎忽略");
                }
                if cli.demucs != "demucs" {
                    note("--demucs 只对 --external-demucs 生效");
                }
            }
        } else {
            if (cli.vocal_center - 1.0).abs() > eps {
                note("--vocal-center 只在 --mode auto 生效");
            }
            if (cli.vocal_width - 0.30).abs() > eps {
                note("--vocal-width 只在 --mode auto 生效");
            }
            if (cli.drum_center - 0.15).abs() > eps {
                note("--drum-center 只在 --mode auto 生效");
            }
            if (cli.other_surround - 0.60).abs() > eps {
                note("--other-surround 只在 --mode auto 生效");
            }
            if (cli.auto_lfe_gain_db + 3.0).abs() > eps {
                note("--auto-lfe-gain-db 只在 --mode auto 生效；fast 模式用 --lfe-gain-db");
            }
            if (cli.auto_lfe_hz - 150.0).abs() > eps {
                note("--auto-lfe-hz 只在 --mode auto 生效；fast 模式用 --lfe-high-hz");
            }
            if cli.keep_stems {
                note("--keep-stems 只在 --mode auto 生效");
            }
            if cli.stem_cache.is_some() {
                note("--stem-cache 只在 --mode auto 生效");
            }
            if cli.external_demucs {
                note("--external-demucs 只在 --mode auto 生效");
            }
        }
        if cli.skip_existing && cli.batch.is_none() && cli.inputs.is_empty() {
            note("--skip-existing 只在 --batch 模式生效");
        }
    }

    // 后端选择：只接受已知 id，并且要求当前构建/本机真的可行——否则宁可现在
    // 报错，也不要等到推理中途吃一个 "Failed to activate forced execution
    // provider"。fast 模式走 STFT、不用推理引擎，不校验也不生效（以前 fast
    // 传 --backend cuda 会被拦下，--gpu-device 又被静默忽略）。
    match crate::backend::Backend::from_id(&cli.backend) {
        None => bail!(
            "unknown --backend '{}' (auto|cpu|cuda|directml|coreml)",
            cli.backend
        ),
        Some(b) => {
            if cli.mode == "auto" {
                crate::backend::set_backend(b, cli.gpu_device)
                    .map_err(|e| anyhow::anyhow!("--backend {} 不可用：{e}", cli.backend))?;
            } else {
                if b != crate::backend::Backend::Auto {
                    note("--backend 只在 --mode auto 生效（fast 模式不走推理引擎）");
                }
                if cli.gpu_device.is_some() {
                    note("--gpu-device 只在 --mode auto 生效（fast 模式不走推理引擎）");
                }
            }
        }
    }

    // 打包用：把内置分离的模型先下到本地缓存就退出（CI 用它把模型收进发行包）。
    // 放在全部参数/后端校验之后：旧实现把它放最前面，--mode bogus / --win-size
    // 1000 之类全被绕过直接开始下模型。
    if cli.prepare_model {
        let out = cli
            .outdir
            .clone()
            .unwrap_or_else(|| PathBuf::from("models"));
        crate::builtin_sep::prepare_model(&out)?;
        eprintln!("[model] 已写入 {}", out.display());
        return Ok(());
    }

    let t0 = Instant::now();
    if let Some(dir) = &cli.batch {
        run_batch(&cli, normalize, dir, t0)
    } else if !cli.inputs.is_empty() {
        run_files(&cli, normalize, &cli.inputs, t0)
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
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".to_string());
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
    used: &mut std::collections::HashSet<String>,
) -> PathBuf {
    if used.contains(&path_key(&out)) {
        let dir = out
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let stem = input
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "output".to_string());
        let mut n = 2u32;
        loop {
            out = dir.join(format!("{stem} ({n})_5.1.{format}"));
            if !used.contains(&path_key(&out)) {
                break;
            }
            n += 1;
        }
    }
    used.insert(path_key(&out));
    out
}

/// 输出路径去重用的 key：Windows/macOS 的大小写不敏感文件系统上
/// `Song_5.1.flac` 与 `song_5.1.flac` 是同一条路径，必须视为冲突（旧实现按
/// 字节比较，第二首会覆盖第一首）。其它系统按原样字符串比较。
fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    #[cfg(any(windows, target_os = "macos"))]
    {
        s.to_lowercase()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        s
    }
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
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if stem.ends_with("_5.1") {
            // 可能是上混产物，也可能是用户自己的 demo_5.1.flac（无法区分，保守跳过）。
            // 至少说一声，别像以前那样一行日志都没有、静默漏歌。
            if !cli.quiet {
                eprintln!("skip (name ends with _5.1): {}", p.display());
            }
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
    run_many(cli, normalize, &files, &format!(" in {}", dir.display()), t0)
}

/// `--inputs a --inputs b ...`：逐个处理显式给出的文件（等同批量但跳过目录扫描/过滤）。
fn run_files(cli: &Cli, normalize: NormalizeMode, inputs: &[PathBuf], t0: Instant) -> Result<()> {
    if inputs.is_empty() {
        bail!("--inputs 没有给任何文件");
    }
    run_many(cli, normalize, inputs, "", t0)
}

fn run_many(
    cli: &Cli,
    normalize: NormalizeMode,
    files: &[PathBuf],
    label: &str,
    t0: Instant,
) -> Result<()> {
    if !cli.quiet {
        eprintln!("batch: {} file(s){}", files.len(), label);
    }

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
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (i, input) in files.iter().enumerate() {
        let base = default_output(input, cli.outdir.as_deref(), &cli.format);
        if pre_existing[i] {
            // 记进 used：后面的 song.wav 即使要走 (2) 也不能回头覆盖这个已存在的 base。
            used.insert(path_key(&base));
            if !cli.quiet {
                eprintln!(
                    "[{}/{}] skip (exists): {}",
                    i + 1,
                    files.len(),
                    base.display()
                );
            }
            continue;
        }
        let out = unique_output(base, input, &cli.format, &mut used);
        if !cli.quiet {
            eprintln!("[{}/{}] {}", i + 1, files.len(), input.display());
        }
        // 让 --progress 的 stage 带上 [i/N] 前缀、progress 映射成整批总体进度。
        BATCH_POS.with(|c| c.set(Some((i + 1, files.len()))));
        match process_one(cli, normalize, input, &out, false, Instant::now()) {
            Ok(()) => ok += 1,
            Err(e) => {
                failed += 1;
                // 失败行始终输出（即使 --quiet），并带上输入名：quiet 下没有 [i/N] 行。
                eprintln!("  ! failed: {}: {e:#}", input.display());
            }
        }
    }
    BATCH_POS.with(|c| c.set(None));
    // 汇总始终输出（脚本/CI 靠这行拿计数；--quiet 只压掉逐文件行与报告）。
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

thread_local! {
    /// 当前批处理位置 (i+1, N)；非批处理为 None。emit_progress 用它把每个文件的
    /// 0..1 进度映射成整批总体进度，并给 stage 加 [i/N] 前缀（旧实现批处理时
    /// 强制 progress=None，GUI 只能一直显示不确定态）。
    static BATCH_POS: std::cell::Cell<Option<(usize, usize)>> =
        std::cell::Cell::new(None);
}

/// `--progress`：给 GUI 的结构化进度行。批处理时 stage 带 `[i/N]` 前缀、
/// progress 是整批总体进度；分离等耗时不确定阶段只发 stage（不带 progress）。
fn emit_progress(cli: &Cli, stage: &str, progress: Option<f64>) {
    if !cli.progress {
        return;
    }
    let pos = BATCH_POS.with(|c| c.get());
    let (stage_text, p) = match pos {
        Some((idx, total)) if total > 0 => {
            let full = format!("[{idx}/{total}] {stage}");
            let p = progress.map(|f| ((idx - 1) as f64 + f.clamp(0.0, 1.0)) / total as f64);
            (full, p)
        }
        _ => (stage.to_string(), progress),
    };
    match p {
        Some(p) => eprintln!(
            "@@upmix {{\"stage\":\"{}\",\"progress\":{:.4}}}",
            json_escape(&stage_text),
            p.clamp(0.0, 1.0)
        ),
        None => eprintln!("@@upmix {{\"stage\":\"{}\"}}", json_escape(&stage_text)),
    }
}

fn probe_bits(path: &Path) -> Option<u32> {
    match ext_of(path).as_str() {
        "wav" | "wave" => hound::WavReader::open(path).ok().map(|r| {
            let s = r.spec();
            // wav::read 把 8-bit 整数读入后升为 16-bit 容器；hint 要跟实际解码
            // 位深一致，否则外挂 demucs 的 stems 会被标成 8-bit 导致写 WAV 失败。
            if s.sample_format == hound::SampleFormat::Int && s.bits_per_sample == 8 {
                16
            } else {
                s.bits_per_sample as u32
            }
        }),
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
        if !parent.as_os_str().is_empty() {
            if parent.exists() && !parent.is_dir() {
                bail!("输出目录 {} 已存在但不是目录", parent.display());
            }
            // 旧实现 create_dir_all(parent).ok() 吞掉失败，跑完整段处理后才报含糊的写盘错误。
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建输出目录 {} 失败", parent.display()))?;
        }
    }
    // LX Music 等下载器给出的文件有时扩展名与真实容器不符（或是有损/怪封装）：
    // 上混前先无损转成同规格 FLAC 再走正常流程；标准 flac/wav（魔数正确）不动。
    let pre = preprocess_to_flac(cli, input)?;
    let work_input = pre.as_deref().unwrap_or(input);
    // 先写同目录临时文件再 rename：中途失败/被取消不会留下半截成品，也不会碰坏已有的同名输出。
    let name = out_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let tmp = out_path.with_file_name(format!(".upmix-part-{}-{}", std::process::id(), name));
    let res = match cli.mode.as_str() {
        "fast" => run_fast(cli, normalize, work_input, &tmp, out_path, verbose, t0),
        "auto" => run_auto(cli, work_input, &tmp, out_path, verbose, t0),
        _ => unreachable!(),
    };
    let out_res = match res {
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
    };
    if let Some(p) = &pre {
        let _ = std::fs::remove_file(p);
    }
    out_res
}

/// 把非标准输入（扩展名与魔数不符、或有损/怪容器）读出来落成同采样率/同位深的无损 FLAC，
/// 返回临时文件路径；标准 flac/wav 返回 None。转换只做解码→FLAC 无损失真，不重采样。
fn preprocess_to_flac(cli: &Cli, input: &Path) -> Result<Option<PathBuf>> {
    if cli.no_preprocess {
        return Ok(None);
    }
    let ext = ext_of(input);
    use std::io::Read;
    let magic_ok = std::fs::File::open(input)
        .and_then(|mut f| {
            let mut m = [0u8; 4];
            f.read_exact(&mut m).map(|_| m)
        })
        .map(|m| {
            (ext == "flac" && &m == b"fLaC") || ((ext == "wav" || ext == "wave") && &m == b"RIFF")
        })
        .unwrap_or(false);
    // 酷狗加密歌解密后常见「魔数看着像 FLAC/RIFF 但头部/帧不标准」：flac 再让 claxon 打开一次
    // 校验 metadata 是否可解析，打不开就让它走下面的解码→标准 FLAC 转换。
    let is_standard = magic_ok
        && if ext == "flac" {
            claxon::FlacReader::open(input).is_ok()
        } else {
            true
        };
    if is_standard {
        return Ok(None);
    }
    let mut buf = crate::fileio::read_any(input)?;
    // 有损格式解码后按 16-bit 存 FLAC（本来就是 16-bit 级精度，别白涨到 24-bit 让文件胖 1.5 倍）
    if matches!(ext.as_str(), "mp3" | "m4a" | "aac" | "ogg" | "opus" | "wma") && buf.bits_per_sample > 16 {
        buf.bits_per_sample = 16;
    }
    // 关键：读入走 ffmpeg 降级时固定按 24-bit 出样本。若源本来是 16-bit（酷狗解密出来的
    // "flac" 常见），解码值会被左移 8 位——低 8 位全为 0。把位深降回真实有效位深，
    // 否则预处理生成的 temp FLAC 是 24-bit，最终 5.1 FLAC 体积多 1.5 倍还会因低位噪声压不动
    // （用户实测 22MB→237MB，异常的是别的歌 ~2 倍）。
    if buf.bits_per_sample == 24 && buf.bits_per_sample <= 24 {
        let s = AudioBuffer::scale(24);
        let low7 = buf
            .data
            .iter()
            .all(|ch| ch.iter().all(|v| ((*v * s).round() as i64 & 0xFF) == 0));
        if low7 && !buf.data.iter().all(|ch| ch.iter().all(|v| v.abs() < 1e-12)) {
            buf.bits_per_sample = 16;
        }
    }
    if buf.num_channels() == 0 {
        bail!("输入 {} 解码后没有声道", input.display());
    }
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    input.to_string_lossy().hash(&mut h);
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("track");
    let safe: String = stem.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(24).collect();
    let tmp = std::env::temp_dir().join(format!(
        "upmix-pre-{:016x}-{}.flac",
        h.finish(),
        if safe.is_empty() { "track" } else { safe.as_str() }
    ));
    if !cli.quiet {
        eprintln!(
            "[preprocess] {} 不是标准 flac/wav（.{ext}），先无损转成 FLAC（{} ch / {} Hz / {}-bit）再上混",
            input.display(),
            buf.num_channels(),
            buf.sample_rate,
            buf.bits_per_sample
        );
    }
    crate::io::flac::write(&tmp, &buf, Some(input))
        .with_context(|| format!("预处理 {} -> {} 失败", input.display(), tmp.display()))?;
    Ok(Some(tmp))
}

// ---------------------------------------------------------------- fast mode

fn run_fast(
    cli: &Cli,
    normalize: NormalizeMode,
    input: &Path,
    out_path: &Path,
    report_path: &Path,
    _verbose: bool,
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
    if !cli.quiet {
        report(report_path, &output, t0);
    }
    Ok(())
}

// ---------------------------------------------------------------- auto mode

/// `--keep-stems` / 默认临时目录的清理守卫：只有既没指定 --stem-cache、也没
/// --keep-stems 时才在 Drop 时删掉整个 base 目录。Drop 在正常返回、`?` 早退、
/// panic 展开时都会跑：旧实现只在成功末尾 remove，任一步失败/取消都会在 /tmp
/// 留下可能几百 MB 的 stems（默认目录名还只是 PID，可预测）。
struct StemDirGuard {
    path: PathBuf,
    active: bool,
}

impl Drop for StemDirGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

fn run_auto(
    cli: &Cli,
    input: &Path,
    out_path: &Path,
    report_path: &Path,
    _verbose: bool,
    t0: Instant,
) -> Result<()> {
    // --stem-cache 给定时用用户目录（保留）；默认目录改成随机名 + 0700，用
    // DirBuilder::create 而不是 create_dir_all().ok()：旧实现 PID 可预测，同机
    // 其他用户可预置同名目录/符号链接（create_dir_all 跟随已有 symlink 视为成功），
    // stems 默认 0755 别人能读。
    let cache_given = cli.stem_cache.is_some();
    let base_tmp = match &cli.stem_cache {
        Some(c) => {
            std::fs::create_dir_all(c)
                .with_context(|| format!("创建 stems 缓存目录 {} 失败", c.display()))?;
            c.clone()
        }
        None => {
            let mut last_err: Option<std::io::Error> = None;
            let mut made: Option<PathBuf> = None;
            for attempt in 0..32u32 {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let cand = std::env::temp_dir().join(format!(
                    "upmix-stems-{}-{nanos}-{attempt}",
                    std::process::id()
                ));
                let mut b = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    b.mode(0o700);
                }
                match b.create(&cand) {
                    Ok(()) => {
                        made = Some(cand);
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        last_err = Some(e);
                    }
                    Err(e) => {
                        last_err = Some(e);
                        break;
                    }
                }
            }
            made.ok_or_else(|| {
                anyhow::anyhow!(
                    "创建临时 stems 目录失败：{}",
                    last_err
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "名字反复冲突".to_string())
                )
            })?
        }
    };
    let _cleanup = StemDirGuard {
        path: base_tmp.clone(),
        active: !cache_given && !cli.keep_stems,
    };
    // 每个输入单独一个子目录（路径哈希 + 文件大小/mtime）：同批多个文件、同名不同路径、
    // 同 stem 不同扩展名都不能共用同一份 stems/缓存。--stem-cache 跨次复用时，源文件
    // 被替换（size/mtime 变化）也会得到新 key，不会复用旧歌的 stems。
    let tmp = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        input.to_string_lossy().hash(&mut h);
        if let Ok(md) = std::fs::metadata(input) {
            md.len().hash(&mut h);
            if let Ok(t) = md.modified() {
                if let Ok(d) = t.duration_since(std::time::UNIX_EPOCH) {
                    d.as_nanos().hash(&mut h);
                }
            }
        }
        let stem = input
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "track".to_string());
        let safe_stem: String = stem
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .take(64)
            .collect();
        let safe_stem = if safe_stem.is_empty() {
            "track".to_string()
        } else {
            safe_stem
        };
        base_tmp.join(format!("{}-{:016x}", safe_stem, h.finish()))
    };
    std::fs::create_dir_all(&tmp)
        .with_context(|| format!("创建 stems 临时目录 {} 失败", tmp.display()))?;
    emit_progress(cli, "读取音频", Some(0.02));

    // 源采样率/位深/声道：wav/flac 读头（便宜）；其它格式只有外挂分支需要猜
    // （内置分支迟早要 read_any）。旧实现对非 wav/flac 硬编码位深 24，16-bit 源
    // 被标成 24-bit 写出；8-bit WAV 也会被标成 8-bit 导致写 WAV 失败。
    let mut src_sr_hint = probe_sample_rate(input).filter(|&r| r > 0);
    let mut src_bits_hint = probe_bits(input);
    let mut src_channels_hint = probe_channels(input);
    if cli.external_demucs
        && (src_sr_hint.is_none() || src_bits_hint.is_none() || src_channels_hint.is_none())
    {
        match crate::fileio::read_any(input) {
            Ok(b) => {
                if src_sr_hint.is_none() && b.sample_rate > 0 {
                    src_sr_hint = Some(b.sample_rate);
                }
                if src_bits_hint.is_none() {
                    src_bits_hint = Some(b.bits_per_sample);
                }
                if src_channels_hint.is_none() {
                    src_channels_hint = Some(b.num_channels());
                }
            }
            Err(e) => {
                if !cli.quiet {
                    eprintln!(
                        "warning: 读不到 {} 的采样率/位深/声道数（{e}），按 44100 Hz/16-bit 处理",
                        input.display()
                    );
                }
            }
        }
    }
    // 外挂 demucs 的非 wav/flac 源已通过 read_any 拿到真实位深，探测失败才退回
    // 16-bit（demucs 输出默认 16-bit）；内置缓存复用拿不到解码位深时沿用旧的 24。
    let default_bits = if cli.external_demucs { 16 } else { 24 };
    let src_bits_hint = src_bits_hint.unwrap_or(default_bits).clamp(8, 32);
    // auto 模式只接受立体声：旧实现只拦 <2，6 声道 5.1 输入被静默取前两轨降级。
    if let Some(ch) = src_channels_hint {
        if ch != 2 {
            bail!("auto 模式要求立体声输入，实际 {ch} 声道（请先转成立体声）");
        }
    }

    // 分离阶段在阻塞调用之前发：旧实现在 demucs/模型跑完才 emit，耗时最长的
    // 分离期 GUI 一直停在“读取音频 0.02”。分离耗时不确定，不发 progress 字段。
    emit_progress(
        cli,
        if cli.external_demucs {
            "外挂 demucs 分离中…"
        } else {
            "内置模型分离中（推理较慢，进度条暂为不确定态）"
        },
        None,
    );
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
                if feed.num_channels() != 2 {
                    bail!(
                        "input must be stereo for auto mode, found {} channels",
                        feed.num_channels()
                    );
                }
                let s = crate::builtin_sep::separate_with_progress(&feed, |done, total| {
                    if total > 0 && (done == total || done == 1 || done % 4 == 0) {
                        let frac = 0.10 + 0.60 * (done as f64 / total as f64);
                        emit_progress(
                            cli,
                            &format!("分离中 {done}/{total} 窗（内置模型 CPU 推理）"),
                            Some(frac),
                        );
                    }
                })?;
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
    emit_progress(cli, "路由 5.1", Some(0.72));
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

    // 清理交给函数开头的 StemDirGuard（失败/panic 也会删）。--keep-stems 时
    // 四轨留在 tmp（批处理每个输入一个独立子目录，不再互相覆盖）；--quiet 也
    // 必须把目录打出来——用户明确要了保留 stems，不给路径等于没给。
    if cli.keep_stems {
        eprintln!("[auto] stems kept in {}", tmp.display());
    }
    if !cli.quiet {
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

/// 读文件的声道数（wav/flac 读头；其他格式返回 None，由调用方决定是否解码探测）。
fn probe_channels(path: &Path) -> Option<usize> {
    match ext_of(path).as_str() {
        "wav" | "wave" => hound::WavReader::open(path)
            .ok()
            .map(|r| r.spec().channels as usize),
        "flac" => claxon::FlacReader::open(path)
            .ok()
            .map(|r| r.streaminfo().channels as usize),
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
