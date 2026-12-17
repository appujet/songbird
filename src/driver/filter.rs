//! Pure-Rust PCM audio filter trait and transition primitives for the voice driver mixer.

use std::time::Duration;

use uuid::Uuid;

/// Easing curve applied to outgoing and incoming tracks during a mixer crossfade.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FadeCurve {
    /// Linear volume ramp.
    Linear,
    /// Quadratic fade-in ramp.
    Exponential,
    /// Square-root fade-in ramp.
    Logarithmic,
    /// Raised-cosine S-curve ramp.
    #[default]
    SCurve,
    /// Constant-power sine/cosine curve.
    Sinusoidal,
}

impl FadeCurve {
    /// Evaluates the incoming track's gain factor in `0.0..=1.0`.
    #[must_use]
    pub fn ease(self, progress: f64) -> f64 {
        let p = progress.clamp(0.0, 1.0);
        match self {
            Self::Linear => p,
            Self::Exponential => p * p,
            Self::Logarithmic => p.sqrt(),
            Self::SCurve => (1.0 - (std::f64::consts::PI * p).cos()) / 2.0,
            Self::Sinusoidal => (p * std::f64::consts::FRAC_PI_2).sin(),
        }
    }

    /// Evaluates the outgoing track's gain factor in `0.0..=1.0`.
    #[must_use]
    pub fn ease_out(self, progress: f64) -> f64 {
        match self {
            Self::Sinusoidal => (progress.clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2).cos(),
            _ => 1.0 - self.ease(progress),
        }
    }
}

/// Parameters controlling a mixer-driven crossfade between two live tracks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CrossfadeSpec {
    /// UUID of the currently playing outgoing track.
    pub out_uuid: Uuid,
    /// Total duration of the crossfade overlap.
    pub duration: Duration,
    /// Volume curve applied across the overlap.
    pub curve: FadeCurve,
    /// Target full-scale gain shared by the outgoing and incoming tracks.
    pub master_volume: f32,
}

/// A stateful PCM audio filter applied inside the voice driver's mixing loop.
///
/// Filters process interleaved `f32` PCM frames at 48 kHz (`channels` is `1` for
/// mono or `2` for stereo) before Opus encoding and soft clipping.
pub trait AudioFilter: Send + 'static {
    /// Processes interleaved `f32` PCM samples from `input` and writes the
    /// resulting samples into `output`, returning the number of frames
    /// (`samples / channels`) written.
    ///
    /// Implementations should `output.clear()` before writing, and may emit
    /// fewer or more frames than `input.len() / channels` (for example when
    /// time-stretching).
    fn process(&mut self, input: &[f32], output: &mut Vec<f32>, channels: usize) -> usize;

    /// Returns `true` if this filter still holds buffered frames that can be
    /// emitted without additional input (such as slowed-down audio or tails).
    fn has_pending(&self) -> bool {
        false
    }

    /// Drains up to `max_frames` buffered output frames into `output`, returning
    /// the number of frames written.
    fn drain_pending(
        &mut self,
        output: &mut Vec<f32>,
        _max_frames: usize,
        _channels: usize,
    ) -> usize {
        output.clear();
        0
    }

    /// Resets internal filter state (delay lines, phases, buffered audio).
    fn reset(&mut self);

    /// Returns `true` when this filter is currently a no-op.
    ///
    /// When every attached filter reports `is_idle() == true`, the mixer skips
    /// filter processing and keeps Opus passthrough enabled.
    fn is_idle(&self) -> bool {
        false
    }
}
