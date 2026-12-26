//! 元数据保留：标签、封面、歌词，**所有输入格式**通吃。
//!
//! 以前这里只认 FLAC：源不是 FLAC 就 `bail!`，调用方还把这个错误 `.ok()`
//! 吞掉，于是 mp3/wav/m4a/ogg/opus 输入的输出只剩一个声道掩码标签。
//! 现在改成两段式：
//!
//! 1. **抽取**：用自带的 ffmpeg 把任意源文件抽成一个几百毫秒的“元数据捐赠
//!    者”FLAC，标签和封面都在里面。为什么用 FLAC 当载体：本文件已经有一套
//!    完整、被测过的 FLAC 元数据搬运代码，复用它就不用再给 mp3/m4a/ogg 各写
//!    一套标签解析器，也不用引入新依赖。
//! 2. **注入**：把捐赠者的块注入到输出。
//!    * 输出 FLAC → 替换元数据块（原有逻辑）。
//!    * 输出 WAV → 追加 RIFF `LIST/INFO` 块，另外把 FLAC 专属的键（歌词等）
//!      塞进 ID3v2 风格的 `id3 ` 块，否则 WAV 会丢歌词。
//!
//! 关于标签在哪一层（实测，别再踩）：
//!   * flac / wav / mp3 / m4a → 标签在 **format(global)** 层，`-map_metadata 0`
//!   * ogg / opus            → 标签在 **stream** 层，必须 `-map_metadata:g 0:s:a:0`
//!   两个都写上才能全覆盖。

use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const T_VORBIS_COMMENT: u8 = 4;
pub const T_PICTURE: u8 = 6;
pub const T_APPLICATION: u8 = 2;

/// A raw FLAC metadata block: (type, payload bytes).
pub type Block = (u8, Vec<u8>);

/// Read all metadata blocks from a FLAC file except STREAMINFO (type 0).
/// SEEKTABLE (3) and CUESHEET (5) are dropped because they reference offsets.
pub fn read_flac_blocks(path: &Path) -> Result<Vec<Block>> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).context("reading FLAC magic")?;
    if &magic != b"fLaC" {
        bail!("{} is not a FLAC file", path.display());
    }
    let mut blocks = Vec::new();
    loop {
        let mut head = [0u8; 4];
        f.read_exact(&mut head).context("reading metadata header")?;
        let last = head[0] & 0x80 != 0;
        let typ = head[0] & 0x7F;
        let len = ((head[1] as usize) << 16) | ((head[2] as usize) << 8) | head[3] as usize;
        let mut data = vec![0u8; len];
        f.read_exact(&mut data).context("reading metadata body")?;
        match typ {
            0 | 3 | 5 => {} // STREAMINFO / SEEKTABLE / CUESHEET: skip
            _ => blocks.push((typ, data)),
        }
        if last {
            break;
        }
    }
    Ok(blocks)
}

/// Parse a Vorbis Comment block payload into its `KEY=value` comment strings.
pub fn parse_vorbis(payload: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut p = 0usize;
    let rd_u32 = |p: &mut usize| -> Option<u32> {
        if *p + 4 > payload.len() {
            return None;
        }
        let v = u32::from_le_bytes([
            payload[*p],
            payload[*p + 1],
            payload[*p + 2],
            payload[*p + 3],
        ]);
        *p += 4;
        Some(v)
    };
    // vendor
    let Some(vlen) = rd_u32(&mut p) else {
        return out;
    };
    p = (p + vlen as usize).min(payload.len());
    let Some(count) = rd_u32(&mut p) else {
        return out;
    };
    for _ in 0..count {
        let Some(clen) = rd_u32(&mut p) else { break };
        let end = (p + clen as usize).min(payload.len());
        // 旧实现遇到非 UTF-8（老工具写的 Latin-1 标签）整条静默丢弃；改成
        // lossy 替换非法字节，至少让标签还在、用户能看出是编码问题。
        out.push(String::from_utf8_lossy(&payload[p..end]).into_owned());
        p = end;
    }
    out
}

/// Serialize a Vorbis Comment block payload from comment strings.
fn build_vorbis(vendor: &str, comments: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor.as_bytes());
    out.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(c.as_bytes());
    }
    out
}

/// 容器自己的技术键，不是用户标签。m4a 尤其爱往外吐这些：抽捐赠者时
/// `-map_metadata` 会把它们一起搬过来，不滤掉用户输出里就会多出
/// `handler_name=SoundHandler` / `language=und` 这种垃圾。
const CONTAINER_NOISE: &[&str] = &[
    "major_brand",
    "minor_version",
    "compatible_brands",
    "handler_name",
    "vendor_id",
    "language",
    "creation_time",
    // ffmpeg 作为 donor 时必然重写 encoder（如 Lavf63.16.100），原编码器信息
    // 本来也丢了；不滤掉会把 ffmpeg 版本号写进用户的输出标签。
    "encoder",
];

fn is_container_noise(comment: &str) -> bool {
    match comment.split_once('=') {
        Some((k, _)) => CONTAINER_NOISE.contains(&k.trim().to_ascii_lowercase().as_str()),
        None => true, // 没有 '=' 的畸形条目直接丢
    }
}

/// 从捐赠者的元数据块里摘出 `KEY=value` 标签（不含封面，也不含容器噪声）。
pub fn tags_from_blocks(blocks: &[Block]) -> Vec<String> {
    let mut comments = Vec::new();
    for (typ, data) in blocks {
        if *typ == T_VORBIS_COMMENT {
            comments.extend(parse_vorbis(data));
        }
    }
    comments.retain(|c| !is_container_noise(c));
    comments
}

/// Rebuild the metadata block list for an output file.
///
/// * Keeps every PICTURE / APPLICATION block from `source`.
/// * Merges the source VORBIS_COMMENT comments with `extra_tags` (e.g. the
///   channel mask), so tags and lyrics are preserved.
pub fn build_output_blocks(source: &[Block], extra_tags: &[String]) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut comments: Vec<String> = Vec::new();

    for (typ, data) in source {
        match *typ {
            T_VORBIS_COMMENT => {
                // 同样要滤容器噪声，否则 m4a 会把 handler_name 带进 FLAC。
                let mut c = parse_vorbis(data);
                c.retain(|x| !is_container_noise(x));
                // 输出是 6 声道 5.1；源里的 WAVEFORMATEXTENSIBLE_CHANNEL_MASK 是 2 声道的旧掩码，
                // 带过去会让播放器按错误布局解析 6 声道。丢掉，由输出格式自己写正确布局。
                c.retain(|x| !x.to_ascii_lowercase().starts_with("waveformatextensible_channel_mask="));
                comments.extend(c);
            }
            T_PICTURE | T_APPLICATION => out.push((*typ, data.clone())),
            _ => {}
        }
    }
    for t in extra_tags {
        // 按 key（ASCII 不区分大小写）覆盖：只做整串去重时，源里的
        // WAVEFORMATEXTENSIBLE_CHANNEL_MASK=0x0003 与 extra 的 =0x003F 会并存
        // （旧掩码排在前面，ffmpeg 取第一条就标错布局）。现在同 key 旧条先删。
        if let Some((key, _)) = t.split_once('=') {
            comments.retain(|c| {
                c.split_once('=')
                    .map(|(k, _)| !k.trim().eq_ignore_ascii_case(key.trim()))
                    .unwrap_or(true)
            });
        }
        comments.push(t.clone());
    }
    out.insert(0, (T_VORBIS_COMMENT, build_vorbis("upmix-core", &comments)));
    out
}

