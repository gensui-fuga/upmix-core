//! FLAC read (claxon) / write (flacenc, or the reference `flac` CLI when on
//! PATH). Sample rate and depth are kept where the encoder supports it:
//! 32-bit needs the external CLI (bundled flacenc 0.5.1 tops out at 24-bit and
//! silently gets a 24-bit downgrade with an explicit warning).
//!
//! FLAC has no per-channel mask metadata, so a 6-channel stream uses the
//! standard assignment FL FR FC LFE BL BR, which FFmpeg reports as `5.1`.

use crate::io::pcm::AudioBuffer;
use anyhow::{bail, Context, Result};
use claxon::frame::Block;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub fn read(path: &Path) -> Result<AudioBuffer> {
    let mut reader = claxon::FlacReader::open(path)
        .with_context(|| format!("opening FLAC {}", path.display()))?;
    let info = reader.streaminfo();
    let bits = info.bits_per_sample;
    let sample_rate = info.sample_rate;
    let channels = info.channels as usize;
    if channels == 0 || channels > 8 {
        bail!("FLAC 声道数 {channels} 不合法（应为 1..=8）");
    }
    if sample_rate == 0 {
        bail!("FLAC have sample_rate 0（STREAMINFO 非法）");
    }
    if !(1..=32).contains(&bits) {
        bail!("FLAC 位深 {bits} 不合法");
    }
    // 直接按块转成 f64 平面：不再先攒完整的 Vec<Vec<i32>> 再整体转换（旧实现
    // 24-bit/96k 一小时光中间副本就多 4GB）。同时检查解码样本是否超出
    // STREAMINFO 位深允许的范围——claxon 用帧头位深解码、用 STREAMINFO 位深
    // 归一化，帧头位深偏大时会放大成爆音，这里把它当损坏文件拒绝（上层会降级 ffmpeg）。
    let scale = AudioBuffer::scale(bits);
    let limit = 1i64 << (bits - 1);
    let mut data: Vec<Vec<f64>> = (0..channels).map(|_| Vec::new()).collect();
    let mut frame_reader = reader.blocks();
    let mut block = Block::empty();
    loop {
        match frame_reader.read_next_or_eof(block.into_buffer()) {
            Ok(Some(next)) => block = next,
            Ok(None) => break,
            // `.context()` 而不是 `anyhow!("{e}")`：后者是 Display 插值，
            // claxon::Error 只留下字符串，source 链断掉——上层（fileio 的
            // read_any）就没法用 downcast 判断「这是格式错误，值得降级到
            // ffmpeg 容错解码」还是「IO 错误，降级也白搭」。
            Err(e) => {
                return Err(anyhow::Error::new(e).context("decoding FLAC block"));
            }
        }
        // claxon 不校验帧头声道数与 STREAMINFO 是否一致；block.channel(ch) 在
        // ch >= block.channels() 时直接越界 panic。坏文件应该给 Err，不是崩进程。
        if block.channels() as usize != channels {
            return Err(anyhow::anyhow!(
                "FLAC 帧声道数 {} 与 STREAMINFO 的 {} 不一致（文件损坏）",
                block.channels(),
                channels
            ));
        }
        for (ch, chan) in data.iter_mut().enumerate() {
            let samples = block.channel(ch as u32);
            if let Some(&bad) = samples
                .iter()
                .find(|&&v| (v as i64) < -limit || (v as i64) >= limit)
            {
                return Err(anyhow::anyhow!(
                    "FLAC 样本 {bad} 超出 STREAMINFO {bits}-bit 范围（帧位深与头不一致，文件损坏）"
                ));
            }
            chan.extend(samples.iter().map(|&v| v as f64 / scale));
        }
    }
    Ok(AudioBuffer {
        sample_rate,
        bits_per_sample: bits,
        data,
    })
}

