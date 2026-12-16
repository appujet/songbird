//! Pure-Rust PCM audio filter trait for the voice driver mixer.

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