/// Rewrite the metadata section of an already-encoded FLAC file: keep its
/// STREAMINFO and audio frames, but replace every other metadata block with the
/// merged set from `source` plus `extra_tags`. This is how tags, cover art and
/// lyrics survive into the upmixed file, regardless of which encoder ran.
/// Rewrite the metadata section of an already-encoded FLAC file: keep its
/// STREAMINFO (and the encoder's own SEEKTABLE) and audio frames, but replace
/// every other metadata block with the merged set from `source` plus
/// `extra_tags`.
///
/// 流式：只把 metadata 头读进内存，音频用 `io::copy` 拷到同目录临时文件，
/// 成功后 rename 覆盖。旧实现把整份 FLAC 读成 Vec、再建一份等大的 out 后
/// `std::fs::write` 直接截断目标——峰值 2N 内存，写失败还会毁掉已编好的输出。
pub fn inject_into_flac(path: &Path, source: Option<&Path>, extra_tags: &[String]) -> Result<()> {
    use std::io::{Seek, SeekFrom, Write};

    // 先抽源元数据（此时还没碰输出文件；即使 source==path 也能读到旧标签）。
    let src_blocks = match source {
        Some(p) => match load_source_blocks(p) {
            Ok(b) => b,
            Err(e) => {
                eprintln!(
                    "warning: 读不到 {} 的元数据（{e}），输出将不含原标签",
                    p.display()
                );
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    let mut blocks = build_output_blocks(&src_blocks, extra_tags);

    // 只读目标文件的 metadata 头；audio 起点之后的内容原样复制。
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic)
        .with_context(|| format!("reading FLAC magic of {}", path.display()))?;
    if &magic != b"fLaC" {
        bail!("{} is not a FLAC file", path.display());
    }
    let mut streaminfo: Option<Vec<u8>> = None;
    let mut seektable: Option<Vec<u8>> = None;
    loop {
        let mut head = [0u8; 4];
        f.read_exact(&mut head)
            .with_context(|| format!("reading FLAC metadata header of {}", path.display()))?;
        let last = head[0] & 0x80 != 0;
        let typ = head[0] & 0x7F;
        let len = ((head[1] as usize) << 16) | ((head[2] as usize) << 8) | head[3] as usize;
        match typ {
            0 => {
                let mut body = vec![0u8; len];
                f.read_exact(&mut body)?;
                streaminfo = Some(body);
            }
            3 => {
                // 保留本次编码器自己写的 SEEKTABLE：它的 stream offset 是相对
                // 首帧起点的字节偏移，metadata 变长后依然有效（旧实现一律丢弃）。
                let mut body = vec![0u8; len];
                f.read_exact(&mut body)?;
                seektable = Some(body);
            }
            _ => {
                f.seek(SeekFrom::Current(len as i64))
                    .with_context(|| {
                        format!("skipping FLAC metadata block of {}", path.display())
                    })?;
            }
        }
        if last {
            break;
        }
    }
    let audio_start = f.stream_position().context("querying FLAC audio offset")?;
    let si = streaminfo.ok_or_else(|| anyhow::anyhow!("FLAC has no STREAMINFO"))?;
    if let Some(sk) = seektable {
        // 排在 STREAMINFO 之后、VORBIS_COMMENT 之前（FLAC 推荐的块顺序）。
        blocks.insert(0, (3, sk));
    }

    // 序列化 metadata（体积小）；每个块 payload 必须 <= 24-bit 长度上限。
    let mut meta: Vec<u8> = Vec::new();
    meta.extend_from_slice(b"fLaC");
    let si_last = blocks.is_empty();
    if si.len() > 0xFF_FFFF {
        bail!("FLAC STREAMINFO 过大（{} 字节）", si.len());
    }
    meta.push(if si_last { 0x80 } else { 0x00 });
    meta.extend_from_slice(&[
        (si.len() >> 16) as u8,
        (si.len() >> 8) as u8,
        si.len() as u8,
    ]);
    meta.extend_from_slice(&si);
    for (i, (typ, payload)) in blocks.iter().enumerate() {
        if payload.len() > 0xFF_FFFF {
            bail!(
                "FLAC metadata 块（type {typ}）{} 字节超过 24-bit 长度上限（16777215）；拒绝写出损坏文件",
                payload.len()
            );
        }
        let last = i + 1 == blocks.len();
        meta.push(if last { 0x80 } else { 0x00 } | (typ & 0x7F));
        meta.extend_from_slice(&[
            (payload.len() >> 16) as u8,
            (payload.len() >> 8) as u8,
            payload.len() as u8,
        ]);
        meta.extend_from_slice(payload);
    }

    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("out.flac");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(
        ".{fname}.upmix-meta-{}-{nanos}.tmp",
        std::process::id()
    ));
    let write_res = (|| -> Result<()> {
        let mut out = File::create(&tmp)
            .with_context(|| format!("creating temp FLAC {}", tmp.display()))?;
        out.write_all(&meta).context("writing FLAC metadata")?;
        f.seek(SeekFrom::Start(audio_start))
            .context("seeking to FLAC audio")?;
        std::io::copy(&mut f, &mut out).context("copying FLAC audio frames")?;
        out.flush().context("flushing temp FLAC")?;
        Ok(())
    })();
    drop(f);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let rename_res: Result<()> = (|| {
        #[cfg(windows)]
        {
            if std::fs::rename(&tmp, path).is_err() {
                // Windows 的 rename 不能覆盖已存在文件。
                let _ = std::fs::remove_file(path);
                return std::fs::rename(&tmp, path)
                    .with_context(|| format!("replacing {}", path.display()));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
        }
    })();
    if let Err(e) = rename_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

// =====================================================================
// 任意格式的元数据抽取（“捐赠者”机制）
// =====================================================================

/// 找一个 ffmpeg：优先程序自己旁边的（发行包随机附带），再 PATH。
///
/// 这里曾经是 `fileio::ffmpeg_path()` 的一份复制粘贴。同一件事有两份实现，
/// 迟早会分叉（这次修 bug 的教训）——所以直接复用。
pub fn ffmpeg_bin() -> PathBuf {
    crate::fileio::ffmpeg_path()
}

fn unique_temp(tag: &str, ext: &str) -> PathBuf {
    // PID + 纳秒时间戳：同一个进程里连着转好几个文件也不会互相踩。
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("upmix-{tag}-{}-{nanos}.{ext}", std::process::id()))
}

/// 临时文件 RAII：panic 展开或提前 `?` 返回都会删掉文件。
struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 把任意格式的源抽成一个极小的“元数据捐赠者”FLAC（0.1 秒音频 + 全部标签 +
/// 内嵌封面）。实测 0.11 秒、10~21 KB。
///
/// 两个 `-map_metadata` 都必要：一个搬 global 层（flac/wav/mp3/m4a），一个把
/// 源 stream 层提到输出 global 层（ogg/opus，它们的标签只在流上）。
/// `-map 0:v:0?` 末尾的 `?` 表示“没有视频流也别报错”。
pub fn make_metadata_donor(src: &Path) -> Result<PathBuf> {
    let out = unique_temp("meta", "flac");
    let ff = ffmpeg_bin();
    let res = std::process::Command::new(&ff)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(src)
        .args([
            "-map",
            "0:a",
            "-map_metadata",
            "0",
            "-map_metadata:g",
            "0:s:a:0",
            "-map",
            "0:v:0?",
            "-c:a",
            "flac",
            "-c:v",
            "copy",
            "-disposition:v",
            "attached_pic",
            "-t",
            "0.1",
        ])
        .arg(&out)
        .output();
    match res {
        Ok(o) if o.status.success() && out.exists() => {
            // donor 里可能有封面/歌词；默认 umask 下是 0644，同一台机器的其他
            // 用户能直接读。收紧到 0600（失败也无所谓，只是权限收紧）。
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o600));
            }
            Ok(out)
        }
        Ok(o) => {
            let _ = std::fs::remove_file(&out);
            bail!(
                "ffmpeg 抽不出 {} 的元数据：{}",
                src.display(),
                String::from_utf8_lossy(&o.stderr).trim()
            )
        }
        Err(e) => {
            let _ = std::fs::remove_file(&out);
            bail!("调用 ffmpeg 失败（{e}）")
        }
    }
}

