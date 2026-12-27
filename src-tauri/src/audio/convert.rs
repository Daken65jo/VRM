use std::f64::consts::PI;
use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVEFORMATEXTENSIBLE};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

// KSDATAFORMAT_SUBTYPE_PCM: 00000001-0000-0010-8000-00aa00389b71
const SUBTYPE_PCM: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: 00000003-0000-0010-8000-00aa00389b71
const SUBTYPE_IEEE_FLOAT: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

pub const TARGET_RATE: u32 = 48_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    Float32,
    Pcm16,
    Pcm24Packed,
    Pcm24In32,
    Pcm32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaveInfo {
    pub format: SampleFormat,
    pub channels: usize,
    pub sample_rate: u32,
    pub block_align: usize,
}

impl WaveInfo {
    pub unsafe fn from_raw(ptr: *const WAVEFORMATEX) -> Result<Self, String> {
        if ptr.is_null() {
            return Err("null WAVEFORMATEX".into());
        }
        let wf = std::ptr::read_unaligned(ptr);
        let channels = usize::from(wf.nChannels);
        let sample_rate = wf.nSamplesPerSec;
        let bits = wf.wBitsPerSample;
        let block_align = usize::from(wf.nBlockAlign);
        if channels == 0 || sample_rate == 0 || block_align == 0 {
            return Err("invalid WAVEFORMATEX dimensions".into());
        }
        let (is_float, valid_bits) = match wf.wFormatTag {
            WAVE_FORMAT_IEEE_FLOAT => (true, bits),
            WAVE_FORMAT_PCM => (false, bits),
            WAVE_FORMAT_EXTENSIBLE => {
                if usize::from(wf.cbSize) < 22 {
                    return Err("truncated WAVEFORMATEXTENSIBLE".into());
                }
                let ext = std::ptr::read_unaligned(ptr.cast::<WAVEFORMATEXTENSIBLE>());
                let sub = ext.SubFormat;
                let valid = ext.Samples.wValidBitsPerSample;
                if sub == SUBTYPE_IEEE_FLOAT {
                    (true, if valid > 0 { valid } else { bits })
                } else if sub == SUBTYPE_PCM {
                    (false, if valid > 0 { valid } else { bits })
                } else {
                    return Err("unsupported WAVEFORMATEXTENSIBLE subtype".into());
                }
            }
            tag => return Err(format!("unsupported wave format tag {tag}")),
        };
        let format = if is_float && bits == 32 {
            SampleFormat::Float32
        } else if !is_float && bits == 16 {
            SampleFormat::Pcm16
        } else if !is_float && bits == 24 {
            SampleFormat::Pcm24Packed
        } else if !is_float && bits == 32 && valid_bits == 24 {
            SampleFormat::Pcm24In32
        } else if !is_float && bits == 32 {
            SampleFormat::Pcm32
        } else {
            return Err(format!("unsupported sample depth {bits} (valid {valid_bits})"));
        };
        Ok(Self {
            format,
            channels,
            sample_rate,
            block_align,
        })
    }

    pub fn bytes_per_sample(self) -> usize {
        match self.format {
            SampleFormat::Pcm16 => 2,
            SampleFormat::Pcm24Packed => 3,
            SampleFormat::Float32 | SampleFormat::Pcm24In32 | SampleFormat::Pcm32 => 4,
        }
    }
}

#[inline]
fn decode_sample(bytes: &[u8], fmt: SampleFormat) -> f32 {
    match fmt {
        SampleFormat::Float32 => {
            let v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if v.is_finite() { v } else { 0.0 }
        }
        SampleFormat::Pcm16 => {
            let v = i16::from_le_bytes([bytes[0], bytes[1]]);
            f32::from(v) / 32768.0
        }
        SampleFormat::Pcm24Packed => {
            // Sign-extend 24-bit signed little-endian into i32.
            let raw = (i32::from(bytes[0]) << 8)
                | (i32::from(bytes[1]) << 16)
                | (i32::from(bytes[2]) << 24);
            (raw >> 8) as f32 / 8_388_608.0
        }
        SampleFormat::Pcm24In32 => {
            // Valid 24 bits are left-aligned in the 32-bit container per WASAPI spec.
            let raw = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            (raw >> 8) as f32 / 8_388_608.0
        }
        SampleFormat::Pcm32 => {
            let raw = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            (raw as f64 / 2_147_483_648.0) as f32
        }
    }
}

