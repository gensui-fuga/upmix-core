//! WAV read/write via `hound`. Integer PCM (16/24/32-bit) is preserved
//! bit-exactly; float WAV is decoded as f64. 8-bit integer PCM is decoded
//! natively and promoted to a 16-bit container (same normalized value, extra
//! low bits zero) so it no longer needs the external ffmpeg fallback.

use crate::io::pcm::AudioBuffer;
use anyhow::{bail, Context, Result};
use std::path::Path;

pub fn read(path: &Path) -> Result<AudioBuffer> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("opening WAV {}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels as usize;
    if channels == 0 {
        bail!("WAV has zero channels");
    }
    if spec.sample_rate == 0 {
        bail!("WAV has sample_rate 0（文件头非法，hound 会接受 0 Hz）");
    }
    let raw_bits = spec.bits_per_sample as u32;

    // (输出/后续处理标的位深, 归一化用的源位深)。8-bit 的 hound i32 读数已去偏移
    //（-128..127），除以 128 就是 [-1, 1)；标成 16-bit 后写 16/24/32 路径都能用。
    let (out_bits, scale_bits) = match spec.sample_format {
        hound::SampleFormat::Int if raw_bits == 8 => (16u32, 8u32),
        hound::SampleFormat::Int if matches!(raw_bits, 16 | 24 | 32) => (raw_bits, raw_bits),
        hound::SampleFormat::Int => {
            bail!("unsupported WAV integer depth {raw_bits} (use 8/16/24/32)")
        }
        hound::SampleFormat::Float => (32u32, 32u32),
    };

    // 直接从解码器写进 f64 平面，不再先 collect 一份整段 Vec<i32>/Vec<f32>：
    // 24-bit/96k 两小时文件光是中间 i32 副本就 5.5GB，和 f64 平面同时存活易 OOM。
    let frames = reader.len() as usize / channels;
    let mut data = vec![vec![0.0f64; frames]; channels];
    match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = AudioBuffer::scale(scale_bits);
            let mut idx = 0usize;
            for s in reader.samples::<i32>() {
                let v = s.context("reading WAV samples")?;
                let frame = idx / channels;
                if frame >= frames {
                    break;
                }
                data[idx % channels][frame] = v as f64 / scale;
                idx += 1;
            }
        }
        hound::SampleFormat::Float => {
            let mut idx = 0usize;
            for s in reader.samples::<f32>() {
                let v = s.context("reading WAV float samples")?;
                let frame = idx / channels;
                if frame >= frames {
                    break;
                }
                data[idx % channels][frame] = v as f64;
                idx += 1;
            }
        }
    }
    Ok(AudioBuffer {
        sample_rate: spec.sample_rate,
        bits_per_sample: out_bits,
        data,
    })
}