/// 读任意格式源的元数据块：FLAC / WAV 直接读（按魔数判断，不看扩展名），
/// 其他格式或本地解析失败时先抽捐赠者（ffmpeg）再读。
pub fn load_source_blocks(src: &Path) -> Result<Vec<Block>> {
    let mut f = File::open(src).with_context(|| format!("opening {}", src.display()))?;
    let mut magic = [0u8; 4];
    let have_magic = f.read_exact(&mut magic).is_ok();
    drop(f);
    if have_magic {
        if &magic == b"fLaC" {
            // FLAC 源不需要绕 ffmpeg，既快又不依赖外部程序。
            if let Ok(blocks) = read_flac_blocks(src) {
                return Ok(blocks);
            }
            // 前面是 fLaC 但解析失败（损坏/异常块）→ 落到下面的 donor，让 ffmpeg 容错再试。
        } else if &magic == b"RIFF" {
            // WAV 的 LIST/INFO 与 id3 块本地解析，不需要 ffmpeg 抽捐赠者。
            if let Ok(blocks) = read_wav_blocks(src) {
                return Ok(blocks);
            }
        }
    }
    let donor = make_metadata_donor(src)?;
    let _guard = TempFileGuard(donor.clone());
    read_flac_blocks(&donor)
}

/// RIFF INFO 四字键 → Vorbis comment 键名（riff_info_key 的反向）。
fn riff_info_reverse_key(id: &[u8]) -> Option<&'static str> {
    match id {
        b"INAM" => Some("TITLE"),
        b"IART" => Some("ARTIST"),
        b"IPRD" => Some("ALBUM"),
        b"IGNR" => Some("GENRE"),
        b"ICRD" => Some("DATE"),
        b"ITRK" => Some("TRACKNUMBER"),
        b"ICMT" => Some("COMMENT"),
        b"ICOP" => Some("COPYRIGHT"),
        b"ISFT" => Some("ENCODER"),
        _ => None,
    }
}

/// 解 ID3 文本编码（0=Latin-1, 1=UTF-16+BOM, 2=UTF-16BE, 3=UTF-8）。
fn decode_id3_text(enc: u8, bytes: &[u8]) -> String {
    match enc {
        0 => bytes
            .iter()
            .map(|&b| b as char)
            .collect::<String>()
            .trim_end_matches('\0')
            .to_string(),
        1 | 2 => {
            let (big_endian, start) = if bytes.starts_with(&[0xFE, 0xFF]) {
                (true, 2)
            } else if bytes.starts_with(&[0xFF, 0xFE]) {
                (false, 2)
            } else {
                (enc == 2, 0)
            };
            let units: Vec<u16> = bytes[start..]
                .chunks_exact(2)
                .map(|c| {
                    if big_endian {
                        u16::from_be_bytes([c[0], c[1]])
                    } else {
                        u16::from_le_bytes([c[0], c[1]])
                    }
                })
                .collect();
            String::from_utf16_lossy(&units)
                .trim_end_matches('\0')
                .to_string()
        }
        _ => String::from_utf8_lossy(bytes)
            .trim_end_matches('\0')
            .to_string(),
    }
}

/// 解析 WAV `id3 ` 块里的 ID3v2.3/2.4 帧，转成 Vorbis 风格 comment 字符串。
fn parse_id3_comments(tag: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    if tag.len() < 10 || &tag[0..3] != b"ID3" {
        return out;
    }
    let ver = tag[3];
    let syncsafe = |b: &[u8]| -> usize {
        ((b[0] as usize & 0x7F) << 21)
            | ((b[1] as usize & 0x7F) << 14)
            | ((b[2] as usize & 0x7F) << 7)
            | (b[3] as usize & 0x7F)
    };
    let size = syncsafe(&tag[6..10]);
    let end = 10usize.saturating_add(size).min(tag.len());
    let mut p = 10usize;
    while p + 10 <= end {
        let id = &tag[p..p + 4];
        if id[0] == 0 {
            break; // padding
        }
        if !id.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            break;
        }
        let len = if ver >= 4 {
            syncsafe(&tag[p + 4..p + 8])
        } else {
            u32::from_be_bytes([tag[p + 4], tag[p + 5], tag[p + 6], tag[p + 7]]) as usize
        };
        if len == 0 || p + 10 + len > end {
            break;
        }
        let body = &tag[p + 10..p + 10 + len];
        if id == b"USLT" && body.len() >= 4 {
            let enc = body[0];
            let lang = String::from_utf8_lossy(&body[1..4]).to_ascii_lowercase();
            let rest = &body[4..];
            let desc_end = if enc == 1 || enc == 2 {
                rest.windows(2)
                    .position(|w| w[0] == 0 && w[1] == 0)
                    .map(|i| i + 2)
                    .unwrap_or(rest.len())
            } else {
                rest.iter()
                    .position(|&b| b == 0)
                    .map(|i| i + 1)
                    .unwrap_or(rest.len())
            };
            let text = decode_id3_text(enc, &rest[desc_end.min(rest.len())..]);
            if !text.is_empty() {
                let lang_s = lang.trim();
                let lang_s = if lang_s.is_empty() { "eng" } else { lang_s };
                out.push(format!("LYRICS-{}={}", lang_s, text));
            }
        } else {
            let key = match id {
                b"TCOM" => Some("COMPOSER"),
                b"TEXT" => Some("LYRICIST"),
                b"TPE2" => Some("ALBUMARTIST"),
                b"TIT2" => Some("TITLE"),
                b"TPE1" => Some("ARTIST"),
                b"TALB" => Some("ALBUM"),
                b"TCON" => Some("GENRE"),
                b"TRCK" => Some("TRACKNUMBER"),
                _ => None,
            };
            if let Some(key) = key {
                if let Some((&enc, rest)) = body.split_first() {
                    let text = decode_id3_text(enc, rest);
                    if !text.is_empty() {
                        out.push(format!("{key}={text}"));
                    }
                }
            }
        }
        p += 10 + len;
    }
    out
}

/// 本地解析 WAV 里的 RIFF `LIST/INFO` 与 `id3 ` 块（与 inject_into_wav 对称）。
fn read_wav_blocks(path: &Path) -> Result<Vec<Block>> {
    use std::io::{Seek, SeekFrom};
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let file_len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut head = [0u8; 12];
    f.read_exact(&mut head).context("reading WAV/RF64 header")?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        bail!("{} is not a RIFF/WAVE file", path.display());
    }
    let mut comments: Vec<String> = Vec::new();
    let mut p = 12u64;
    while p.saturating_add(8) <= file_len {
        f.seek(SeekFrom::Start(p)).context("seeking WAV chunk")?;
        let mut h = [0u8; 8];
        if f.read_exact(&mut h).is_err() {
            break;
        }
        let sz = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as u64;
        let body_start = p + 8;
        let body_len = sz.min(file_len.saturating_sub(body_start)) as usize;
        let id = &h[0..4];
        if id == b"LIST" && sz <= 16 * 1024 * 1024 {
            let mut body = vec![0u8; body_len];
            f.read_exact(&mut body).context("reading WAV LIST chunk")?;
            if body.len() >= 4 && &body[0..4] == b"INFO" {
                let mut q = 4usize;
                while q + 8 <= body.len() {
                    let sid = &body[q..q + 4];
                    let slen =
                        u32::from_le_bytes([body[q + 4], body[q + 5], body[q + 6], body[q + 7]])
                            as usize;
                    let sstart = q + 8;
                    let send = sstart.saturating_add(slen).min(body.len());
                    if let Some(key) = riff_info_reverse_key(sid) {
                        let val = String::from_utf8_lossy(&body[sstart..send])
                            .trim_end_matches('\0')
                            .trim()
                            .to_string();
                        if !val.is_empty() {
                            comments.push(format!("{key}={val}"));
                        }
                    }
                    let next = sstart.saturating_add(slen).saturating_add(slen & 1);
                    if next <= q {
                        break;
                    }
                    q = next;
                }
            }
        } else if id.eq_ignore_ascii_case(b"id3 ") && sz <= 64 * 1024 * 1024 {
            let mut body = vec![0u8; body_len];
            f.read_exact(&mut body).context("reading WAV id3 chunk")?;
            comments.extend(parse_id3_comments(&body));
        }
        p = body_start
            .saturating_add(sz)
            .saturating_add(sz & 1)
            .max(p.saturating_add(8));
    }
    let mut out = Vec::new();
    if !comments.is_empty() {
        out.push((T_VORBIS_COMMENT, build_vorbis("wav", &comments)));
    }
    Ok(out)
}

