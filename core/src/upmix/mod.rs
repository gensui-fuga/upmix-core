//! Stereo -> 5.1 upmixer.
//!
//! Algorithm: short-time Fourier analysis of the two input channels, then a
//! per-time-frequency-bin **spatial decomposition** (the core idea borrowed
//! from FFmpeg's `af_surround`). For every bin we estimate a 2-D position
//! `(x, y)` from the inter-channel magnitude difference and phase difference:
//!
//! * `x`  = left/right panning  (`+1` left/L-dominant .. `-1` right/R-dominant)
//! * `y`  = front/back          (`+1` correlated/front .. `-1` decorrelated/back)
//!
//! A power-law gain factor per output channel then distributes each bin. On top
//! of that base we apply the rules derived from real 5.1 production practice:
//!
//! * **Center** carries the correlated (mid / vocal) energy, with a mild vocal
//!   band emphasis so the singer sits dead centre.
//! * **LFE** is a dedicated 20-120 Hz low-pass of the mid signal, at a level
//!   trimmed for the +10 dB LFE playback convention.
//! * **Surrounds** get only the decorrelated, mid/high band (>= 200 Hz, no bass)
//!   and are attenuated ~3 dB, then delayed (Haas) and all-pass decorrelated so
//!   they read as ambience instead of stealing the front image.
//!
//! Output channel order is FL, FR, FC, LFE, BL, BR which FFmpeg reports as
//! `channel_layout=5.1`.

use crate::dsp::biquad::AllpassChain;
use crate::dsp::delay::DelayLine;
use crate::dsp::stft::Stft;
use crate::io::pcm::AudioBuffer;
use anyhow::{bail, Result};
use rayon::prelude::*;
use rustfft::num_complex::Complex;
use std::f64::consts::PI;

pub const CH_FL: usize = 0;
pub const CH_FR: usize = 1;
pub const CH_FC: usize = 2;
pub const CH_LFE: usize = 3;
pub const CH_BL: usize = 4;
pub const CH_BR: usize = 5;
pub const N_OUT: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormalizeMode {
    /// Leave levels untouched.
    None,
    /// Only attenuate, by a single global factor, if the mix would clip.
    Peak,
    /// Soft (tanh) limiting on samples above the threshold.
    Limiter,
}

#[derive(Debug, Clone)]
pub struct UpmixConfig {
    /// STFT window size (power of two). 4096 is a good tonal/transient balance.
    pub win_size: usize,
    /// Haas delay for the surround channels, in milliseconds.
    pub surround_delay_ms: f64,
    /// Surround channel level relative to the fronts (dB).
    pub surround_gain_db: f64,
    /// LFE level relative to the mid signal (dB).
    pub lfe_gain_db: f64,
    /// LFE pass-band lower edge (Hz).
    pub lfe_low_hz: f64,
    /// LFE pass-band upper edge (Hz).
    pub lfe_high_hz: f64,
    /// Surround band lower edge (Hz) - keeps bass out of the surrounds.
    pub surround_low_hz: f64,
    /// Surround band upper edge (Hz).
    pub surround_high_hz: f64,
    /// Front/back separation exponent (spread).
    pub fx: f64,
    pub fy: f64,
    /// Center vocal-band emphasis (dB).
    pub vocal_boost_db: f64,
    pub vocal_low_hz: f64,
    pub vocal_high_hz: f64,
    pub normalize: NormalizeMode,
    /// Apply an all-pass decorrelation chain on the surrounds.
    pub decorrelate: bool,
    /// Scale the mix so an ITU-R BS.775 down-mix matches the original stereo level.
    pub downmix_compat: bool,
}

impl Default for UpmixConfig {
    fn default() -> Self {
        Self {
            win_size: 4096,
            surround_delay_ms: 12.0,
            surround_gain_db: -3.0,
            lfe_gain_db: -3.0,
            lfe_low_hz: 20.0,
            lfe_high_hz: 150.0,
            surround_low_hz: 200.0,
            surround_high_hz: 16000.0,
            fx: 0.5,
            fy: 0.5,
            vocal_boost_db: 2.0,
            vocal_low_hz: 200.0,
            vocal_high_hz: 4000.0,
            normalize: NormalizeMode::Peak,
            decorrelate: true,
            downmix_compat: true,
        }
    }
}

#[inline]
fn pow_half(base: f64, exp: f64) -> f64 {
    let b = base.max(0.0);
    if (exp - 0.5).abs() < 1e-9 {
        b.sqrt()
    } else {
        b.powf(exp)
    }
}