/// True when the reference `flac` command-line encoder is on PATH.
fn flac_cli_available() -> bool {
    Command::new("flac")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Encode through the reference `flac` CLI (raw PCM on stdin).
fn write_cli(path: &Path, buf: &AudioBuffer) -> Result<()> {
    let bits = buf.bits_per_sample;
    let bps = (bits as usize).div_ceil(8);
    let channels = buf.num_channels();
    // flac CLI 从 stdin 读原始 PCM 时不知道总长度：不会写 SEEKTABLE（很多播放器靠它秒 seek，
    // 缺了会拖进度条失败/回到开头）。先把 PCM 落成临时 raw 文件，再让 flac 按文件输入
    // （文件输入时 flac 自动生成 SEEKTABLE + PADDING），最后删掉临时文件。
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let raw = std::env::temp_dir().join(format!("upmix-flac-{}-{nanos}.pcm", std::process::id()));
    let res: Result<()> = (|| {
        let mut f = std::io::BufWriter::new(
            std::fs::File::create(&raw).with_context(|| format!("creating {}", raw.display()))?,
        );
        let n = buf.num_frames();
        let batch: usize = 8192;
        let mut chunk: Vec<u8> = Vec::with_capacity(batch * channels * bps.max(1));
        for fr in 0..n {
            for ch in 0..channels {
                let v = AudioBuffer::quantize_sample(buf.data[ch][fr], bits);
                chunk.extend_from_slice(&v.to_le_bytes()[..bps]);
            }
            if fr % batch == batch - 1 {
                f.write_all(&chunk).context("writing raw PCM temp for flac")?;
                chunk.clear();
            }
        }
        if !chunk.is_empty() {
            f.write_all(&chunk).context("writing raw PCM temp for flac")?;
        }
        f.flush().context("flushing raw PCM temp")?;
        drop(f);
        let status = Command::new("flac")
            .args([
                "-f",
                "--silent",
                "--force-raw-format",
                "--endian=little",
                "--sign=signed",
                "--channels",
                &channels.to_string(),
                "--bps",
                &bits.to_string(),
                "--sample-rate",
                &buf.sample_rate.to_string(),
                "-o",
            ])
            .arg(path)
            .arg(&raw)
            .stdin(Stdio::null())
            .status()
            .context("spawning flac CLI")?;
        if !status.success() {
            bail!("flac CLI exited with {status}");
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&raw);
    res
}

/// Serialize. `source` (the input file) carries FLAC metadata — tags, lyrics,
/// cover art — into the output; the channel-layout tag is added on top.
pub fn write(path: &Path, buf: &AudioBuffer, source: Option<&Path>) -> Result<()> {
    buf.validate()?;
    let channels = buf.num_channels();
    if channels == 0 || channels > 8 {
        bail!("FLAC 支持 1..=8 声道（当前 {channels}）");
    }
    // 编码器认识的位深白名单：flacenc 8/12/16/20/24，flac CLI 8/16/24/32。
    if !matches!(buf.bits_per_sample, 8 | 12 | 16 | 20 | 24 | 32) {
        bail!("FLAC 不支持 {}-bit 位深（支持 8/12/16/20/24/32）", buf.bits_per_sample);
    }
    if let Some(src) = source {
        if crate::metadata::same_file(src, path) {
            bail!(
                "FLAC 输出与源是同一个文件：{}（拒绝原地覆盖，会丢失源标签/音频）",
                path.display()
            );
        }
    }
    // 32-bit：只有外部 `flac` CLI（1.4+，支持 --bps 32）能真 32-bit 编码；
    // 内置 flacenc 0.5.1 的 MAX_BITS_PER_SAMPLE = 24，FrameHeader 也拒绝 B32。
    // 有 CLI 时原样交给它；没有或失败时才降到 24 并明确警告（不假装无损）。
    let cli_available = flac_cli_available();
    let mut encoded = false;
    if cli_available {
        match write_cli(path, buf) {
            Ok(()) => encoded = true,
            Err(e) => eprintln!(
                "warning: external flac encoder failed ({e}); falling back to built-in encoder"
            ),
        }
    }
    // Windows 发行包没有 flac CLI，但自带 ffmpeg：其 flac 编码器输出完全标准的帧号/块大小
    // （flacenc 0.5.1 最后一帧写 blocksize code 7，flac -t 会告警「可能不可 seek」，
    // 个别播放器播到结尾卡住/拖动跳回开头）。16/24-bit 优先 ffmpeg，再退回 flacenc。
    if !encoded && matches!(buf.bits_per_sample, 16 | 24) {
        match write_ffmpeg(path, buf) {
            Ok(()) => encoded = true,
            Err(e) => eprintln!("warning: ffmpeg FLAC 编码失败（{e}），退回内置 flacenc"),
        }
    }
    if !encoded {
        let lowered;
        let work = if buf.bits_per_sample > 24 {
            eprintln!(
                "warning: 内置 FLAC 编码器（flacenc 0.5.1）最高 24-bit；{}bit 源会降为 24-bit（不是无损保留；装 flac 命令行才能写 32-bit）",
                buf.bits_per_sample
            );
            let mut b = buf.clone();
            b.bits_per_sample = 24;
            lowered = b;
            &lowered
        } else {
            buf
        };
        write_enc(path, work)?;
    }
    // 声道掩码按实际声道数写：旧实现不管几声道都硬塞 6 声道的 0x003F（自带
    // 2ch 测试写出的也是 0x003F，语义错误）。2ch/6ch 写对应掩码，其它声道数不写。
    let extra: Vec<String> = match channels {
        2 => vec!["WAVEFORMATEXTENSIBLE_CHANNEL_MASK=0x0003".to_string()],
        6 => vec!["WAVEFORMATEXTENSIBLE_CHANNEL_MASK=0x003F".to_string()],
        _ => Vec::new(),
    };
    crate::metadata::inject_into_flac(path, source, &extra)?;
    Ok(())
}

fn write_enc(path: &Path, buf: &AudioBuffer) -> Result<()> {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;

    buf.validate()?;
    let channels = buf.num_channels();
    let bits = buf.bits_per_sample as usize;
    let sample_rate = buf.sample_rate as usize;
    let interleaved = buf.to_i32_interleaved(buf.bits_per_sample);

    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_enc, e)| anyhow::anyhow!("flac config error: {:?}", e))?;
    let source =
        flacenc::source::MemSource::from_samples(&interleaved, channels, bits, sample_rate);
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| anyhow::anyhow!("flac encode error: {}", e))?;

    let block_size = config.block_size as u64;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| anyhow::anyhow!("flac serialize error: {e:?}"))?;
    let mut out = sink.as_slice().to_vec();
    // 内置编码器不写 SEEKTABLE；插入后再交给 metadata 注入（它会原样保留此块）。
    insert_seektable(&mut out, block_size);
    std::fs::write(path, &out).with_context(|| format!("writing FLAC {}", path.display()))?;
    Ok(())
}