// =====================================================================
// WAV：RIFF LIST/INFO（+ 歌词走 id3 块）
// =====================================================================

/// 标签键 → RIFF INFO 四字键（Info 规范）。
fn riff_info_key(tag: &str) -> Option<[u8; 4]> {
    let k = tag.split('=').next()?.trim().to_ascii_uppercase();
    let v = match k.as_str() {
        "TITLE" => b"INAM",
        // ALBUMARTIST 也映射 IART 会和 ARTIST 抢同一个键（先到先得 → artist 可能被顶掉）。
        // RIFF INFO 没有专辑艺术家键，宁可不写也不覆盖 artist。
        "ARTIST" => b"IART",
        "ALBUM" => b"IPRD",
        "GENRE" => b"IGNR",
        "DATE" | "YEAR" => b"ICRD",
        "TRACKNUMBER" | "TRACK" => b"ITRK",
        "COMMENT" | "DESCRIPTION" => b"ICMT",
        "COPYRIGHT" => b"ICOP",
        "ENCODER" | "ENCODED-BY" | "ENCODED_BY" => b"ISFT",
        // WAV 没有标准的“歌词”键，下面单独走 id3 块。
        _ => return None,
    };
    Some(*v)
}

/// 是不是歌词/作词作曲类（RIFF INFO 没有对应键，只能走 ID3 的那批）。
fn is_lyric_key(base: &str) -> bool {
    matches!(
        base,
        "LYRICS"
            | "UNSYNCEDLYRICS"
            | "UNSYNCED_LYRICS"
            | "UNSYNCED LYRICS"
            | "SYNCEDLYRICS"
            | "SYNCED_LYRICS"
            | "COMPOSER"
            | "LYRICIST"
    )
}

/// 取标签键的"基名"，剥掉 ffmpeg 加的语言后缀。
///
/// ffmpeg 从 ID3 的 USLT 帧读歌词时会给键名加语言后缀，读出来是 `lyrics-eng`。
/// 早先这里只匹配裸 `LYRICS`，于是**真实的 MP3/WAV 歌词在 WAV 输出时被丢掉**
/// ——那些文件的歌词就是 USLT，读出来必然带后缀。
///
/// 只剥 2~3 个字母的语言码，且基名必须是已知歌词类键，避免把 `ENCODED-BY`
/// 这类正常键误伤成 `ENCODED`。
fn tag_base_and_lang(key: &str) -> (String, Option<String>) {
    let k = key.trim().to_ascii_uppercase();
    if let Some((head, tail)) = k.rsplit_once('-') {
        let looks_like_lang =
            (2..=3).contains(&tail.len()) && tail.chars().all(|c| c.is_ascii_alphabetic());
        if looks_like_lang && is_lyric_key(head) {
            return (head.to_string(), Some(tail.to_ascii_lowercase()));
        }
    }
    (k, None)
}

fn tag_basename(key: &str) -> String {
    tag_base_and_lang(key).0
}

/// 一个要写进 ID3 的标签：(基名, 值, 语言后缀提示)。
type Id3Pair = (String, String, Option<String>);

/// 需要塞进 WAV 的 `id3 ` 块的标签（RIFF INFO 表达不了的）。
fn id3_only_tags(comments: &[String]) -> Vec<Id3Pair> {
    let mut out = Vec::new();
    for c in comments {
        let Some((k, v)) = c.split_once('=') else {
            continue;
        };
        // 歌词/作词作曲这类 RIFF INFO 没有对应键的，全过继给 ID3。
        // 键名先归一化，否则 `lyrics-eng` 这种带语言后缀的会被漏掉。
        let (base, lang) = tag_base_and_lang(k);
        // ALBUMARTIST 在 RIFF INFO 没有专属键，也不能占用 IART（会顶掉 ARTIST）；
        // 走 id3 的 TPE2 保留下来。
        if is_lyric_key(&base) || base == "ALBUMARTIST" {
            out.push((base, v.to_string(), lang));
        }
    }
    out
}

/// ID3v2.4 同步安全长度（7 位一字节，最高位恒 0）。
fn id3_syncsafe(n: usize) -> [u8; 4] {
    [
        ((n >> 21) & 0x7F) as u8,
        ((n >> 14) & 0x7F) as u8,
        ((n >> 7) & 0x7F) as u8,
        (n & 0x7F) as u8,
    ]
}

fn id3_text_frame(id: &[u8; 4], text: &str) -> Vec<u8> {
    let mut body = vec![0x03u8]; // UTF-8
    body.extend_from_slice(text.as_bytes());
    let mut out = Vec::new();
    out.extend_from_slice(id);
    out.extend_from_slice(&id3_syncsafe(body.len()));
    out.extend_from_slice(&[0, 0]); // flags
    out.extend_from_slice(&body);
    out
}

/// 组一个 ID3v2.4 tag（作为 WAV 的 `id3 ` 块）。只装歌词类帧。
///
/// 之前写的是 v2.3 头 + UTF-8 文本编码（0x03）——v2.3 只允许 Latin-1/UTF-16，
/// UTF-8 是 v2.4 才有的；且 v2.3 的帧长度是普通大端 u32，不是同步安全整数。
/// 现在统一按 v2.4 写：UTF-8 + syncsafe 帧长/标签长度。
/// SYLT 需要（encoding, lang, timestamp format, content type, descriptor,
/// 若干 {text, 时间戳} 条目）结构，不能直接塞纯文本，形如 text frame 的
/// SYLT 是畸形帧——暂时不写 SYLT（歌词仍走 USLT）。
fn uslt_lang(hint: Option<&str>) -> [u8; 3] {
    // ISO-639-2 三字母码。源码里常见两字母码（zh/ja/en…）先归一化为 3 字母；
    // 未知/缺失回退 eng（保持旧行为）。
    const FALLBACK: [u8; 3] = *b"eng";
    let Some(h) = hint else {
        return FALLBACK;
    };
    let h = h.trim().to_ascii_lowercase();
    let mapped = match h.as_str() {
        "zh" | "zho" | "chi" => "zho",
        "ja" | "jpn" => "jpn",
        "ko" | "kor" => "kor",
        "en" | "eng" => "eng",
        "fr" | "fra" | "fre" => "fra",
        "de" | "deu" | "ger" => "deu",
        "es" | "spa" => "spa",
        "ru" | "rus" => "rus",
        "it" | "ita" => "ita",
        "pt" | "por" => "por",
        "nl" | "nld" | "dut" => "nld",
        "pl" | "pol" => "pol",
        "sv" | "swe" => "swe",
        "fi" | "fin" => "fin",
        "cs" | "ces" | "cze" => "ces",
        "tr" | "tur" => "tur",
        "uk" | "ukr" => "ukr",
        "vi" | "vie" => "vie",
        "th" | "tha" => "tha",
        _ => "",
    };
    if !mapped.is_empty() {
        let b = mapped.as_bytes();
        return [b[0], b[1], b[2]];
    }
    let b = h.as_bytes();
    if b.len() == 3 && b.iter().all(|c| c.is_ascii_alphabetic()) {
        [b[0], b[1], b[2]]
    } else {
        FALLBACK
    }
}