/// Map a stereo bin to the `(x, y)` soundfield position. Ported from FFmpeg's
/// `stereo_position`.
///
/// * `a` panning difference in `[-1, 1]`
/// * `p` inter-channel phase difference in `[0, pi]`
pub fn stereo_position(a: f64, p: f64) -> (f64, f64) {
    let x = (a + a * (p * p - PI / 2.0).max(0.0)).clamp(-1.0, 1.0);
    let y = ((a * PI / 2.0 + PI).cos() * (PI / 2.0 - p / PI).cos() * 10f64.ln() + 1.0)
        .clamp(-1.0, 1.0);
    (x, y)
}

/// A cosine-tapered band window: 1 inside `[low, high]`, rolling off over
/// `width_oct` octaves on each side, 0 outside.
pub fn cosine_band(f: f64, low: f64, high: f64, width_oct: f64) -> f64 {
    if f <= 0.0 {
        return if low <= 0.0 { 1.0 } else { 0.0 };
    }
    let lo_start = low / 2f64.powf(width_oct);
    let hi_end = high * 2f64.powf(width_oct);
    if f <= lo_start || f >= hi_end {
        return 0.0;
    }
    if f >= low && f <= high {
        return 1.0;
    }
    if f < low {
        let t = (f - lo_start) / (low - lo_start);
        0.5 * (1.0 - (PI * t).cos())
    } else {
        let t = (f - high) / (hi_end - high);
        0.5 * (1.0 + (PI * t).cos())
    }
}

/// Per-bin, position-independent constants.
#[derive(Debug, Clone, Copy)]
pub struct BinConsts {
    pub lfe_win: f64,
    pub surr_win: f64,
    pub vocal_w: f64,
    pub fx: f64,
    pub fy: f64,
}

/// Decompose one stereo FFT bin into the six output-channel bins.
///
/// Pure function, independently testable.
pub fn decompose_bin(
    l: Complex<f64>,
    r: Complex<f64>,
    c: &BinConsts,
) -> [Complex<f64>; N_OUT] {
    const EPS: f64 = 1e-12;
    let l_mag = l.norm();
    let r_mag = r.norm();
    let l_phase = l.arg();
    let r_phase = r.arg();

    let mag_sum = l_mag + r_mag;
    let mag_dif = if mag_sum < EPS {
        0.0
    } else {
        (l_mag - r_mag) / mag_sum
    };
    let mut phase_dif = (l_phase - r_phase).abs();
    if phase_dif > PI {
        phase_dif = 2.0 * PI - phase_dif;
    }
    let mag_total = (l_mag * l_mag + r_mag * r_mag).sqrt();
    // 中置/LFE 的幅度必须用真正的和信号 |(L+R)/2|。
    // 旧值 (|L|+|R|)/2 对反相信号不为 0：L=-R 的低频会被错误地算成 mid，
    // 灌进 FC/LFE（实测 40Hz 反相输入让 LFE 达到单声道输入的 2 倍多）。
    let c_mag = (l + r).norm() * 0.5;
    let c_phase = (l.im + r.im).atan2(l.re + r.re);

    let (x, y) = stereo_position(mag_dif, phase_dif);

    let half_xp = 0.5 * (x + 1.0);
    let half_xn = 0.5 * (-x + 1.0);
    let half_yp = 0.5 * (y + 1.0);
    let half_yn = 0.5 * (1.0 - y);

    let fl_f = pow_half(half_xp, c.fx) * pow_half(half_yp, c.fy);
    let fr_f = pow_half(half_xn, c.fx) * pow_half(half_yp, c.fy);
    let fc_f = pow_half(1.0 - x.abs(), c.fx) * pow_half(half_yp, c.fy);
    let bl_f = pow_half(half_xp, c.fx) * pow_half(half_yn, c.fy);
    let br_f = pow_half(half_xn, c.fx) * pow_half(half_yn, c.fy);

    let fl_mag = mag_total * fl_f;
    let fr_mag = mag_total * fr_f;
    let fc_mag = c_mag * fc_f * c.vocal_w;
    let lfe_mag = c_mag * c.lfe_win;
    let bl_mag = mag_total * bl_f * c.surr_win;
    let br_mag = mag_total * br_f * c.surr_win;

    // Energy-preserving normalization: keep the summed bin energy close to the
    // stereo input so the mix does not need heavy peak attenuation.
    let out_e = fl_mag * fl_mag
        + fr_mag * fr_mag
        + fc_mag * fc_mag
        + lfe_mag * lfe_mag
        + bl_mag * bl_mag
        + br_mag * br_mag;
    let in_e = l_mag * l_mag + r_mag * r_mag;
    let g = if out_e > 1e-20 {
        (in_e / out_e).sqrt()
    } else {
        1.0
    };

    // 每个相位的 sin/cos 只算一次：FL/BL 共用 l_phase、FR/BR 共用 r_phase、
    // FC/LFE 共用 c_phase。旧实现 6 次 from_polar 重复算了 3 对三角。
    let (ls, lc) = l_phase.sin_cos();
    let (rs, rc) = r_phase.sin_cos();
    let (cs, cc) = c_phase.sin_cos();
    let fl = fl_mag * g;
    let fr = fr_mag * g;
    let fc = fc_mag * g;
    let lfe = lfe_mag * g;
    let bl = bl_mag * g;
    let br = br_mag * g;
    [
        Complex::new(fl * lc, fl * ls),
        Complex::new(fr * rc, fr * rs),
        Complex::new(fc * cc, fc * cs),
        Complex::new(lfe * cc, lfe * cs),
        Complex::new(bl * lc, bl * ls),
        Complex::new(br * rc, br * rs),
    ]
}

