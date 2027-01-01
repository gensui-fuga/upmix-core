//! upmix-core: high quality stereo -> 5.1 channel upmixer.
pub mod dsp {
    pub mod biquad;
    pub mod delay;
    pub mod resample;
    pub mod stft;
}
pub mod io {
    pub mod flac;
    pub mod pcm;
    pub mod wav;
}
pub mod auto;
pub mod backend;
pub mod builtin_sep;
pub mod cli;
pub mod metadata;
pub mod upmix;

/// Format-agnostic file IO helpers shared by the CLI, TUI and Android builds.
pub mod fileio {
    use crate::io::pcm::AudioBuffer;
    use crate::io::{flac, wav};
    use anyhow::{bail, Context, Result};
    use std::path::Path;

    fn ext(path: &Path) -> String {
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
    }

    /// 找一个 ffmpeg：优先程序自己旁边的（发行包随机附带），再 PATH。
    pub fn ffmpeg_path() -> std::path::PathBuf {
        let name = if cfg!(windows) {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        };
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let p = dir.join(name);
                if p.exists() {
                    return p;
                }
            }
        }
        std::path::PathBuf::from(name)
    }

    /// 退出时无论成功失败都删掉临时 WAV（旧实现只在成功分支 remove，ffmpeg 非 0
    /// 退出/解码失败会在 /tmp 残留 `upmix-dec-*.wav`，批量失败会越积越多）。
    struct TempWavCleanup(std::path::PathBuf);
    impl Drop for TempWavCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// 用自带的 ffmpeg 把 mp3 / m4a / ogg 之类解码成 WAV 再读。
    ///
    /// `bits_hint` 是已知的源位深：>24（32-bit FLAC）时输出 pcm_s32le，保住低 8 位；
    /// 其余保持历史的 pcm_s24le（16-bit 损坏 FLAC 降级后是 24-bit，测试有断言）。
    fn decode_with_ffmpeg(path: &Path, bits_hint: Option<u32>) -> Result<AudioBuffer> {
        let ff = ffmpeg_path();
        // 临时名必须唯一：以前只带 PID，同一个进程里连着解两个文件（GUI 批量、
        // CLI 批处理）会互相覆盖，读到的可能是上一个文件的音频。
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp =
            std::env::temp_dir().join(format!("upmix-dec-{}-{nanos}.wav", std::process::id()));
        let _cleanup = TempWavCleanup(tmp.clone());
        let codec = match bits_hint {
            Some(b) if b > 24 => "pcm_s32le",
            _ => "pcm_s24le",
        };
        let out = std::process::Command::new(&ff)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(path)
            .args(["-c:a", codec])
            .arg(&tmp)
            .output();
        match out {
            Ok(o) if o.status.success() => {
                let mut b = wav::read(&tmp)
                    .with_context(|| format!("reading ffmpeg output for {}", path.display()))?;
                // ffmpeg 降级固定 pcm_s24le：16-bit 源（含酷狗解密出的不标准 16-bit "flac"）
                // 会被左移 8 位变 24-bit。若所有样本低 8 位都是 0，就是假 24-bit → 还原 16-bit；
                // 否则后续输出 5.1 FLAC 会变 24-bit：体积 ×1.5 且低位噪声让 FLAC 压不动
                // （实测 22MB→237MB 的异常文件就是这么来的）。
                if b.bits_per_sample == 24 {
                    let s = crate::io::pcm::AudioBuffer::scale(24);
                    let low8_zero = b
                        .data
                        .iter()
                        .all(|ch| ch.iter().all(|v| ((*v * s).round() as i64 & 0xFF) == 0));
                    let silent = b.data.iter().all(|ch| ch.iter().all(|v| v.abs() < 1e-12));
                    if low8_zero && !silent {
                        b.bits_per_sample = 16;
                    }
                }
                Ok(b)
            }
            Ok(o) => {
                // 旧实现把 ffmpeg 的 stderr 捕获后直接丢弃，只给一句“解不开”。
                let stderr = String::from_utf8_lossy(&o.stderr);
                let stderr = stderr.trim();
                let tail: String = stderr
                    .chars()
                    .rev()
                    .take(600)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                bail!(
                    "ffmpeg 解不开 {}（退出状态 {}）：{}",
                    path.display(),
                    o.status,
                    if tail.is_empty() { "（无 stderr 输出）" } else { &tail }
                )
            }
            Err(e) => bail!(
                "不支持 .{} 格式，而且旁边没有可用的 ffmpeg（{e}）。\n\
                 发行包里就带了一份 ffmpeg，把它和程序放在同一目录即可。",
                ext(path)
            ),
        }
    }

    /// 能被处理的输入扩展名。以前这个列表在 CLI/TUI/GUI 里各写一份，结果
    /// 批量模式只认 flac/wav，mp3/m4a/ogg 连门都进不去。这里留唯一真源。
    ///
    /// 注意：任何格式其实都能吃（其余交给自带的 ffmpeg），列出来的只是
    /// “选文件时该显示什么”。
    pub const INPUT_EXTS: &[&str] = &[
        "flac", "wav", "wave", "mp3", "m4a", "mp4", "aac", "ogg", "oga", "opus", "wma", "aiff",
        "aif", "alac", "ape", "wv", "mpc", "caf", "mka", "w64", "amr", "ac3", "dts", "m4b",
    ];

    /// 这个扩展名是不是（我们主动推荐选择器显示的）音频输入。
    pub fn is_input_ext(ext: &str) -> bool {
        let e = ext.to_ascii_lowercase();
        INPUT_EXTS.contains(&e.as_str())
    }

    /// 这个路径是不是能当作输入。
    pub fn is_input_path(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(is_input_ext)
            .unwrap_or(false)
    }

    pub fn read_any(path: &Path) -> Result<AudioBuffer> {
        match ext(path).as_str() {
            "flac" => {
                // claxon 对流严格：帧边界上读不到同步码（下载截断、流里夹了
                // 垃圾字节、文件头之后粘了别的数据）就直接报
                // "III-formed FLAC stream: frame sync code missing"。而
                // ffmpeg 的 flac 解码器会尽力容错、跳过坏帧继续解。真实世界
                // 的「有点损坏但能听」的 FLAC 很多，所以 claxon 失败时降级到
                // ffmpeg 再试一次，两个都死才报错。
                //
                // 只对 claxon::Error 降级：IO 类错误（文件根本读不了）降级也
                // 必然失败，报原始错误更有用。flac::read 用 .context() 保留了
                // source 链（见那边注释），这里的 downcast 才成立。
                flac::read(path).or_else(|e| {
                    // 只有格式/不支持类错误才值得降级；claxon::Error::IoError（文件
                    // 不存在/无权限）也被算进来时，ffmpeg 只会把原始 IO 原因吞掉、
                    // 换成一句“ffmpeg 解不开”。IO 错误直接原样返回。
                    let is_format = e.chain().any(|c| match c.downcast_ref::<claxon::Error>() {
                        Some(claxon::Error::FormatError(_))
                        | Some(claxon::Error::Unsupported(_)) => true,
                        // open() 解析 metadata 时遇到截断/乱数据常变成 IoError(UnexpectedEof/
                        // InvalidData)——那也说明文件不标准，应交给 ffmpeg 试一把
                        // （日志里那种 0.0s 失败 "opening FLAC" 就是被这里错挡掉的）。
                        Some(claxon::Error::IoError(ioe)) => matches!(
                            ioe.kind(),
                            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData
                        ),
                        _ => false,
                    });
                    if is_format {
                        // claxon 0.4.3 不支持 32-bit FLAC（帧头 tag 7 被当保留值），
                        // 但它 open 时已读到 STREAMINFO：拿源位深让 ffmpeg 用
                        // pcm_s32le 解，32-bit 源不再被 pcm_s24le 砍掉低 8 位。
                        let hint = claxon::FlacReader::open(path)
                            .ok()
                            .map(|r| r.streaminfo().bits_per_sample)
                            .filter(|&b| b > 24);
                        decode_with_ffmpeg(path, hint)
                    } else {
                        Err(e)
                    }
                })
            }
            "wav" | "wave" => wav::read(path).or_else(|e| {
                // hound 不认 20-bit、ADPCM、64-bit float、奇数长度附加 chunk 等
                // 合法/常见的 WAV；和 FLAC 一样，失败就交给 ffmpeg 再试一次。
                // 8-bit 现在由 wav::read 原生读入（见 wav.rs），不再走这里。
                decode_with_ffmpeg(path, None).map_err(|_| e)
            }),
            // 其他格式（mp3/m4a/ogg/aac…）交给自带 ffmpeg，反正它就在旁边。
            _ => decode_with_ffmpeg(path, None),
        }
    }

    pub fn write_any(path: &Path, buf: &AudioBuffer, source: Option<&Path>) -> Result<()> {
        match ext(path).as_str() {
            "flac" => flac::write(path, buf, source)?,
            "wav" | "wave" => wav::write(path, buf, source)?,
            other => bail!("unsupported output format '.{other}' (use .flac or .wav)"),
        }
        // 输入旁边的同名 .lrc 跟着输出改名（播放器按音频名找歌词）。
        if let Some(src) = source {
            crate::metadata::copy_sidecar_lyrics(path, src);
        }
        Ok(())
    }
}

pub use upmix::{UpmixConfig, Upmixer};