fn build_id3(pairs: &[Id3Pair]) -> Vec<u8> {
    let mut frames = Vec::new();
    // 同一 (帧 ID, 语言) 只保留第一条：多个 LYRIC 键/多语言后缀并存时旧实现
    // 会写多条 USLT，ffmpeg 读回只取第一条，后面的静默丢；不同语言各留一条。
    let mut seen: Vec<([u8; 4], [u8; 3])> = Vec::new();
    for (k, v, lang_hint) in pairs {
        let (id, is_uslt): ([u8; 4], bool) = match k.as_str() {
            // is_lyric_key 认的全部歌词键都要产出帧：旧实现漏了
            // UNSYNCED LYRICS（带空格）与 SYNCED*，整段歌词静默消失。
            // SYNCED* 的带时间戳文本按普通 USLT 降级写入（不丢弃；SYLT 需要
            // (lang,timestamp format,content type,descriptor,entries) 结构，暂时不写）。
            "LYRICS" | "UNSYNCEDLYRICS" | "UNSYNCED_LYRICS" | "UNSYNCED LYRICS"
            | "SYNCEDLYRICS" | "SYNCED_LYRICS" => (*b"USLT", true),
            // LYRICIST 不映射 TCOM（那会顶掉 COMPOSER）；ID3v2.4 的 TEXT 是
            // “Lyricist/text writer”，两者可各写一帧共存。
            "COMPOSER" => (*b"TCOM", false),
            "LYRICIST" => (*b"TEXT", false),
            "ALBUMARTIST" => (*b"TPE2", false),
            _ => continue,
        };
        let lang = if is_uslt {
            uslt_lang(lang_hint.as_deref())
        } else {
            [0u8; 3]
        };
        if seen.iter().any(|(sid, slang)| *sid == id && *slang == lang) {
            continue;
        }
        seen.push((id, lang));
        if is_uslt {
            // USLT: encoding(1) + lang(3) + descriptor(NUL) + text
            let mut body = vec![0x03u8];
            body.extend_from_slice(&lang);
            body.push(0);
            body.extend_from_slice(v.as_bytes());
            frames.extend_from_slice(&id);
            frames.extend_from_slice(&id3_syncsafe(body.len()));
            frames.extend_from_slice(&[0, 0]);
            frames.extend_from_slice(&body);
        } else {
            frames.extend_from_slice(&id3_text_frame(&id, v));
        }
    }
    if frames.is_empty() {
        return Vec::new();
    }
    // ID3v2.4 header: "ID3" + ver(2) + flags(1) + 同步安全长度(4)
    let ss = id3_syncsafe(frames.len());
    let mut out = Vec::new();
    out.extend_from_slice(b"ID3");
    out.extend_from_slice(&[0x04, 0x00, 0x00]);
    out.extend_from_slice(&ss);
    out.extend_from_slice(&frames);
    out
}

fn riff_chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0); // RIFF 要求偶数长度，补位字节不计入 size
    }
    out
}

/// 往已经写好的 WAV 文件里追加标签。
///
/// hound 只写 `fmt ` + `data`，标签得自己加。做法是**追加**而不是重写：在
/// 文件末尾补一个 `LIST/INFO`（还有需要的话一个 `id3 `），读 WAV 的人会一路
/// 扫到 EOF，实测 ffmpeg / ffprobe 都能正常读出来。
///
/// 封面不通往 WAV：wav muxer 完全不支持视频流，硬塞会让 ffmpeg 写出 0 字节
/// 文件。所以这里只搬标签。
pub fn inject_into_wav(path: &Path, source: Option<&Path>) -> Result<()> {
    let extra = build_wav_extra(source);
    inject_wav_extra(path, &extra)
}

/// 读取 source 的标签并构建 WAV 追加块（LIST/INFO + id3）。读不到时打 warning
/// 并返回空块（保持旧行为：音频已写好，不因标签让整次转换失败）。
pub fn build_wav_extra(source: Option<&Path>) -> Vec<u8> {
    let Some(src) = source else { return Vec::new() };
    let blocks = match load_source_blocks(src) {
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "warning: 读不到 {} 的元数据（{e}），输出将不含原标签",
                src.display()
            );
            return Vec::new();
        }
    };
    let comments = tags_from_blocks(&blocks);
    build_wav_extra_from_comments(&comments)
}

fn build_wav_extra_from_comments(comments: &[String]) -> Vec<u8> {
    if comments.is_empty() {
        return Vec::new();
    }

    // LIST/INFO 主体
    let mut info = Vec::new();
    info.extend_from_slice(b"INFO");
    let mut seen_info_keys: Vec<[u8; 4]> = Vec::new();
    for c in &comments {
        let Some((k, v)) = c.split_once('=') else {
            continue;
        };
        if let Some(key) = riff_info_key(k) {
            if v.is_empty() {
                continue;
            }
            // 同一个 RIFF INFO 键只写一次（多来源重复 ARTIST 等只保留第一条）；
            // ALBUMARTIST 已不映射 IART（改走 id3 的 TPE2），不会顶掉 ARTIST。
            if seen_info_keys.contains(&key) {
                continue;
            }
            seen_info_keys.push(key);
            let mut val = v.as_bytes().to_vec();
            val.push(0); // INFO 值是 NUL 结尾字符串
            info.extend_from_slice(&riff_chunk(&key, &val));
        }
    }

    let mut extra = Vec::new();
    if info.len() > 4 {
        extra.extend_from_slice(&riff_chunk(b"LIST", &info));
    }

    // 歌词类 → id3 块（WAV 的 ID3 约定就是四字键 "id3 "）
    let pairs = id3_only_tags(&comments);
    if !pairs.is_empty() {
        let id3 = build_id3(&pairs);
        if !id3.is_empty() {
            extra.extend_from_slice(&riff_chunk(b"id3 ", &id3));
        }
    }

    extra
}

/// 扫描 RIFF chunk，返回 (data chunk 结尾偏移, data 长度是否为奇数)。
fn find_wav_data(f: &mut File, file_len: u64) -> Option<(u64, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut magic = [0u8; 4];
    f.seek(SeekFrom::Start(0)).ok()?;
    f.read_exact(&mut magic).ok()?;
    if &magic != b"RIFF" {
        return None;
    }
    let mut p: u64 = 12;
    while p.saturating_add(8) <= file_len {
        f.seek(SeekFrom::Start(p)).ok()?;
        let mut hdr = [0u8; 8];
        f.read_exact(&mut hdr).ok()?;
        let sz = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        if &hdr[0..4] == b"data" {
            return Some((p.saturating_add(8).saturating_add(sz), sz % 2 == 1));
        }
        let next = p
            .saturating_add(8)
            .saturating_add(sz)
            .saturating_add(sz & 1);
        if next <= p {
            break;
        }
        p = next;
    }
    None
}

/// 只给奇数长度的 data chunk 补 RIFF 的 pad 字节，并更新 RIFF 长度。
/// 已经补过（file_len == data_end + 1）或 data 不是末尾时不动作。
pub fn pad_wav_data_chunk(path: &Path) -> Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {} for padding", path.display()))?;
    let file_len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let Some((data_end, odd)) = find_wav_data(&mut f, file_len) else {
        return Ok(());
    };
    if !odd || file_len != data_end {
        return Ok(());
    }
    let total = data_end.saturating_add(1);
    if total - 8 > u32::MAX as u64 {
        bail!("{}：data 块已到 RIFF 4 GiB 上限，无法补 pad", path.display());
    }
    f.seek(SeekFrom::Start(data_end))
        .context("seeking to WAV data end")?;
    f.write_all(&[0]).context("padding WAV data chunk")?;
    f.seek(SeekFrom::Start(4))
        .context("seeking to RIFF size field")?;
    f.write_all(&((total - 8) as u32).to_le_bytes())
        .context("updating RIFF size field")?;
    f.flush().ok();
    Ok(())
}