/// Upmix a disjoint sample range `[s0, s1)` of `input` into `out_chunk`
/// (interleaved, length `(s1 - s0) * N_OUT`). Blocks run in parallel over
/// disjoint ranges, so no synchronisation is required.
#[allow(clippy::too_many_arguments)]
fn process_range(
    input: &AudioBuffer,
    consts: &[BinConsts],
    win: usize,
    hop: usize,
    bins: usize,
    n: usize,
    s0: usize,
    s1: usize,
    out_chunk: &mut [f64],
) {
    if s1 <= s0 {
        return;
    }
    // Frames whose window covers any sample in [s0, s1).
    let f_start = (s0 / hop).saturating_sub(1);
    let f_end = (s1 - 1) / hop + 1;
    let lb_start = f_start * hop;
    let lb_end = (f_end - 1) * hop + win;
    let lb_len = lb_end - lb_start;

    let mut local = vec![0.0f64; lb_len * N_OUT];
    let mut stft = Stft::new(win);
    let lut = stft.window().to_vec();
    let mut spec_l = vec![Complex::new(0.0, 0.0); bins];
    let mut spec_r = vec![Complex::new(0.0, 0.0); bins];
    let mut spec_out: Vec<Vec<Complex<f64>>> =
        (0..N_OUT).map(|_| vec![Complex::new(0.0, 0.0); bins]).collect();
    let mut frame_l = vec![0.0f64; win];
    let mut frame_r = vec![0.0f64; win];
    let mut time = vec![0.0f64; win];

    for f in f_start..f_end {
        let p = f * hop;
        let end = (p + win).min(n);
        let len = end.saturating_sub(p);
        if len > 0 {
            frame_l[..len].copy_from_slice(&input.data[0][p..end]);
            frame_r[..len].copy_from_slice(&input.data[1][p..end]);
        }
        frame_l[len..].fill(0.0);
        frame_r[len..].fill(0.0);

        stft.forward(&frame_l, &mut spec_l);
        stft.forward(&frame_r, &mut spec_r);

        for k in 0..bins {
            let outs = decompose_bin(spec_l[k], spec_r[k], &consts[k]);
            for ch in 0..N_OUT {
                spec_out[ch][k] = outs[ch];
            }
        }

        let off = (p - lb_start) * N_OUT;
        for ch in 0..N_OUT {
            stft.inverse(&spec_out[ch], &mut time);
            for i in 0..win {
                local[off + i * N_OUT + ch] += time[i] * lut[i];
            }
        }
    }

    let lo = (s0 - lb_start) * N_OUT;
    let cnt = (s1 - s0) * N_OUT;
    out_chunk.copy_from_slice(&local[lo..lo + cnt]);
}

pub struct Upmixer {
    pub cfg: UpmixConfig,
}

impl Upmixer {
    pub fn new(cfg: UpmixConfig) -> Self {
        Self { cfg }
    }

    pub fn process(&self, input: &AudioBuffer) -> Result<AudioBuffer> {
        self.process_with_progress(input, |_, _| {})
    }