/// Smooth soft-knee limiter: linear up to 0.75, soft tanh knee asymptotically capped at [-0.98, 0.98].
#[inline]
pub fn soft_limit(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    const KNEE: f32 = 0.75;
    const CEIL: f32 = 0.98;
    let ax = x.abs();
    if ax <= KNEE {
        x
    } else {
        let excess = (ax - KNEE) / (CEIL - KNEE);
        let limited = KNEE + (CEIL - KNEE) * excess.tanh();
        limited.min(CEIL).copysign(x)
    }
}

pub fn apply_gain_and_quantize(samples: &[[f32; 2]], gain: u16, meter: bool) -> (Vec<[i16; 2]>, u16) {
    let scale = f32::from(gain.min(200)) / 100.0;
    let mut peak = 0u16;
    let out = samples
        .iter()
        .map(|&[l, r]| {
            let l_lim = soft_limit(l * scale);
            let r_lim = soft_limit(r * scale);
            let li = (l_lim * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            let ri = (r_lim * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            if meter {
                peak = peak.max(li.unsigned_abs()).max(ri.unsigned_abs());
            }
            [li, ri]
        })
        .collect();
    (out, peak)
}

/// Streaming Blackman-windowed sinc resampler to TARGET_RATE (48 kHz).
/// Includes anti-aliasing low-pass cutoff when downsampling (e.g. 96k/192k -> 48k).
pub struct SincResampler {
    in_rate: u32,
    out_rate: u32,
    buf: Vec<[f32; 2]>,
    pos: f64,
}

const HALF_TAPS: usize = 8;

impl SincResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let mut s = Self {
            in_rate,
            out_rate,
            buf: Vec::new(),
            pos: HALF_TAPS as f64,
        };
        if in_rate != out_rate {
            s.buf.resize(HALF_TAPS, [0.0, 0.0]);
        }
        s
    }

    pub fn process(&mut self, input: &[[f32; 2]]) -> Vec<[f32; 2]> {
        if input.is_empty() {
            return Vec::new();
        }
        if self.in_rate == self.out_rate {
            return input.to_vec();
        }
        self.buf.extend_from_slice(input);
        let step = f64::from(self.in_rate) / f64::from(self.out_rate);
        // Anti-aliasing cutoff for downsampling; unity for upsampling.
        let cutoff = (f64::from(self.out_rate) / f64::from(self.in_rate)).min(1.0) * 0.96;
        let max_pos = self.buf.len().saturating_sub(HALF_TAPS) as f64;
        let est = ((max_pos - self.pos).max(0.0) / step).ceil() as usize + 1;
        let mut out = Vec::with_capacity(est);

        while self.pos < max_pos {
            let center = self.pos.floor() as isize;
            let mut sum_l = 0.0f64;
            let mut sum_r = 0.0f64;
            let mut w_sum = 0.0f64;

            let start = center - (HALF_TAPS as isize) + 1;
            let end = center + (HALF_TAPS as isize);
            for idx in start..=end {
                let d = idx as f64 - self.pos;
                if d.abs() >= HALF_TAPS as f64 {
                    continue;
                }
                let x = d * cutoff;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    let px = PI * x;
                    px.sin() / px
                };
                // Blackman window over [-HALF_TAPS, HALF_TAPS]
                let norm = (d + HALF_TAPS as f64) / (2.0 * HALF_TAPS as f64);
                let win = 0.42 - 0.5 * (2.0 * PI * norm).cos() + 0.08 * (4.0 * PI * norm).cos();
                let w = sinc * win;
                let s = self.buf[idx as usize];
                sum_l += f64::from(s[0]) * w;
                sum_r += f64::from(s[1]) * w;
                w_sum += w;
            }
            let inv = if w_sum.abs() > 1e-9 { 1.0 / w_sum } else { 0.0 };
            out.push([(sum_l * inv) as f32, (sum_r * inv) as f32]);
            self.pos += step;
        }

        let consumed = (self.pos.floor() as usize).saturating_sub(HALF_TAPS);
        if consumed > 0 && consumed < self.buf.len() {
            self.buf.drain(0..consumed);
            self.pos -= consumed as f64;
        }
        out
    }
}

pub struct AudioConverter {
    pub info: WaveInfo,
    resampler: SincResampler,
    is_mic: bool,
    ch1_active: bool,
    scratch: Vec<[f32; 2]>,
}