/// 往已经写好的 WAV 追加预构建好的标签块（LIST/INFO + id3）。数据块的奇数 pad
/// 若尚未写（file_len == data_end）会先补上；RIFF 总长超 4 GiB 时在写之前 Err，
/// 不写出长度越界的畸形文件（旧实现只打 warning 继续）。
pub fn inject_wav_extra(path: &Path, extra: &[u8]) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    // 注意：不能用 append(true)。O_APPEND 下 seek 会被内核忽略，写完标签就再也
    // 回不到文件头去改 RIFF 的长度字段了。这里用读写方式打开，自己 seek 到末尾追加。
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {} for appending tags", path.display()))?;
    let file_len = f.metadata().map(|m| m.len()).unwrap_or(0);
    // 只有标准 RIFF/WAVE 的长度字段在偏移 4（RF64 / WAVE64 不是这个布局）。
    let mut magic = [0u8; 4];
    let is_riff = f.read_exact(&mut magic).is_ok() && &magic == b"RIFF";
    // data chunk 若为奇数长度，RIFF 规定要补一个字节；hound 不补，我们补上。
    // 只读 chunk 头（seek 跳过 body），绝不把整份 WAV 读进内存判断奇偶。
    let mut need_pad = false;
    if let Some((data_end, odd)) = find_wav_data(&mut f, file_len) {
        need_pad = odd && file_len == data_end;
    }
    if extra.is_empty() && !need_pad {
        return Ok(());
    }
    let total_after = file_len
        .saturating_add(if need_pad { 1 } else { 0 })
        .saturating_add(extra.len() as u64);
    if is_riff && total_after > u32::MAX as u64 + 8 {
        bail!(
            "WAV 追加标签后总长 {} 字节，RIFF 长度字段（u32）表示不了；请改用 FLAC（--format flac）",
            total_after
        );
    }
    f.seek(SeekFrom::End(0)).context("seeking to end of WAV")?;
    if need_pad {
        f.write_all(&[0]).context("padding WAV data chunk")?;
    }
    f.write_all(extra).context("appending WAV tags")?;
    // RIFF 头里的长度字段 = 文件总长 - 8。追加了标签却不改它，文件就是畸形的：
    // 按规范走的解析器（不一路扫到 EOF 的那种）会忽略追加在后面的标签，等于白写。
    let total = f.stream_position().context("querying WAV length")?;
    if is_riff && total > 8 {
        let riff_size = total - 8;
        if riff_size > u32::MAX as u64 {
            bail!(
                "WAV 追加标签后 RIFF 长度 {} 超过 u32 上限（文件 {} 字节），拒绝写出畸形文件",
                riff_size,
                total
            );
        }
        f.seek(SeekFrom::Start(4))
            .context("seeking to RIFF size field")?;
        f.write_all(&(riff_size as u32).to_le_bytes())
            .context("updating RIFF size field")?;
    }
    f.flush().ok();
    Ok(())
}

// =====================================================================
// 侧车歌词（.lrc）
// =====================================================================

/// 两个路径是不是同一个已存在的文件。
///
/// Unix 上比 (dev, ino)——这是唯一可靠的办法：`PathBuf` 的 `==` 是按组件
/// 字符串比的，`./a.lrc` 和 `a.lrc`、`x/../a.lrc` 和 `a.lrc` 都不相等，
/// 但它们是同一个文件。Windows 上退回规范化路径比较。
///
/// 两边都必须已存在才能判定；有一个不存在就返回 false（那就不可能是"同一个
/// 已存在的文件"，后续 copy 也不会自毁）。
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
            return false;
        };
        ma.dev() == mb.dev() && ma.ino() == mb.ino()
    }
    #[cfg(not(unix))]
    {
        // Windows 没有稳定的 inode 接口，用规范化路径兜底。
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }
}

