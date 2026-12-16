//! Pure-Rust Opus codec and packet helpers backed by [`opus_rs`].

use std::fmt;

/// Opus encoder bitrate configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bitrate {
    /// Target an explicit bitrate in bits per second.
    Bits(i32),
    /// Use the encoder's automatic target bitrate (99 kbps VBR).
    Auto,
    /// Use the maximum Opus bitrate (510 kbps).
    Max,
}

/// Channel layout for Opus encoding and decoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channels {
    /// Single-channel audio.
    Mono = 1,
    /// Two-channel interleaved stereo audio.
    Stereo = 2,
}

impl Channels {
    #[must_use]
    pub(crate) const fn as_usize(self) -> usize {
        self as usize
    }
}

/// Opus encoder application tuning mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Application {
    /// Voice-over-IP tuning.
    Voip,
    /// General music and mixed audio tuning.
    Audio,
    /// Restricted low-delay mode.
    LowDelay,
}

impl Application {
    const fn to_opus_rs(self) -> opus_rs::Application {
        match self {
            Self::Voip => opus_rs::Application::Voip,
            Self::Audio => opus_rs::Application::Audio,
            Self::LowDelay => opus_rs::Application::RestrictedLowDelay,
        }
    }
}

/// Categorized Opus codec error codes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    /// Provided input or output buffer was smaller than required.
    BufferTooSmall,
    /// Packet header or payload failed RFC 6716 validation.
    InvalidPacket,
    /// Codec parameter was out of range.
    BadArg,
    /// Unexpected codec state or internal failure.
    Internal,
}

/// Error returned by pure-Rust Opus codec operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Error {
    code: ErrorCode,
    message: &'static str,
}

impl Error {
    const fn new(code: ErrorCode, message: &'static str) -> Self {
        Self { code, message }
    }

    fn from_opus_rs(message: &'static str) -> Self {
        let code = match message {
            "Output buffer too small"
            | "Output buffer too small for packet"
            | "frame_size too small for packet" => ErrorCode::BufferTooSmall,
            "Invalid sampling rate" | "Invalid number of channels" => ErrorCode::BadArg,
            _ if message.contains("TOC") || message.contains("packet") => ErrorCode::InvalidPacket,
            _ => ErrorCode::Internal,
        };
        Self { code, message }
    }

    /// Returns the structured [`ErrorCode`] for this error.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        self.code
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for Error {}

/// Result type alias for pure-Rust Opus operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Pure-Rust Opus encoder wrapping [`opus_rs::OpusEncoder`].
pub struct Encoder {
    inner: opus_rs::OpusEncoder,
    sample_rate: u32,
    channels: Channels,
    application: Application,
    bitrate: Bitrate,
}

impl fmt::Debug for Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("application", &self.application)
            .field("bitrate", &self.bitrate)
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// Creates a new pure-Rust Opus encoder.
    pub fn new(sample_rate: u32, channels: Channels, application: Application) -> Result<Self> {
        let mut inner = opus_rs::OpusEncoder::new(
            sample_rate as i32,
            channels.as_usize(),
            application.to_opus_rs(),
        )
        .map_err(Error::from_opus_rs)?;
        inner.complexity = 10;
        let bitrate = Bitrate::Auto;
        inner.bitrate_bps = 99_000;
        Ok(Self {
            inner,
            sample_rate,
            channels,
            application,
            bitrate,
        })
    }

    /// Sets the target encoder bitrate.
    pub fn set_bitrate(&mut self, bitrate: Bitrate) -> Result<()> {
        self.bitrate = bitrate;
        self.inner.bitrate_bps = match bitrate {
            Bitrate::Bits(bps) => bps.clamp(500, 3_000_000),
            Bitrate::Auto => 99_000,
            Bitrate::Max => 510_000,
        };
        Ok(())
    }

    /// Returns the configured encoder bitrate.
    pub const fn get_bitrate(&self) -> Result<Bitrate> {
        Ok(self.bitrate)
    }

    /// Returns the configured encoder application mode.
    pub const fn get_application(&self) -> Result<Application> {
        Ok(self.application)
    }

    /// Returns the encoder sample rate in Hz.
    pub const fn get_sample_rate(&self) -> Result<u32> {
        Ok(self.sample_rate)
    }

    /// Returns whether variable bitrate mode is enabled.
    pub const fn get_vbr(&self) -> Result<bool> {
        Ok(!self.inner.use_cbr)
    }