    /// Like [`Self::process`], but reports `progress(done_frames, total_frames)`
    /// after each processing batch (up to 24 callbacks, not every STFT frame;
    /// the callback contract is batch-level). `done` is clamped to `total-1`
    /// until the last batch so short inputs do not report 100% immediately.
    /// An empty input reports `(0, 0)` once.
    pub fn process_with_progress<F: FnMut(usize, usize)>(
        &self,
        input: &AudioBuffer,
        mut progress: F,
    ) -> Result<AudioBuffer> {
        input.validate()?;
        if input.num_channels() != 2 {
            bail!("upmix expects a stereo input, got {} channels", input.num_channels());
        }
        // 单个 NaN/Inf 样本会污染整段 STFT / 增益统计：清理成 0（并保证后续都是有限数）。
        let clean = if input.data.iter().any(|ch| ch.iter().any(|v| !v.is_finite())) {
            let mut b = input.clone();
            for ch in &mut b.data {
                for v in ch.iter_mut() {
                    if !v.is_finite() {
                        *v = 0.0;
                    }
                }
            }
            Some(b)
        } else {
            None
        };
        let input = clean.as_ref().unwrap_or(input);
        let sr = input.sample_rate;
        if sr < 4000 || sr > 768_000 {
            bail!("unsupported sample rate {sr} Hz (need 4000..768000)");
        }
        if !self.cfg.win_size.is_power_of_two() || !(64..=65536).contains(&self.cfg.win_size) {
            bail!(
                "UpmixConfig.win_size 必须是 2 的幂且在 64..=65536 之间（当前 {}）",
                self.cfg.win_size
            );
        }
        for (name, v) in [
            ("surround_delay_ms", self.cfg.surround_delay_ms),
            ("surround_gain_db", self.cfg.surround_gain_db),
            ("lfe_gain_db", self.cfg.lfe_gain_db),
            ("lfe_low_hz", self.cfg.lfe_low_hz),
            ("lfe_high_hz", self.cfg.lfe_high_hz),
            ("surround_low_hz", self.cfg.surround_low_hz),
            ("surround_high_hz", self.cfg.surround_high_hz),
            ("fx", self.cfg.fx),
            ("fy", self.cfg.fy),
            ("vocal_boost_db", self.cfg.vocal_boost_db),
            ("vocal_low_hz", self.cfg.vocal_low_hz),
            ("vocal_high_hz", self.cfg.vocal_high_hz),
        ] {
            if !v.is_finite() {
                bail!("UpmixConfig.{name} 不是有限数（{v}）");
            }
        }
        if !(0.0..=200.0).contains(&self.cfg.surround_delay_ms) {
            bail!(
                "UpmixConfig.surround_delay_ms 需在 0..=200（当前 {}）",
                self.cfg.surround_delay_ms
            );
        }
        if self.cfg.lfe_high_hz <= self.cfg.lfe_low_hz
            || self.cfg.lfe_high_hz >= sr as f64 * 0.5
        {
            bail!(
                "UpmixConfig.lfe_low_hz/lfe_high_hz 非法（{}..{} Hz，采样率 {sr}）",
                self.cfg.lfe_low_hz,
                self.cfg.lfe_high_hz
            );
        }
        let orig_n = input.num_frames();
        let win = self.cfg.win_size;
        let hop = win / 2;
        let bins = win / 2 + 1;

        // Per-bin constant tables.
        let boost = 10f64.powf(self.cfg.vocal_boost_db / 20.0);
        let consts: Vec<BinConsts> = (0..bins)
            .map(|k| {
                let f = k as f64 * sr as f64 / win as f64;
                BinConsts {
                    lfe_win: cosine_band(f, self.cfg.lfe_low_hz, self.cfg.lfe_high_hz, 0.5),
                    surr_win: cosine_band(
                        f,
                        self.cfg.surround_low_hz,
                        self.cfg.surround_high_hz,
                        1.0,
                    ),
                    vocal_w: 1.0
                        + (boost - 1.0)
                            * cosine_band(f, self.cfg.vocal_low_hz, self.cfg.vocal_high_hz, 1.0),
                    fx: self.cfg.fx,
                    fy: self.cfg.fy,
                }
            })
            .collect();

        // STFT 边界补齐：Hann 分析+合成窗、hop=win/2 时，若第 0 帧从样本 0 开始，
        // 开头 hop 个样本只被一帧覆盖（w² 从 0 爬升）→ 约 hop/sr 秒淡入，结尾同理。
        // 前后各补一段零再处理，裁回后重叠-相加处处是常数增益。
        let pad_front = hop;
        let pad_back = win;
        let n = orig_n + pad_front + pad_back;
        let mut padded = AudioBuffer {
            sample_rate: sr,
            bits_per_sample: input.bits_per_sample,
            data: vec![vec![0.0f64; n], vec![0.0f64; n]],
        };
        for ch in 0..2 {
            padded.data[ch][pad_front..pad_front + orig_n].copy_from_slice(&input.data[ch]);
        }
        let input_p = &padded;

        // Interleaved output scratch: `out_il[s * N_OUT + ch]`. Each block owns a
        // contiguous sample range, so blocks can fill it in parallel (no locks).
        let mut out_il: Vec<f64> = vec![0.0f64; n * N_OUT];

        let threads = std::thread::available_parallelism()
            .map(|x| x.get())
            .unwrap_or(1)
            .clamp(1, 8);
        let batches = 24usize;
        let batch_samples = ((n + batches - 1) / batches).max(1);
        let total_frames = if n == 0 { 0 } else { (n + hop - 1) / hop };
        if orig_n == 0 {
            progress(0, 0);
        }

        for bi in 0..batches {
            let bs = bi * batch_samples;
            let be = ((bi + 1) * batch_samples).min(n);
            if bs >= be {
                break;
            }
            let per = ((be - bs) + threads - 1) / threads;
            out_il[bs * N_OUT..be * N_OUT]
                .par_chunks_mut(per * N_OUT)
                .enumerate()
                .for_each(|(k, chunk)| {
                    let s0 = bs + k * per;
                    let s1 = s0 + chunk.len() / N_OUT;
                    process_range(input_p, &consts, win, hop, bins, n, s0, s1, chunk);
                });
            // 契约：批次回调，不是每帧。未到最后一个批次前不把 done 报到 total，
            // 否则短输入（n<=hop，total=1）刚开始就显示 100%。
            let mut done = (be + hop - 1) / hop;
            if be < n {
                done = done.min(total_frames.saturating_sub(1));
            }
            progress(done, total_frames);
        }

        // De-interleave into planar channels for post-processing.
        let mut data: Vec<Vec<f64>> = (0..N_OUT).map(|_| vec![0.0f64; orig_n]).collect();
        for s in 0..orig_n {
            let ps = s + pad_front;
            for ch in 0..N_OUT {
                data[ch][s] = out_il[ps * N_OUT + ch];
            }
        }
        // 去交织完成后立刻释放交错缓冲：旧实现让 out_il 和 planar data 一起
        // 活到函数结束，48k/1h 场景白白多占 8GB+（长音频直接 OOM）。
        drop(out_il);

        let mut result = AudioBuffer {
            sample_rate: sr,
            bits_per_sample: input.bits_per_sample,
            data,
        };

        self.post_process(&mut result, input);
        // 最后的防线：参数/输入都校验过，正常不会出现非有限样本；一旦出现
        // 不能让它静默量化成 0（听起来是随机静音块），在这里明确报错。
        for (ch, d) in result.data.iter().enumerate() {
            if d.iter().any(|v| !v.is_finite()) {
                bail!("upmix 输出第 {ch} 声道出现非有限样本（参数越界或内部错误）");
            }
        }
        Ok(result)
    }