/// 用 ffmpeg 的 flac 编码器（16/24-bit）；输出后再补 SEEKTABLE。
fn write_ffmpeg(path: &Path, buf: &AudioBuffer) -> Result<()> {
    let bits = buf.bits_per_sample;
    let (fmt, bps): (&str, usize) = match bits {
        16 => ("s16le", 2),
        24 => ("s24le", 3),
        _ => bail!("write_ffmpeg 只处理 16/24-bit"),
    };
    let ff = crate::fileio::ffmpeg_path();
    let probe = Command::new(&ff)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !probe.map(|s| s.success()).unwrap_or(false) {
        bail!("ffmpeg 不可用（{}）", ff.display());
    }
    let channels = buf.num_channels();
    let mut child = Command::new(&ff)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            fmt,
            "-ar",
        ])
        .arg(buf.sample_rate.to_string())
        .args(["-ac", &channels.to_string(), "-i", "-", "-c:a", "flac", "-compression_level", "5", "-f", "flac"])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning ffmpeg flac encoder")?;
    let write_res: Result<()> = (|| {
        let stdin = child.stdin.as_mut().expect("piped stdin");
        let n = buf.num_frames();
        let batch = 8192usize;
        let mut chunk: Vec<u8> = Vec::with_capacity(batch * channels * bps);
        for fr in 0..n {
            for ch in 0..channels {
                let v = AudioBuffer::quantize_sample(buf.data[ch][fr], bits);
                chunk.extend_from_slice(&v.to_le_bytes()[..bps]);
            }
            if fr % batch == batch - 1 {
                stdin.write_all(&chunk).context("writing PCM to ffmpeg")?;
                chunk.clear();
            }
        }
        if !chunk.is_empty() {
            stdin.write_all(&chunk).context("writing PCM to ffmpeg")?;
        }
        Ok(())
    })();
    drop(child.stdin.take());
    if let Err(e) = write_res {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let out = child.wait_with_output().context("waiting for ffmpeg")?;
    if !out.status.success() {
        bail!(
            "ffmpeg 退出失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    // ffmpeg 的 flac muxer 默认不写 SEEKTABLE：读回补上（扫描全帧，覆盖整首）。
    let mut bytes =
        std::fs::read(path).with_context(|| format!("reading {} for seektable", path.display()))?;
    if let Some(bs) = streaminfo_block_size(&bytes) {
        insert_seektable(&mut bytes, bs);
        std::fs::write(path, &bytes).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// 从 STREAMINFO 读块大小（min==max 时取之，否则取 max）。
fn streaminfo_block_size(data: &[u8]) -> Option<u64> {
    if data.len() < 42 || &data[0..4] != b"fLaC" {
        return None;
    }
    if (data[4] & 0x7F) != 0 {
        return None;
    }
    let len = ((data[5] as usize) << 16) | ((data[6] as usize) << 8) | data[7] as usize;
    if len < 18 || data.len() < 8 + len {
        return None;
    }
    let min_bs = u16::from_be_bytes([data[8], data[9]]) as u64;
    let max_bs = u16::from_be_bytes([data[10], data[11]]) as u64;
    if min_bs > 0 && min_bs == max_bs {
        Some(min_bs)
    } else if max_bs > 0 {
        Some(max_bs)
    } else {
        None
    }
}

/// FLAC 帧头 CRC-8（多项式 x^8+x^2+x+1 = 0x07）。
fn flac_crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

/// 给内置编码器（flacenc）产出的 FLAC 插入 SEEKTABLE（它自己不写）。
/// 很多播放器缺 seektable 时拖进度条失败/回到开头。
/// 做法：扫描首帧起点（帧头 CRC8 + 帧序号连续校验防误命中），按固定块大小生成
/// 约 100 个 seek point，插在 STREAMINFO 后（流内偏移以首帧为 0，仍旧有效）。
fn insert_seektable(data: &mut Vec<u8>, block_size: u64) {
    if block_size == 0 || data.len() < 8 || &data[0..4] != b"fLaC" {
        return;
    }
    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut p = 4usize;
    loop {
        if p + 4 > data.len() {
            return;
        }
        let h = data[p];
        let last = h & 0x80 != 0;
        let t = h & 0x7F;
        let len =
            ((data[p + 1] as usize) << 16) | ((data[p + 2] as usize) << 8) | data[p + 3] as usize;
        if p + 4 + len > data.len() {
            return;
        }
        blocks.push((t, data[p + 4..p + 4 + len].to_vec()));
        p += 4 + len;
        if last {
            break;
        }
    }
    let audio_start = p;
    if blocks.first().map(|(t, _)| *t != 0).unwrap_or(true) {
        return;
    }
    if blocks.iter().any(|(t, _)| *t == 3) {
        return;
    }

    let mut frames: Vec<(u64, usize)> = Vec::new();
    let mut i = audio_start;
    while i + 8 <= data.len() {
        let mut ok = false;
        if data[i] == 0xFF && (data[i + 1] & 0xFE) == 0xF8 {
            let b = data[i + 4];
            let seqlen: usize = if b < 0x80 {
                1
            } else if (0xC0..0xE0).contains(&b) {
                2
            } else if (0xE0..0xF0).contains(&b) {
                3
            } else if (0xF0..0xF8).contains(&b) {
                4
            } else if (0xF8..0xFC).contains(&b) {
                5
            } else if b < 0xFE {
                6
            } else {
                7
            };
            let bs_code = data[i + 2] >> 4;
            let sr_code = data[i + 2] & 0x0F;
            let mut q = i + 4 + seqlen;
            if bs_code == 6 {
                q += 1;
            } else if bs_code == 7 {
                q += 2;
            }
            if sr_code == 12 {
                q += 1;
            } else if sr_code == 13 || sr_code == 14 {
                q += 2;
            }
            if q < data.len() && flac_crc8(&data[i..q]) == data[q] {
                // 固定块大小编码：UTF-8 编码的是帧序号，必须等于已找到帧数。
                // 1 字节帧号是 0xxxxxxx（7 位全有效）：旧掩码 0xFF>>(1+1)=0x3F 把 64..127
                // 变成 0，扫描在第 64 帧停住 → SEEKTABLE 只覆盖前 6 秒，拖过 6 秒就跳回开头。
                let mask: u8 = if seqlen == 1 {
                    0x7F
                } else if seqlen >= 7 {
                    0
                } else {
                    0xFFu8 >> (seqlen + 1)
                };
                let mut num = (b & mask) as u64;
                for k in 1..seqlen {
                    num = (num << 6) | (data[i + 4 + k] & 0x3F) as u64;
                }
                // 帧块大小校验（防帧内假同步 + CRC8 碰巧通过）：0 非法、不得超过固定块大小。
                let bs_ok = match bs_code {
                    0 => false,
                    1 => 192 <= block_size,
                    2..=5 => (576u64 << (bs_code - 2)) <= block_size,
                    6 => (*data.get(i + 4 + seqlen).unwrap_or(&0) as u64 + 1) <= block_size,
                    7 => {
                        let hi = *data.get(i + 4 + seqlen).unwrap_or(&0) as u64;
                        let lo = *data.get(i + 5 + seqlen).unwrap_or(&0) as u64;
                        ((hi << 8) | lo) + 1 <= block_size
                    }
                    8 => 256 <= block_size,
                    _ => (256u64 << (bs_code - 8)) <= block_size,
                };
                if bs_ok && num == frames.len() as u64 {
                    let sample = (frames.len() as u64).saturating_mul(block_size);
                    frames.push((sample, i));
                    i = q + 1;
                    ok = true;
                }
            }
        }
        if !ok {
            i += 1;
        }
    }
    if frames.len() < 2 {
        return;
    }
    let stride = (frames.len() / 100).max(1);
    let mut payload: Vec<u8> = Vec::new();
    let mut k = 0usize;
    while k < frames.len() {
        let (sample, pos) = frames[k];
        // FLAC SEEKTABLE 是大端序（误写小端会变成天文数字的 sample/offset）。
        payload.extend_from_slice(&sample.to_be_bytes());
        payload.extend_from_slice(&((pos - audio_start) as u64).to_be_bytes());
        payload.extend_from_slice(&(block_size.min(u16::MAX as u64) as u16).to_be_bytes());
        k += stride;
    }
    let nblocks = blocks.len() + 1;
    let mut out: Vec<u8> = Vec::with_capacity(data.len() + 4 + payload.len());
    out.extend_from_slice(b"fLaC");
    let mut idx = 0usize;
    {
        let mut push_block = |out: &mut Vec<u8>, t: u8, body: &[u8], last: bool| {
            out.push((if last { 0x80 } else { 0 }) | (t & 0x7F));
            out.extend_from_slice(&[
                (body.len() >> 16) as u8,
                (body.len() >> 8) as u8,
                body.len() as u8,
            ]);
            out.extend_from_slice(body);
        };
        idx += 1;
        push_block(&mut out, 0, &blocks[0].1, idx == nblocks);
        idx += 1;
        push_block(&mut out, 3, &payload, idx == nblocks);
        for (t, body) in blocks.iter().skip(1) {
            idx += 1;
            push_block(&mut out, *t, body, idx == nblocks);
        }
    }
    out.extend_from_slice(&data[audio_start..]);
    *data = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个指定位深的双声道测试信号（样本值落在该位深的有效范围内）。
    fn ramp(bits: u32, n: usize, mul: f64) -> Vec<i32> {
        let s = AudioBuffer::scale(bits);
        (0..n)
            .map(|i| ((i as f64 * mul).sin() * s * 0.7) as i32)
            .collect()
    }

    fn temp(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("upmix_flac_{tag}_{}_{nanos}.flac", std::process::id()))
    }

    /// 回归：坏帧 FLAC（帧边界上同步码没了）不该整文件拒收。
    ///
    /// 真实来源：下载截断、流里夹垃圾字节。claxon 严格，报
    /// "Ill-formed FLAC stream: frame sync code missing"；ffmpeg 容错，
    /// 跳过坏帧继续解。read_any 对 claxon::Error 降级到 ffmpeg，两个都死
    /// 才报错。这个用例拿一个好文件把中段砸烂来模拟——前提是 PATH 上有
    /// ffmpeg（CI 有；发行包也随机附带），没有就跳过而不是假装通过。
    #[test]
    fn read_any_falls_back_to_ffmpeg_for_corrupt_frame() {
        let ff = crate::fileio::ffmpeg_path();
        let probe = std::process::Command::new(&ff)
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let Ok(status) = probe else { return };
        if !status.success() {
            return;
        }

        let n = 8000;
        let buf = AudioBuffer::from_i32_planar(vec![ramp(16, n, 0.05), ramp(16, n, 0.07)], 48000, 16);
        let path = temp("corrupt");
        write(&path, &buf, None).unwrap();

        // 把中段砸烂：同步码 0b11111111111110xx 任一帧头都会被毁掉。
        let mut bytes = std::fs::read(&path).unwrap();
        let mid = bytes.len() / 2;
        for b in &mut bytes[mid..mid + 512] {
            *b = 0xAA;
        }
        std::fs::write(&path, &bytes).unwrap();

        // claxon 必然报错（不然这个用例测的就不是降级路径了）……
        assert!(
            read(&path).is_err(),
            "claxon 竟然解开了被砸烂的文件——用例失效，得造更深的伤"
        );
        // ……而 read_any 走 ffmpeg 降级，应该给出和源相同的形状。
        let back = crate::fileio::read_any(&path).expect("ffmpeg 降级也没接住坏帧文件");
        assert_eq!(back.sample_rate, 48000);
        assert_eq!(back.bits_per_sample, 16, "16-bit 源走 ffmpeg 降级后被还原为真实 16-bit（不再假 24-bit）");
        assert!(back.num_frames() > n / 2, "解出来的长度短得离谱");
        let _ = std::fs::remove_file(path);
    }

    /// 12bit / 20bit 源：flac CLI 只接受 `--bps` 8/16/24/32，`--bps 12` 会直接以
    /// “invalid bits per sample” 退出（CI 实测）。所以 `write()` 必须干净地回退到
    /// 内置编码器，把文件完整写出来，而不是留个半成品。
    ///
    /// 这个用例同时覆盖两条路：装了 flac 时走「CLI 报错 → 回退」，没装时直接走
    /// 内置编码器。以前这条回退路径一次都没被跑过。
    #[test]
    fn write_falls_back_to_builtin_for_12bit_and_20bit() {
        for bits in [12u32, 20u32] {
            let n = 4000;
            let buf = AudioBuffer::from_i32_planar(
                vec![ramp(bits, n, 0.05), ramp(bits, n, 0.07)],
                48000,
                bits,
            );
            let path = temp(&format!("fallback{bits}"));
            write(&path, &buf, None).unwrap();
            let back = read(&path).unwrap();
            assert_eq!(back.bits_per_sample, bits, "{bits}bit 的位深没保住");
            assert_eq!(back.num_frames(), n, "{bits}bit 的帧数不对");
            assert_eq!(
                back.to_i32_interleaved(bits),
                buf.to_i32_interleaved(bits),
                "{bits}bit 的样本对不上——回退路径写出了坏文件"
            );
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn flac_roundtrip_16bit_stereo() {
        let dir = std::env::temp_dir();
        let path = dir.join("upmix_flac_test_16.flac");
        let n = 5000;
        let left: Vec<i32> = (0..n).map(|i| ((i as f64 * 0.05).sin() * 20000.0) as i32).collect();
        let right: Vec<i32> = (0..n).map(|i| ((i as f64 * 0.07).cos() * 15000.0) as i32).collect();
        let buf = AudioBuffer::from_i32_planar(vec![left, right], 48000, 16);
        write(&path, &buf, None).unwrap();
        let back = read(&path).unwrap();
        assert_eq!(back.sample_rate, 48000);
        assert_eq!(back.bits_per_sample, 16);
        assert_eq!(back.num_channels(), 2);
        assert_eq!(back.num_frames(), n);
        assert_eq!(back.to_i32_interleaved(16), buf.to_i32_interleaved(16));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn flac_roundtrip_24bit_six_channel() {
        let dir = std::env::temp_dir();
        let path = dir.join("upmix_flac_test_24_6ch.flac");
        let n = 3000;
        let data: Vec<Vec<i32>> = (0..6)
            .map(|c| {
                (0..n)
                    .map(|i| (((i + c * 37) as f64 * 0.03).sin() * 8000000.0) as i32)
                    .collect()
            })
            .collect();
        let buf = AudioBuffer::from_i32_planar(data, 96000, 24);
        write(&path, &buf, None).unwrap();
        let back = read(&path).unwrap();
        assert_eq!(back.num_channels(), 6);
        assert_eq!(back.bits_per_sample, 24);
        assert_eq!(back.sample_rate, 96000);
        assert_eq!(back.to_i32_interleaved(24), buf.to_i32_interleaved(24));
        let _ = std::fs::remove_file(path);
    }
}