/// 输入旁边如果有同名 `.lrc`，把它拷到输出旁边（改成输出的名字）。
///
/// 播放器是按“音频文件名”去找歌词的：`song_5.1.flac` 要配 `song_5.1.lrc`。
/// 不做这一步，用户放在旁边的歌词就成了孤儿。
pub fn copy_sidecar_lyrics(output: &Path, source: &Path) {
    let Some(src_dir) = source.parent() else {
        return;
    };
    let Some(src_stem) = source.file_stem().and_then(|s| s.to_str()) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(if src_dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        src_dir
    }) else {
        return;
    };
    // 先把所有候选收集齐：Linux 上同目录同时有 song.lrc 和 SONG.LRC 时，旧实现
    // 两个都匹配、各 copy 一次到同一个 dest，后写的覆盖先写的（结果看 read_dir 顺序）。
    let mut cands: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let is_lrc = p
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| x.eq_ignore_ascii_case("lrc"))
                .unwrap_or(false);
            is_lrc
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case(src_stem))
                    .unwrap_or(false)
        })
        .collect();
    if cands.is_empty() {
        return;
    }
    cands.sort();
    // 选一个明确候选：字节级完全同名 > 全小写相等 > 字典序第一。
    let lower_stem = src_stem.to_ascii_lowercase();
    let pick = cands
        .iter()
        .find(|p| p.file_stem().and_then(|s| s.to_str()) == Some(src_stem))
        .cloned()
        .or_else(|| {
            cands
                .iter()
                .find(|p| {
                    p.file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase() == lower_stem)
                        .unwrap_or(false)
                })
                .cloned()
        })
        .or_else(|| cands.first().cloned());
    let Some(pick) = pick else {
        return;
    };
    let Some(out_stem) = output.file_stem().and_then(|s| s.to_str()) else {
        return;
    };
    let dest = match output.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(format!("{out_stem}.lrc")),
        _ => PathBuf::from(format!("{out_stem}.lrc")),
    };
    // 别把源和目标是同一个文件的情况漏掉。
    //
    // `std::fs::copy` 在 Linux 上不检查同文件：它用 O_TRUNC 打开目标再读源，
    // 于是 copy(a, a) 把文件截成 0 字节，歌词直接没了。而 `dest == p` 这种
    // PathBuf 比较是逐组件比的，`./song.lrc` 与 `song.lrc` 并不相等（源那边
    // 走 read_dir('.') 会带上前导 "./"），所以相对路径调用时这层防护形同虚设。
    if same_file(&pick, &dest) {
        return; // 同名同地（比如原地覆盖），不用动
    }
    if dest.exists() {
        // 目标已有歌词：内容相同就不用动；不同则保留用户自己的文件并提示，
        // 不静默覆盖（旧实现无条件 copy，用户手改的侧车歌词会被抹掉）。
        let same = matches!(
            (std::fs::read(&pick), std::fs::read(&dest)),
            (Ok(a), Ok(b)) if a == b
        );
        if !same {
            eprintln!(
                "warning: 输出侧车歌词 {} 已存在且与源歌词不同，保留原文件（未覆盖）",
                dest.display()
            );
        }
        return;
    }
    if let Err(err) = std::fs::copy(&pick, &dest) {
        eprintln!("warning: 复制歌词 {} 失败（{err}）", pick.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vorbis_roundtrip() {
        let comments = vec!["TITLE=Song".to_string(), "LYRICS=la la".to_string()];
        let payload = build_vorbis("upmix-core", &comments);
        assert_eq!(parse_vorbis(&payload), comments);
    }

    #[test]
    fn merge_keeps_source_tags_and_adds_mask() {
        let src_vc = build_vorbis(
            "ref",
            &["TITLE=Song".to_string(), "LYRICS=la la".to_string()],
        );
        let source: Vec<Block> = vec![(T_VORBIS_COMMENT, src_vc), (T_PICTURE, vec![1, 2, 3])];
        let out = build_output_blocks(
            &source,
            &["WAVEFORMATEXTENSIBLE_CHANNEL_MASK=0x003F".to_string()],
        );
        // picture preserved
        assert!(out.iter().any(|(t, _)| *t == T_PICTURE));
        // vorbis merged
        let vc = out.iter().find(|(t, _)| *t == T_VORBIS_COMMENT).unwrap();
        let tags = parse_vorbis(&vc.1);
        assert!(tags.iter().any(|c| c == "TITLE=Song"));
        assert!(tags.iter().any(|c| c == "LYRICS=la la"));
        assert!(tags.iter().any(|c| c.contains("CHANNEL_MASK")));
        // 源里同 key 的旧掩码（0x0003）必须被 extra 的 0x003F 覆盖，不能两条并存。
        let src_old = build_vorbis(
            "ref",
            &[
                "WAVEFORMATEXTENSIBLE_CHANNEL_MASK=0x0003".to_string(),
                "TITLE=Song".to_string(),
            ],
        );
        let out = build_output_blocks(
            &[(T_VORBIS_COMMENT, src_old)],
            &["WAVEFORMATEXTENSIBLE_CHANNEL_MASK=0x003F".to_string()],
        );
        let vc = out.iter().find(|(t, _)| *t == T_VORBIS_COMMENT).unwrap();
        let masks: Vec<String> = parse_vorbis(&vc.1)
            .into_iter()
            .filter(|c| c.starts_with("WAVEFORMATEXTENSIBLE_CHANNEL_MASK="))
            .collect();
        assert_eq!(
            masks,
            vec!["WAVEFORMATEXTENSIBLE_CHANNEL_MASK=0x003F".to_string()],
            "旧掩码没被按 key 覆盖"
        );
    }

    #[test]
    fn riff_keys_map() {
        assert_eq!(riff_info_key("TITLE"), Some(*b"INAM"));
        assert_eq!(riff_info_key("artist"), Some(*b"IART"));
        assert_eq!(riff_info_key("ALBUM"), Some(*b"IPRD"));
        assert_eq!(riff_info_key("LYRICS"), None); // 歌词走 id3
    }

    #[test]
    fn id3_block_carries_lyrics() {
        let blocks: Vec<Block> = vec![(
            T_VORBIS_COMMENT,
            build_vorbis("t", &["TITLE=S".to_string(), "LYRICS=hello".to_string()]),
        )];
        let pairs = id3_only_tags(&tags_from_blocks(&blocks));
        assert_eq!(pairs.len(), 1);
        let id3 = build_id3(&pairs);
        assert!(id3.starts_with(b"ID3"));
        assert!(id3.windows(4).any(|w| w == b"USLT"));
        assert!(id3.windows(5).any(|w| w == b"hello"));
    }

    /// 回归测试：ffmpeg 从 ID3 的 USLT 帧读歌词时键名带语言后缀（`lyrics-eng`）。
    ///
    /// 上面那个测试用的是裸 `LYRICS`，所以**发现不了**这个 bug——真实 MP3/WAV
    /// 的歌词都读出 `lyrics-eng`，结果 WAV 输出一个 `id3 ` 块都不写，歌词静默丢失。
    #[test]
    fn id3_block_accepts_language_suffixed_lyrics() {
        let blocks: Vec<Block> = vec![(
            T_VORBIS_COMMENT,
            build_vorbis(
                "t",
                &[
                    "TITLE=S".to_string(),
                    "lyrics-eng=hello".to_string(),
                    "UNSYNCEDLYRICS-zho=中文词".to_string(),
                    "COMPOSER-eng=某人".to_string(),
                ],
            ),
        )];
        let pairs = id3_only_tags(&tags_from_blocks(&blocks));
        let keys: Vec<&str> = pairs.iter().map(|(k, _, _)| k.as_str()).collect();
        assert!(keys.contains(&"LYRICS"), "lyrics-eng 没被认出来：{keys:?}");
        assert!(
            keys.contains(&"UNSYNCEDLYRICS"),
            "UNSYNCEDLYRICS-zho 没被认出来：{keys:?}"
        );
        assert!(
            keys.contains(&"COMPOSER"),
            "COMPOSER-eng 没被认出来：{keys:?}"
        );
        let id3 = build_id3(&pairs);
        assert!(id3.windows(4).any(|w| w == b"USLT"));
        assert!(id3.windows(5).any(|w| w == b"hello"));
        assert!(id3.windows(4).any(|w| w == b"TCOM"));
    }

    #[test]
    fn every_lyric_key_and_language_produces_id3_frames() {
        let comments: Vec<String> = [
            "UNSYNCED LYRICS=space key",
            "SYNCEDLYRICS=[00:01]synced",
            "SYNCED_LYRICS=[00:02]under",
            "LYRICIST=Writer",
            "ALBUMARTIST=Various",
            "lyrics-zho=中文歌词",
            "lyrics-eng=english",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let pairs = id3_only_tags(&comments);
        // is_lyric_key 认的键 + ALBUMARTIST 都要进 pairs，不能再有静默丢弃。
        let keys: Vec<&str> = pairs.iter().map(|(k, _, _)| k.as_str()).collect();
        for k in ["UNSYNCED LYRICS", "SYNCEDLYRICS", "SYNCED_LYRICS", "LYRICIST", "ALBUMARTIST"] {
            assert!(keys.contains(&k), "{k} 没进 id3 pairs：{keys:?}");
        }
        let id3 = build_id3(&pairs);
        let uslt = id3.windows(4).filter(|w| *w == b"USLT").count();
        assert!(
            uslt >= 2,
            "中文与英文歌词应各留一条 USLT（同语言去重后剩 2 条）：count={uslt}"
        );
        assert!(id3.windows(4).any(|w| w == b"TEXT"), "LYRICIST 应写 TEXT 帧");
        assert!(id3.windows(4).any(|w| w == b"TPE2"), "ALBUMARTIST 应写 TPE2 帧");
        // 语言后缀要进 USLT 的 lang 字段（帧布局：id4+size4+flags2+enc1+lang3）。
        assert!(
            id3.windows(14)
                .any(|w| &w[0..4] == b"USLT" && w[10] == 0x03 && &w[11..14] == b"zho"),
            "中文歌词的 USLT 语言码应为 zho"
        );
        // 自洽：写出的 ID3 能被本地解析器读回（zho 中文歌词 / 去重后同语言只一条）。
        let back = parse_id3_comments(&id3);
        assert!(
            back.iter().any(|c| c == "LYRICS-zho=中文歌词"),
            "中文歌词没写进 USLT：{back:?}"
        );
        let eng_count = back.iter().filter(|c| c.starts_with("LYRICS-eng=")).count();
        assert_eq!(eng_count, 1, "同一语言只能留一条 USLT（去重失败）：{back:?}");
        assert!(back.iter().any(|c| c == "LYRICIST=Writer"));
        assert!(back.iter().any(|c| c == "ALBUMARTIST=Various"));
    }

    #[test]
    fn tag_basename_keeps_non_lyric_keys_intact() {
        assert_eq!(tag_basename("lyrics-eng"), "LYRICS");
        assert_eq!(tag_basename("LYRICS"), "LYRICS");
        assert_eq!(tag_basename("Lyrics-ENG"), "LYRICS");
        // 这些不是歌词类，后缀不能被剥掉——否则 ENCODED-BY 会变成 ENCODED。
        assert_eq!(tag_basename("ENCODED-BY"), "ENCODED-BY");
        assert_eq!(tag_basename("encoded-by"), "ENCODED-BY");
        assert_eq!(tag_basename("TITLE"), "TITLE");
        // 后缀不是语言码（太长/含数字）也不剥。
        assert_eq!(tag_basename("LYRICS-ENGLISH"), "LYRICS-ENGLISH");
        assert_eq!(tag_basename("LYRICS-1"), "LYRICS-1");
    }

    #[test]
    fn riff_chunk_pads_odd_body() {
        let c = riff_chunk(b"INAM", b"abc");
        assert_eq!(c.len(), 4 + 4 + 4); // id + size + 3 字节 + 1 补位
        assert_eq!(u32::from_le_bytes([c[4], c[5], c[6], c[7]]), 3);
    }

    /// 回归测试：这条正是原始 bug 的现场。
    ///
    /// 以前 `inject_into_flac` 只认 FLAC 源，非 FLAC 直接退化成空元数据，
    /// 而且调用处 `.ok()` 把错误吞了。下面这堆测试全都只喂手工构造的 FLAC 块，
    /// **没有一个**能发现那个问题——所以单独补一个走 donor 的。
    ///
    /// 需要 ffmpeg（donor 靠它）。没有就跳过，不误报失败。
    #[test]
    fn non_flac_source_yields_tags() {
        use std::process::Stdio;
        let probe = std::process::Command::new(ffmpeg_bin())
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // 只有"根本没这个程序"才跳过；ffmpeg 在但跑挂了属于真问题，要让它红。
        match probe {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skip non_flac_source_yields_tags: 本机没有 ffmpeg");
                return;
            }
            Err(e) => panic!("ffmpeg 起不来：{e}"),
            Ok(_) => {}
        }

        // 手写一个带 LIST/INFO 的最小 WAV（0.1 秒静音立体声）。
        // 不用 ffmpeg 生成源，是为了确保"源不是 FLAC"这一点由测试自己控制。
        let frames = 4410usize;
        let data_len = (frames * 2 * 2) as u32;
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(b"WAVE");
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes()); // PCM
        body.extend_from_slice(&2u16.to_le_bytes()); // 立体声
        body.extend_from_slice(&44100u32.to_le_bytes());
        body.extend_from_slice(&(44100u32 * 4).to_le_bytes()); // byte rate
        body.extend_from_slice(&4u16.to_le_bytes()); // block align
        body.extend_from_slice(&16u16.to_le_bytes()); // 位深
        body.extend_from_slice(b"data");
        body.extend_from_slice(&data_len.to_le_bytes());
        body.extend_from_slice(&vec![0u8; data_len as usize]);
        let mut info: Vec<u8> = Vec::new();
        info.extend_from_slice(b"INFO");
        info.extend_from_slice(&riff_chunk(b"INAM", b"DonorTitle"));
        info.extend_from_slice(&riff_chunk(b"IART", b"DonorArtist"));
        body.extend_from_slice(b"LIST");
        body.extend_from_slice(&(info.len() as u32).to_le_bytes());
        body.extend_from_slice(&info);
        let mut wav: Vec<u8> = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(body.len() as u32).to_le_bytes());
        wav.extend_from_slice(&body);

        let src = std::env::temp_dir().join(format!("upmix-donor-test-{}.wav", std::process::id()));
        std::fs::write(&src, &wav).unwrap();

        let blocks = load_source_blocks(&src).expect("非 FLAC 源要能通过 donor 拿到元数据");
        let joined = tags_from_blocks(&blocks).join("\n").to_lowercase();
        assert!(
            joined.contains("donortitle"),
            "donor 没把标题抽出来，拿到的标签是：{joined}"
        );
        assert!(
            joined.contains("donorartist"),
            "donor 没把歌手抽出来，拿到的标签是：{joined}"
        );

        let _ = std::fs::remove_file(&src);
    }

    /// 回归测试：源和目标是同一个 `.lrc` 时不能把它清空。
    ///
    /// `std::fs::copy` 在 Linux 上不检查同文件：它用 O_TRUNC 打开目标再读源，
    /// 于是 copy(a, a) 把文件截成 0 字节。而原来的防护 `dest == p` 是按组件比
    /// PathBuf 的，`./song.lrc` 与 `song.lrc` 不相等（源走 read_dir('.') 会带上
    /// "./"），相对路径调用时根本拦不住——歌词会被静默清空。
    #[test]
    fn sidecar_copy_does_not_truncate_same_file() {
        let dir = std::env::temp_dir().join(format!("upmix-lrc-same-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let lrc = dir.join("song.lrc");
        std::fs::write(&lrc, b"[00:01]precious").unwrap();
        // 输出名就是源名（原地覆盖），此时 dest 与源是同一个文件。
        let audio = dir.join("song.lrc");
        copy_sidecar_lyrics(&lrc, &audio);

        let after = std::fs::read(&lrc).unwrap();
        assert_eq!(
            after,
            b"[00:01]precious",
            "同名覆盖时 .lrc 被清空了（长度 {}）",
            after.len()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 相对路径（不带目录分隔符）调用时，源与目标同样要判定为同一文件。
    #[test]
    fn same_file_handles_dot_prefix() {
        let dir = std::env::temp_dir().join(format!("upmix-same-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.lrc");
        std::fs::write(&f, b"x").unwrap();

        // 同一文件的不同写法都必须判定相等。
        let dotted = dir.join(".").join("a.lrc");
        assert!(same_file(&f, &f));
        assert!(same_file(&f, &dotted), "a.lrc 与 ./a.lrc 应视为同一文件");
        assert!(!same_file(&f, &dir.join("b.lrc")));
        // 不存在的路径不能误判成同一文件。
        assert!(!same_file(&f, &dir.join("nope.lrc")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn container_noise_is_filtered() {
        assert!(is_container_noise("handler_name=SoundHandler"));
        assert!(is_container_noise("major_brand=M4A "));
        assert!(is_container_noise("language=und"));
        assert!(!is_container_noise("TITLE=Song"));
        assert!(!is_container_noise("artist=Some Artist"));
        // 过滤后 m4a 的垃圾不会进输出
        let vc = build_vorbis(
            "t",
            &[
                "handler_name=S".to_string(),
                "title=T".to_string(),
                "language=und".to_string(),
            ],
        );
        let tags = tags_from_blocks(&[(T_VORBIS_COMMENT, vc)]);
        assert_eq!(tags, vec!["title=T".to_string()]);
    }

    /// 手搓一个只有元数据块、没有音频帧的 FLAC。
    ///
    /// `read_flac_blocks` 是纯字节解析（不经过 claxon），所以这样造出来的文件
    /// 足够当“带标签的源”用，而且不依赖 ffmpeg 或 flac CLI。
    fn fake_flac(tags: &[&str]) -> Vec<u8> {
        let vc = build_vorbis(
            "test",
            &tags.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        );
        let mut out = Vec::new();
        out.extend_from_slice(b"fLaC");
        // STREAMINFO：类型 0，固定 34 字节，内容无所谓（read_flac_blocks 会跳过）
        out.push(0x00);
        out.extend_from_slice(&[0, 0, 34]);
        out.extend_from_slice(&[0u8; 34]);
        // VORBIS_COMMENT：类型 4，置 last 位
        out.push(0x80 | 4);
        out.extend_from_slice(&[
            (vc.len() >> 16) as u8,
            (vc.len() >> 8) as u8,
            vc.len() as u8,
        ]);
        out.extend_from_slice(&vc);
        out
    }

    /// 手搓一个 fmt + data 的最小 WAV（data 长度可以是奇数，用来验补齐字节）。
    fn fake_wav(data_len: usize) -> Vec<u8> {
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(b"WAVE");
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes()); // PCM
        body.extend_from_slice(&6u16.to_le_bytes()); // 6 声道
        body.extend_from_slice(&48000u32.to_le_bytes());
        body.extend_from_slice(&(48000u32 * 6 * 2).to_le_bytes());
        body.extend_from_slice(&(6u16 * 2).to_le_bytes());
        body.extend_from_slice(&16u16.to_le_bytes());
        body.extend_from_slice(b"data");
        body.extend_from_slice(&(data_len as u32).to_le_bytes());
        body.extend_from_slice(&vec![0u8; data_len]);
        let mut wav: Vec<u8> = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(body.len() as u32).to_le_bytes());
        wav.extend_from_slice(&body);
        wav
    }

    /// 回归测试：往 WAV 追加标签后，RIFF 头里的长度字段必须跟着更新。
    ///
    /// 之前是用 `append(true)` 打开文件追加的，而 O_APPEND 下 seek 会被内核忽略，
    /// 于是长度字段永远停在 hound 写完时的值。按规范走的解析器据此认为文件在标签
    /// 之前就结束了——追加的标签等于白写。奇数长度的 data 块还要多补一个字节。
    #[test]
    fn wav_riff_size_follows_appended_tags() {
        for data_len in [100usize, 101] {
            let src = unique_temp("riffsize-src", "flac");
            std::fs::write(&src, fake_flac(&["TITLE=Song", "ARTIST=Someone"])).unwrap();

            let out = unique_temp("riffsize-out", "wav");
            std::fs::write(&out, fake_wav(data_len)).unwrap();
            let before = std::fs::read(&out).unwrap().len();

            inject_into_wav(&out, Some(&src)).unwrap();

            let d = std::fs::read(&out).unwrap();
            assert!(d.len() > before, "data_len={data_len}：标签根本没被追加进去");
            let riff_size = u32::from_le_bytes([d[4], d[5], d[6], d[7]]) as usize;
            assert_eq!(
                riff_size,
                d.len() - 8,
                "data_len={data_len}：追加标签后 RIFF 长度字段没更新（声明 {riff_size}，实际 {}）",
                d.len() - 8
            );
            // 追加的 LIST 必须落在声明的范围之内，否则解析器看不见它。
            let list_at = d.windows(4).position(|w| w == b"LIST").expect("没有 LIST 块");
            assert!(
                list_at < riff_size + 8,
                "data_len={data_len}：LIST 块（偏移 {list_at}）落在 RIFF 声明范围之外"
            );

            let _ = std::fs::remove_file(&src);
            let _ = std::fs::remove_file(&out);
        }
    }
}