    /// Encodes interleaved `f32` PCM samples into `output`, returning the packet byte count.
    pub fn encode_float(&mut self, input: &[f32], output: &mut [u8]) -> Result<usize> {
        let ch = self.channels.as_usize();
        if ch == 0 || input.len() % ch != 0 {
            return Err(Error::new(
                ErrorCode::BadArg,
                "PCM input length must be a multiple of channels",
            ));
        }
        let frame_size = input.len() / ch;
        self.inner
            .encode(input, frame_size, output)
            .map_err(Error::from_opus_rs)
    }
}

/// Pure-Rust Opus decoder wrapping [`opus_rs::OpusDecoder`].
pub struct Decoder {
    inner: opus_rs::OpusDecoder,
    sample_rate: u32,
    channels: Channels,
    scratch_f32: Vec<f32>,
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}

impl Decoder {
    /// Creates a new pure-Rust Opus decoder.
    pub fn new(sample_rate: u32, channels: Channels) -> Result<Self> {
        let inner = opus_rs::OpusDecoder::new(sample_rate as i32, channels.as_usize())
            .map_err(Error::from_opus_rs)?;
        Ok(Self {
            inner,
            sample_rate,
            channels,
            scratch_f32: Vec::new(),
        })
    }

    /// Decodes an Opus packet (or conceals a lost packet if `input` is empty) into `f32` PCM.
    ///
    /// Returns the number of decoded samples per channel.
    pub fn decode_float(&mut self, input: &[u8], output: &mut [f32], fec: bool) -> Result<usize> {
        let ch = self.channels.as_usize();
        if ch == 0 || output.len() % ch != 0 {
            return Err(Error::new(
                ErrorCode::BadArg,
                "PCM output length must be a multiple of channels",
            ));
        }
        let frame_size = output.len() / ch;
        if fec && !input.is_empty() {
            self.inner
                .decode_fec(input, frame_size, output)
                .map_err(Error::from_opus_rs)
        } else {
            self.inner
                .decode(input, frame_size, output)
                .map_err(Error::from_opus_rs)
        }
    }

    /// Decodes an Opus packet (or conceals a lost packet if `input` is empty) into `i16` PCM.
    ///
    /// Returns the number of decoded samples per channel.
    pub fn decode(&mut self, input: &[u8], output: &mut [i16], fec: bool) -> Result<usize> {
        let ch = self.channels.as_usize();
        if ch == 0 || output.len() % ch != 0 {
            return Err(Error::new(
                ErrorCode::BadArg,
                "PCM output length must be a multiple of channels",
            ));
        }
        if self.scratch_f32.len() < output.len() {
            self.scratch_f32.resize(output.len(), 0.0);
        }
        let len = output.len();
        let frame_size = len / ch;
        let decoded = if fec && !input.is_empty() {
            self.inner
                .decode_fec(input, frame_size, &mut self.scratch_f32[..len])
                .map_err(Error::from_opus_rs)?
        } else {
            self.inner
                .decode(input, frame_size, &mut self.scratch_f32[..len])
                .map_err(Error::from_opus_rs)?
        };
        let total = decoded * ch;
        for (dst, &src) in output[..total].iter_mut().zip(&self.scratch_f32[..total]) {
            let clamped = if src.is_finite() {
                src.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            *dst = (clamped * 32_767.0).round() as i16;
        }
        Ok(decoded)
    }

    /// Resets the decoder's internal state.
    pub fn reset_state(&mut self) -> Result<()> {
        self.inner = opus_rs::OpusDecoder::new(self.sample_rate as i32, self.channels.as_usize())
            .map_err(Error::from_opus_rs)?;
        Ok(())
    }
}

/// Pure-Rust soft-clipper keeping mixed `f32` audio safely inside `[-1.0, 1.0]`.
#[derive(Clone, Debug)]
pub struct SoftClip {
    _channels: usize,
}

impl SoftClip {
    /// Creates a new soft clipper for the given channel layout.
    #[must_use]
    pub const fn new(channels: Channels) -> Self {
        Self {
            _channels: channels.as_usize(),
        }
    }