/// 写 WAV。`source` 是输入文件：它的标签会被追加到输出里（RIFF `LIST/INFO`，
/// 歌词另走 `id3 ` 块）。封面进不了 WAV——wav muxer 不支持视频流，硬塞会让
/// 文件变成 0 字节，所以这里只搬文本标签。
pub fn write(path: &Path, buf: &AudioBuffer, source: Option<&Path>) -> Result<()> {
    buf.validate()?;
    let bits = buf.bits_per_sample;
    if !matches!(bits, 16 | 24 | 32) {
        bail!("cannot write {bits}-bit WAV (use 16/24/32)");
    }
    if buf.sample_rate == 0 {
        bail!("cannot write WAV: sample_rate 是 0（音频头损坏？）");
    }
    if buf.num_channels() == 0 || buf.num_channels() > u16::MAX as usize {
        bail!("cannot write WAV: 声道数 {} 不合法", buf.num_channels());
    }
    if let Some(src) = source {
        if crate::metadata::same_file(src, path) {
            bail!(
                "WAV 输出与源是同一个文件：{}（拒绝原地覆盖，会丢失源标签/音频）",
                path.display()
            );
        }
    }
    // 标准 RIFF 的 data/RIFF 长度是 u32；超过 4 GiB 时 hound 会回绕（写出的
    // 文件头长度错误，播放器损坏/只认前 4GB）。6 声道 24-bit/96kHz 约 41 分钟
    // 就会撞上。必须在创建 writer 之前拦下（sample_rate=0 会在 hound 内除零 panic）。
    let data_bytes = buf.num_frames() as u64 * buf.num_channels() as u64 * (bits as u64 / 8);
    // 先把标签块构建出来（有 source 时只读一次元数据/donor），把它的字节数
    // 算进 RIFF 上限：以前只给 data 留了余量，边界大小 + 1KB 标签会写出 RIFF
    // 长度越界的畸形文件。
    let extra = crate::metadata::build_wav_extra(source);
    let pad = data_bytes & 1;
    let total_need = data_bytes
        .saturating_add(extra.len() as u64)
        .saturating_add(pad)
        .saturating_add(128); // RIFF/fmt 头与 fmt 扩展的上界
    if total_need > u32::MAX as u64 {
        bail!(
            "WAV 输出约 {:.2} GiB（data {:.2} GiB + 标签 {} 字节），超过 RIFF 的 4 GiB 上限；请改用 FLAC（--format flac），或先裁剪输入",
            total_need as f64 / (1024.0 * 1024.0 * 1024.0),
            data_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            extra.len()
        );
    }
    let spec = hound::WavSpec {
        channels: buf.num_channels() as u16,
        sample_rate: buf.sample_rate,
        bits_per_sample: bits as u16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .with_context(|| format!("creating WAV {}", path.display()))?;
    // 分块逐样本写，避免 to_i32_interleaved() 再分配一份 n*channels 的 i32 大 Vec（长文件上 GB 级峰值）。
    let nc = buf.num_channels();
    let total = buf.num_frames();
    let mut f0 = 0usize;
    while f0 < total {
        let f1 = (f0 + 65536).min(total);
        for f in f0..f1 {
            for c in 0..nc {
                let v = AudioBuffer::quantize_sample(buf.data[c][f], bits);
                writer.write_sample(v).context("writing WAV sample")?;
            }
        }
        f0 = f1;
    }
    writer.finalize().context("finalizing WAV")?;
    // data chunk 为奇数长度时 RIFF 要求补一个 pad 字节；hound 不补。这一步必须
    // 无标签时也执行（以前只寄生在 inject_into_wav 的“有标签”分支里）。
    crate::metadata::pad_wav_data_chunk(path)?;
    // hound 只写 fmt + data，标签得自己补；extra 已经算好，不重复抽元数据。
    crate::metadata::inject_wav_extra(path, &extra)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "upmix_wav_{tag}_{}_{nanos}.wav",
            std::process::id()
        ))
    }

    #[test]
    fn wav_roundtrip_16bit() {
        let dir = std::env::temp_dir();
        let path = dir.join("upmix_wav_test_16.wav");
        let buf = AudioBuffer::from_i32_planar(
            vec![
                vec![0i32, 1000, -1000, 32767],
                vec![5i32, -5, 20000, -32768],
            ],
            44100,
            16,
        );
        write(&path, &buf, None).unwrap();
        let back = read(&path).unwrap();
        assert_eq!(back.sample_rate, 44100);
        assert_eq!(back.bits_per_sample, 16);
        assert_eq!(back.num_channels(), 2);
        assert_eq!(back.to_i32_interleaved(16), buf.to_i32_interleaved(16));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn wav_roundtrip_24bit_six_channel() {
        let dir = std::env::temp_dir();
        let path = dir.join("upmix_wav_test_24_6ch.wav");
        let data: Vec<Vec<i32>> = (0..6)
            .map(|c| vec![c as i32 * 1000, -c as i32 * 1000, 8388607, -8388608])
            .collect();
        let buf = AudioBuffer::from_i32_planar(data, 96000, 24);
        write(&path, &buf, None).unwrap();
        let back = read(&path).unwrap();
        assert_eq!(back.num_channels(), 6);
        assert_eq!(back.bits_per_sample, 24);
        assert_eq!(back.to_i32_interleaved(24), buf.to_i32_interleaved(24));
        let _ = std::fs::remove_file(path);
    }

    /// 回归：24-bit 单声道 3 帧 = 9 字节 data（奇数）时，即使没有任何标签，
    /// 也必须补 pad 并更新 RIFF 长度；旧实现只在 inject_into_wav 的有标签
    /// 分支里补，无标签路径写出奇数长度文件（违反 RIFF 偶对齐）。
    #[test]
    fn odd_data_chunk_is_padded_even_without_tags() {
        let path = unique_path("odd");
        let buf = AudioBuffer::from_i32_planar(vec![vec![1, -1, 2]], 48000, 24);
        write(&path, &buf, None).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len() % 2, 0, "RIFF 文件长度必须为偶数（data 奇数要补 pad）");
        let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        assert_eq!(riff_size, bytes.len() - 8, "RIFF 长度要包含 pad 字节");
        let back = read(&path).unwrap();
        assert_eq!(back.bits_per_sample, 24);
        assert_eq!(back.num_frames(), 3);
        assert_eq!(back.to_i32_interleaved(24), buf.to_i32_interleaved(24));
        let _ = std::fs::remove_file(&path);
    }

    /// 8-bit WAV：hound 原生能读（带 128 偏移的有符号数），读入后升为 16-bit 容器，
    /// 不再依赖外部 ffmpeg（旧代码的白名单把 8 排除，还写了“hound 不认”的错误注释）。
    #[test]
    fn reads_8bit_pcm_natively_and_promotes_to_16bit() {
        let path = unique_path("8bit");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 8,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for v in [-128i8, 0, 64, 127] {
            w.write_sample(v).unwrap();
        }
        w.finalize().unwrap();
        let b = read(&path).unwrap();
        assert_eq!(b.bits_per_sample, 16, "8-bit 应升为 16-bit 容器位深");
        assert_eq!(b.num_frames(), 4);
        assert!((b.data[0][0] + 1.0).abs() < 1e-12);
        assert!(b.data[0][1].abs() < 1e-12);
        assert!((b.data[0][2] - 0.5).abs() < 1e-12);
        assert!((b.data[0][3] - 127.0 / 128.0).abs() < 1e-12);
        let _ = std::fs::remove_file(&path);
    }
}