    /// Time-domain finishing: surround delay + gain, decorrelation, LFE trim,
    /// headroom management.
    fn post_process(&self, buf: &mut AudioBuffer, input: &AudioBuffer) {
        let sr = buf.sample_rate as f64;
        // 去相关频率的统一缩放因子：左右两条链必须用同一个比例，才能保留
        // 两链之间的频率差（旧实现逐级各自 clamp，sr<=16k 时两侧最高级都堆到
        // 0.45·sr 上重合，去相关设计被削弱）。9127 Hz 是右链最高级。
        let ap_scale = if sr.is_finite() && sr > 0.0 {
            (0.45 * sr / 9127.0).min(1.0)
        } else {
            1.0
        };

        // LFE trim.
        let lg = 10f64.powf(self.cfg.lfe_gain_db / 20.0);
        if (lg - 1.0).abs() > f64::EPSILON {
            for v in buf.data[CH_LFE].iter_mut() {
                *v *= lg;
            }
        }

        // Down-mix compatibility: scale so an ITU-R BS.775 fold-down keeps the
        // original stereo level (least-squares unity gain).
        //
        // 估计必须放在 Haas 延迟/全通/环绕增益之前：BS.775 下混用的是时间对齐的
        // FL/FR/FC/环绕；旧实现先延迟+全通+增益再与未延迟的 input 做最小二乘，
        // surround 项参考错位 12ms（全通还改了相位）。这里用未处理的环绕估计，
        // 得到的标量 g 与后面的线性处理可交换，随后统一缩放。
        if self.cfg.downmix_compat {
            let k = std::f64::consts::FRAC_1_SQRT_2; // -3 dB
            let n = buf.num_frames();
            let mut num = 0.0f64;
            let mut den = 0.0f64;
            for i in 0..n {
                let dml =
                    buf.data[CH_FL][i] + k * buf.data[CH_FC][i] + k * buf.data[CH_BL][i];
                let dmr =
                    buf.data[CH_FR][i] + k * buf.data[CH_FC][i] + k * buf.data[CH_BR][i];
                num += dml * input.data[0][i] + dmr * input.data[1][i];
                den += dml * dml + dmr * dmr;
            }
            // num<=0（静音/完全反相）时没有有效增益可估，保持 1.0。
            if den > 1e-18 && num > 0.0 {
                // 限幅收窄：旧上限 +12dB 在极端反相场景会把整轨放大到削波。
                let g = (num / den).clamp(0.2, 2.0);
                buf.apply_gain(g);
            }
        }

        // Surround Haas delay.
        let d = (self.cfg.surround_delay_ms / 1000.0 * sr).round() as usize;
        if d > 0 {
            DelayLine::delay_channel(&mut buf.data[CH_BL], d);
            DelayLine::delay_channel(&mut buf.data[CH_BR], d);
        }

        // Surround decorrelation (different all-pass sets per side).
        if self.cfg.decorrelate {
            let lf = [
                257.0 * ap_scale,
                1153.0 * ap_scale,
                3307.0 * ap_scale,
                7717.0 * ap_scale,
            ];
            let rf = [
                331.0 * ap_scale,
                1427.0 * ap_scale,
                4129.0 * ap_scale,
                9127.0 * ap_scale,
            ];
            let mut lchain = AllpassChain::new(sr, &lf);
            let mut rchain = AllpassChain::new(sr, &rf);
            lchain.process_block(&mut buf.data[CH_BL]);
            rchain.process_block(&mut buf.data[CH_BR]);
        }

        // Surround level trim.
        let sg = 10f64.powf(self.cfg.surround_gain_db / 20.0);
        if (sg - 1.0).abs() > f64::EPSILON {
            for v in buf.data[CH_BL].iter_mut() {
                *v *= sg;
            }
            for v in buf.data[CH_BR].iter_mut() {
                *v *= sg;
            }
        }

        match self.cfg.normalize {
            NormalizeMode::None => {
                // "不处理电平" 在整数 PCM 上做不到无损：超幅样本会被饱和削波。
                // 别静默：报出削波样本数，让用户知道该换 peak/limiter。
                let clipped = buf
                    .data
                    .iter()
                    .map(|ch| ch.iter().filter(|v| v.abs() > 1.0).count())
                    .sum::<usize>();
                if clipped > 0 {
                    eprintln!(
                        "warning: normalize=none: {clipped} 个样本超过满幅，写整数 PCM 时会被削波（改用 --normalize peak/limiter）"
                    );
                }
            }
            NormalizeMode::Peak => {
                // 峰值判定排除 LFE：LFE 增益是独立调节的（BS.775 下混也不含 LFE），
                // 它把峰值顶高时不能拖着另外 5 个声道一起衰减（旧实现含 LFE，
                // 调高 LFE 增益会把整体响度/下混兼容性一起压掉）。
                let mut peak = 0.0f64;
                for (ch, ch_data) in buf.data.iter().enumerate() {
                    if ch == CH_LFE {
                        continue;
                    }
                    for v in ch_data {
                        peak = peak.max(v.abs());
                    }
                }
                if peak > 1.0 {
                    let g = 1.0 / peak;
                    for (ch, ch_data) in buf.data.iter_mut().enumerate() {
                        if ch == CH_LFE {
                            continue;
                        }
                        for v in ch_data.iter_mut() {
                            *v *= g;
                        }
                    }
                }
                // LFE 自身单独限幅（不反过来影响前面的 5 个声道）。
                let lfe_peak = buf.data[CH_LFE]
                    .iter()
                    .fold(0.0f64, |m, &v| m.max(v.abs()));
                if lfe_peak > 1.0 {
                    let g = 1.0 / lfe_peak;
                    for v in buf.data[CH_LFE].iter_mut() {
                        *v *= g;
                    }
                }
            }
            NormalizeMode::Limiter => {
                const THRESH: f64 = 0.95;
                for ch in &mut buf.data {
                    for v in ch.iter_mut() {
                        let a = v.abs();
                        if a > THRESH {
                            let over = (a - THRESH) / (1.0 - THRESH);
                            let limited = THRESH + (1.0 - THRESH) * over.tanh();
                            *v = v.signum() * limited;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bin(l: (f64, f64), r: (f64, f64)) -> (Complex<f64>, Complex<f64>) {
        (Complex::new(l.0, l.1), Complex::new(r.0, r.1))
    }

    fn consts() -> BinConsts {
        BinConsts {
            lfe_win: 0.0,
            surr_win: 1.0,
            vocal_w: 1.0,
            fx: 0.5,
            fy: 0.5,
        }
    }

    #[test]
    fn stereo_position_front_center() {
        let (x, y) = stereo_position(0.0, 0.0);
        assert!(x.abs() < 1e-9);
        assert!((y - 1.0).abs() < 1e-9, "y={y}");
    }

    #[test]
    fn stereo_position_back_for_antiphase() {
        let (_, y) = stereo_position(0.0, PI);
        assert!(y < -0.5, "decorrelated should map to back, y={y}");
    }

    #[test]
    fn stereo_position_positive_x_is_left() {
        // 约定：x=+1 是左（L 更强），x=-1 是右（R 更强）。旧注释/测试名写反了；
        // 同时断言声道归属，避免后人按错注释“修正”符号把左右颠倒。
        let (x, _) = stereo_position(1.0, 0.0);
        assert!((x - 1.0).abs() < 1e-9, "+1 应对应左声道占优");
        let (xr, _) = stereo_position(-1.0, 0.0);
        assert!((xr + 1.0).abs() < 1e-9, "-1 应对应右声道占优");

        let l = Complex::new(0.5, 0.0);
        let zero = Complex::new(0.0, 0.0);
        let left_only = decompose_bin(l, zero, &consts());
        assert!(left_only[CH_FL].norm() > left_only[CH_FR].norm());
        let right_only = decompose_bin(zero, l, &consts());
        assert!(right_only[CH_FR].norm() > right_only[CH_FL].norm());
    }

    #[test]
    fn correlated_mid_goes_to_center_not_surround() {
        // identical channels -> fully correlated, centred
        let (l, r) = bin((0.5, 0.5), (0.5, 0.5));
        let o = decompose_bin(l, r, &consts());
        // center should carry energy
        assert!(o[CH_FC].norm() > 1e-6);
        // surrounds should be ~zero
        assert!(o[CH_BL].norm() < 1e-6);
        assert!(o[CH_BR].norm() < 1e-6);
        // front L/R equal
        assert!((o[CH_FL].norm() - o[CH_FR].norm()).abs() < 1e-9);
    }

    #[test]
    fn antiphase_side_goes_to_surround() {
        // L = -R -> fully decorrelated
        let (l, r) = bin((0.0, 0.7), (0.0, -0.7));
        let o = decompose_bin(l, r, &consts());
        assert!(o[CH_BL].norm() > 1e-6, "left surround should get antiphase content");
        assert!(o[CH_BR].norm() > 1e-6);
        // surround must dominate over center and fronts for decorrelated content
        assert!(o[CH_FC].norm() < o[CH_BL].norm());
        assert!(o[CH_FL].norm() < o[CH_BL].norm());
    }

    #[test]
    fn lfe_window_keeps_only_bass() {
        let mut c = consts();
        // simulate a bin where LFE window is open
        c.lfe_win = 1.0;
        let (l, r) = bin((0.5, 0.0), (0.5, 0.0));
        let o = decompose_bin(l, r, &c);
        assert!(o[CH_LFE].norm() > 1e-6);
    }

    #[test]
    fn cosine_band_shape() {
        assert_eq!(cosine_band(50.0, 20.0, 120.0, 0.5), 1.0);
        assert_eq!(cosine_band(10.0, 20.0, 120.0, 0.5), 0.0);
        assert_eq!(cosine_band(200.0, 20.0, 120.0, 0.5), 0.0);
        let mid = cosine_band(15.0, 20.0, 120.0, 0.5);
        assert!(mid > 0.0 && mid < 1.0);
    }

    #[test]
    fn full_pipeline_produces_six_channels_and_no_nan() {
        let sr = 48000;
        let n = 24000;
        let sig: Vec<f64> = (0..n)
            .map(|i| (2.0 * PI * 1000.0 * i as f64 / sr as f64).sin() * 0.5)
            .collect();
        let input = AudioBuffer {
            sample_rate: sr,
            bits_per_sample: 16,
            data: vec![sig.clone(), sig],
        };
        let out = Upmixer::new(UpmixConfig::default()).process(&input).unwrap();
        assert_eq!(out.num_channels(), 6);
        assert_eq!(out.num_frames(), n);
        for ch in &out.data {
            assert!(ch.iter().all(|v| v.is_finite()), "non-finite sample");
        }
    }

    #[test]
    fn peak_normalization_excludes_lfe() {
        // LFE 峰值（2.0）只应压 LFE 自己（→1.0），不能把 FL/FR 一起衰减。
        let input = AudioBuffer {
            sample_rate: 48000,
            bits_per_sample: 16,
            data: vec![vec![0.0; 64], vec![0.0; 64]],
        };
        let mut buf = AudioBuffer {
            sample_rate: 48000,
            bits_per_sample: 16,
            data: vec![
                vec![0.5; 64],
                vec![0.5; 64],
                vec![0.2; 64],
                vec![2.0; 64],
                vec![0.1; 64],
                vec![0.1; 64],
            ],
        };
        let up = Upmixer::new(UpmixConfig {
            normalize: NormalizeMode::Peak,
            downmix_compat: false,
            decorrelate: false,
            lfe_gain_db: 0.0,
            surround_gain_db: 0.0,
            surround_delay_ms: 0.0,
            ..Default::default()
        });
        up.post_process(&mut buf, &input);
        assert!(
            (buf.data[CH_FL][0] - 0.5).abs() < 1e-9,
            "LFE 峰值不应衰减前置声道：FL={}",
            buf.data[CH_FL][0]
        );
        assert!(
            (buf.data[CH_LFE][0] - 1.0).abs() < 1e-9,
            "LFE 应单独限幅到 1.0：LFE={}",
            buf.data[CH_LFE][0]
        );
    }

    /// 回归测试：快速模式的默认 LFE 不能弱到听不见。
    ///
    /// 用户反馈"低音没声音"时默认是 -6dB/120Hz：LFE 相对主声道约 -9dB，
    /// 而普通音乐的低音感很大一部分在 80-250Hz，120Hz 截止把它挡在门外。
    /// 这个测试盯着"不能比 -6dB/120Hz 更弱"这条底线。
    #[test]
    fn default_lfe_is_stronger_than_the_weak_legacy_setting() {
        let sr = 48000;
        let n = 48000;
        // 60Hz 底鼓，左右相同。
        let sig: Vec<f64> = (0..n)
            .map(|i| (2.0 * PI * 60.0 * i as f64 / sr as f64).sin() * 0.3)
            .collect();
        let input = AudioBuffer {
            sample_rate: sr,
            bits_per_sample: 16,
            data: vec![sig.clone(), sig],
        };
        let rms = |buf: &AudioBuffer, ch: usize| -> f64 {
            (buf.data[ch].iter().map(|x| x * x).sum::<f64>() / n as f64).sqrt()
        };

        let now = Upmixer::new(UpmixConfig::default())
            .process(&input)
            .unwrap();
        let weak = Upmixer::new(UpmixConfig {
            lfe_gain_db: -6.0,
            lfe_high_hz: 120.0,
            ..Default::default()
        })
        .process(&input)
        .unwrap();

        let now_ratio = rms(&now, CH_LFE) / rms(&now, CH_FL);
        let weak_ratio = rms(&weak, CH_LFE) / rms(&weak, CH_FL);
        assert!(
            now_ratio > weak_ratio * 1.15,
            "默认 LFE 只比旧的 -6dB/120Hz 强 {:.0}%（{:.3} vs {:.3}），等于没改",
            (now_ratio / weak_ratio - 1.0) * 100.0,
            now_ratio,
            weak_ratio
        );
        // 主声道不能被牺牲掉来换低音（120-200Hz 那点摊薄必须在 1dB 内）。
        let front_now = rms(&now, CH_FL);
        let front_weak = rms(&weak, CH_FL);
        assert!(
            (20.0 * (front_now / front_weak).log10()).abs() < 1.0,
            "主声道电平被动了 {:.2} dB，超出可接受范围",
            20.0 * (front_now / front_weak).log10()
        );
    }
}