impl AudioConverter {
    pub fn new(info: WaveInfo, is_mic: bool) -> Self {
        Self {
            info,
            resampler: SincResampler::new(info.sample_rate, TARGET_RATE),
            is_mic,
            ch1_active: false,
            scratch: Vec::new(),
        }
    }

    /// Decode raw WASAPI buffer into 48 kHz Stereo f32 frames.
    /// When `silent == true`, emits exact 0.0f32 zeros without reading `bytes`.
    /// Never resets the resampler on `DATA_DISCONTINUITY` (VoiceMeeter/USB drivers raise it routinely).
    pub fn convert(
        &mut self,
        bytes: &[u8],
        frames: usize,
        silent: bool,
        _discontinuity: bool,
    ) -> Vec<[f32; 2]> {
        if frames == 0 {
            return Vec::new();
        }
        self.scratch.clear();
        self.scratch.reserve(frames);
        if silent {
            self.scratch.resize(frames, [0.0, 0.0]);
            return self.resampler.process(&self.scratch);
        }
        let stride = self.info.block_align;
        let bps = self.info.bytes_per_sample();
        let ch = self.info.channels;
        let max_frames = (bytes.len() / stride).min(frames);

        if ch == 1 {
            for f in 0..max_frames {
                let off = f * stride;
                let s = decode_sample(&bytes[off..off + bps], self.info.format);
                self.scratch.push([s, s]);
            }
        } else {
            // Check whether channel 1 carries signal on mic devices (for mono XLR interfaces).
            if self.is_mic && !self.ch1_active {
                for f in 0..max_frames {
                    let off = f * stride + bps;
                    if decode_sample(&bytes[off..off + bps], self.info.format).abs() > 1e-4 {
                        self.ch1_active = true;
                        break;
                    }
                }
            }
            let duplicate_ch0 = self.is_mic && !self.ch1_active;
            for f in 0..max_frames {
                let off = f * stride;
                let s0 = decode_sample(&bytes[off..off + bps], self.info.format);
                let s1 = if duplicate_ch0 {
                    s0
                } else {
                    decode_sample(&bytes[off + bps..off + bps * 2], self.info.format)
                };
                self.scratch.push([s0, s1]);
            }
        }
        self.resampler.process(&self.scratch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_16khz_mono_pcm16_to_48khz_stereo() {
        let info = WaveInfo {
            format: SampleFormat::Pcm16,
            channels: 1,
            sample_rate: 16_000,
            block_align: 2,
        };
        let mut conv = AudioConverter::new(info, true);
        let frames = 1600; // 100 ms at 16 kHz
        let mut raw = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f64 / 16_000.0;
            let s = ((2.0 * PI * 440.0 * t).sin() * 16000.0) as i16;
            raw.extend_from_slice(&s.to_le_bytes());
        }
        let out = conv.convert(&raw, frames, false, false);
        // ~4800 output stereo frames (minus initial half-tap lookahead)
        assert!((4750..=4820).contains(&out.len()), "len={}", out.len());
        assert!(out.iter().all(|&[l, r]| (l - r).abs() < 1e-6 && l.is_finite()));
        let peak = out.iter().map(|s| s[0].abs()).fold(0.0f32, f32::max);
        assert!(peak > 0.4 && peak < 0.6, "peak={peak}");
    }

    #[test]
    fn studio_44100hz_24bit_stereo_to_48khz_stereo() {
        let info = WaveInfo {
            format: SampleFormat::Pcm24Packed,
            channels: 2,
            sample_rate: 44_100,
            block_align: 6,
        };
        let mut conv = AudioConverter::new(info, true);
        let frames = 4410; // 100 ms at 44.1 kHz
        let mut raw = Vec::with_capacity(frames * 6);
        for i in 0..frames {
            let t = i as f64 / 44_100.0;
            let l = ((2.0 * PI * 440.0 * t).sin() * 4_000_000.0) as i32;
            let r = ((2.0 * PI * 880.0 * t).sin() * 2_000_000.0) as i32;
            for v in [l, r] {
                let b = v.to_le_bytes();
                raw.extend_from_slice(&b[0..3]);
            }
        }
        let out = conv.convert(&raw, frames, false, false);
        assert!((4750..=4820).contains(&out.len()), "len={}", out.len());
        let peak_l = out.iter().map(|s| s[0].abs()).fold(0.0f32, f32::max);
        let peak_r = out.iter().map(|s| s[1].abs()).fold(0.0f32, f32::max);
        assert!(peak_l > 0.42 && peak_l < 0.55, "peak_l={peak_l}");
        assert!(peak_r > 0.20 && peak_r < 0.30, "peak_r={peak_r}");
    }

    #[test]
    fn voicemeeter_96khz_8ch_float32_and_mono_xlr_fallback() {
        // 8-channel 96 kHz Float32 with audio ONLY on channel 0 (mono XLR on multi-ch interface)
        let info = WaveInfo {
            format: SampleFormat::Float32,
            channels: 8,
            sample_rate: 96_000,
            block_align: 32,
        };
        let mut conv = AudioConverter::new(info, true);
        let frames = 9600; // 100 ms at 96 kHz -> ~4800 frames at 48 kHz
        let mut raw = Vec::with_capacity(frames * 32);
        for i in 0..frames {
            let t = i as f64 / 96_000.0;
            let s0 = (2.0 * PI * 1000.0 * t).sin() as f32 * 0.5;
            raw.extend_from_slice(&s0.to_le_bytes());
            // ch1 silent, ch2..7 garbage/other channels
            raw.extend_from_slice(&0.0f32.to_le_bytes());
            for ch in 2..8 {
                let noise = (ch as f32) * 0.1;
                raw.extend_from_slice(&noise.to_le_bytes());
            }
        }
        let out = conv.convert(&raw, frames, false, false);
        assert!((4780..=4810).contains(&out.len()), "len={}", out.len());
        // Mono-XLR fallback duplicates ch0 cleanly to L & R and ignores ch2..7
        assert!(out.iter().all(|&[l, r]| (l - r).abs() < 1e-6));
        let peak = out.iter().map(|s| s[0].abs()).fold(0.0f32, f32::max);
        assert!(peak > 0.45 && peak < 0.55, "peak={peak}");
    }

    #[test]
    fn pcm24_in_32_and_silent_flag_zero_fill() {
        let info = WaveInfo {
            format: SampleFormat::Pcm24In32,
            channels: 2,
            sample_rate: 48_000,
            block_align: 8,
        };
        let mut conv = AudioConverter::new(info, false);
        // Pass uninitialized/garbage bytes with silent = true -> MUST emit exact zeros
        let garbage = vec![0xFFu8; 480 * 8];
        let zeros = conv.convert(&garbage, 480, true, false);
        assert_eq!(zeros.len(), 480);
        assert!(zeros.iter().all(|&[l, r]| l == 0.0 && r == 0.0));

        // Now test valid 24-bit left-aligned in 32-bit container (0.5 amplitude = 0x40000000)
        let mut raw = Vec::with_capacity(8);
        raw.extend_from_slice(&0x4000_0000i32.to_le_bytes());
        raw.extend_from_slice(&(-0x4000_0000i32).to_le_bytes());
        let out = conv.convert(&raw, 1, false, false);
        assert!((out[0][0] - 0.5).abs() < 1e-4);
        assert!((out[0][1] + 0.5).abs() < 1e-4);
    }

    #[test]
    fn soft_limiter_prevents_hard_clipping() {
        // Linear below knee (0.75)
        assert!((soft_limit(0.5) - 0.5).abs() < 1e-6);
        assert!((soft_limit(-0.7) + 0.7).abs() < 1e-6);
        // Smooth saturation below 0.98 even at extreme 200% shouting (x = 2.0, 5.0)
        let hi = soft_limit(2.0);
        let vhi = soft_limit(5.0);
        assert!(hi > 0.95 && hi <= 0.98, "hi={hi}");
        assert!(vhi > hi && vhi <= 0.98, "vhi={vhi}");
        assert!((soft_limit(-2.0) + hi).abs() < 1e-6);
        assert_eq!(soft_limit(f32::NAN), 0.0);

        // Quantized output never hits raw +/-32768 hard-clip static
        let (pcm, peak) = apply_gain_and_quantize(&[[1.0, -1.0]], 200, true);
        assert!(pcm[0][0] > 31_000 && pcm[0][0] <= 32_113);
        assert!(pcm[0][1] < -31_000 && pcm[0][1] >= -32_113);
        assert!(peak <= 32_113);
    }
}