    /// Applies soft clipping in-place to interleaved `f32` PCM samples.
    pub fn apply(&mut self, pcm: &mut [f32]) {
        const KNEE: f32 = 0.85;
        const SPAN: f32 = 1.0 - KNEE;

        let mut needs_clip = false;
        for &sample in pcm.iter() {
            if !sample.is_finite() || sample.abs() > KNEE {
                needs_clip = true;
                break;
            }
        }
        if !needs_clip {
            return;
        }

        for sample in pcm.iter_mut() {
            if !sample.is_finite() {
                *sample = 0.0;
                continue;
            }
            let abs = sample.abs();
            if abs > KNEE {
                let excess = (abs - KNEE) / SPAN;
                let shaped = KNEE + SPAN * excess.tanh();
                *sample = sample.signum() * shaped.min(1.0);
            }
        }
    }
}

/// Pure-Rust RFC 6716 packet inspection helpers.
pub mod packet {
    use super::{Error, ErrorCode, Result};

    /// Returns the total number of samples per channel in `packet` at `sample_rate`.
    pub fn get_nb_samples(packet: &[u8], sample_rate: u32) -> Result<usize> {
        if packet.is_empty() {
            return Err(Error::new(ErrorCode::InvalidPacket, "Opus packet is empty"));
        }
        let toc = packet[0];
        let samples_per_frame = samples_per_frame_48k(toc) * (sample_rate as usize) / 48_000;
        let frame_count = match toc & 0x03 {
            0 => 1,
            1 | 2 => 2,
            3 => {
                let Some(&header) = packet.get(1) else {
                    return Err(Error::new(
                        ErrorCode::InvalidPacket,
                        "Opus code-3 packet missing frame count",
                    ));
                };
                let count = usize::from(header & 0x3f);
                if !(1..=48).contains(&count) {
                    return Err(Error::new(
                        ErrorCode::InvalidPacket,
                        "Opus packet frame count out of range",
                    ));
                }
                count
            },
            _ => unreachable!(),
        };

        let total = samples_per_frame.saturating_mul(frame_count);
        let max_samples = (sample_rate as usize) * 120 / 1000;
        if total == 0 || total > max_samples {
            return Err(Error::new(
                ErrorCode::InvalidPacket,
                "Opus packet duration exceeds 120 ms",
            ));
        }
        Ok(total)
    }

    const fn samples_per_frame_48k(toc: u8) -> usize {
        let config = toc >> 3;
        match config {
            0..=11 => [480, 960, 1_920, 2_880][(config & 0x03) as usize],
            12..=15 => [480, 960][(config & 0x01) as usize],
            _ => [120, 240, 480, 960][(config & 0x03) as usize],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_rs_roundtrip_and_packet_samples() {
        let mut encoder = Encoder::new(48_000, Channels::Stereo, Application::Audio).unwrap();
        encoder.set_bitrate(Bitrate::Bits(128_000)).unwrap();

        let mut input = vec![0.0f32; 960 * 2];
        for (i, sample) in input.iter_mut().enumerate() {
            let t = (i / 2) as f32 / 48_000.0;
            *sample = (t * 440.0 * std::f32::consts::TAU).sin() * 0.25;
        }

        let mut packet = [0u8; 1276];
        let encoded_len = encoder.encode_float(&input, &mut packet).unwrap();
        assert!(encoded_len > 3);
        assert_eq!(
            packet::get_nb_samples(&packet[..encoded_len], 48_000).unwrap(),
            960
        );

        let mut decoder = Decoder::new(48_000, Channels::Stereo).unwrap();
        let mut decoded = vec![0.0f32; 960 * 2];
        let samples_per_ch = decoder
            .decode_float(&packet[..encoded_len], &mut decoded, false)
            .unwrap();
        assert_eq!(samples_per_ch, 960);

        let mut decoded_i16 = vec![0i16; 960 * 2];
        let samples_i16 = decoder
            .decode(&packet[..encoded_len], &mut decoded_i16, false)
            .unwrap();
        assert_eq!(samples_i16, 960);
    }

    #[test]
    fn soft_clip_bounds_peaks_and_sanitizes_non_finite() {
        let mut clip = SoftClip::new(Channels::Stereo);
        let mut pcm = [0.2f32, -0.5, 2.5, -3.0, f32::NAN, f32::INFINITY];
        clip.apply(&mut pcm);
        assert!((pcm[0] - 0.2).abs() < 1e-6);
        assert!((pcm[1] + 0.5).abs() < 1e-6);
        assert!(pcm[2] <= 1.0 && pcm[2] > 0.85);
        assert!(pcm[3] >= -1.0 && pcm[3] < -0.85);
        assert_eq!(pcm[4], 0.0);
        assert_eq!(pcm[5], 0.0);
    }
}
