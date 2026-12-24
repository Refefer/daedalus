//! 24 kHz → 16 kHz (3:2) polyphase FIR resampler for the microphone path: the codecs run at 24 kHz
//! (the speech output rate) and the speech front end wants 16 kHz.
//!
//! Conceptually: zero-stuff to 48 kHz, low-pass below the new 8 kHz Nyquist, keep every third
//! sample. Only the taps that land on real (non-stuffed) samples are evaluated, as two phases.

/// Taps at 48 kHz (32 per phase).
const TAPS: usize = 64;
const PHASE: usize = TAPS / 2;
/// Input samples taken at a time.
const PART: usize = 128;
/// Cutoff in cycles per 48 kHz sample: 7.2 kHz, leaving a transition band below 8 kHz.
const CUTOFF: f64 = 7_200.0 / 48_000.0;

pub struct Resampler3to2 {
    /// Each phase's taps, last first: in the order of the samples they meet.
    phases: [[f32; PHASE]; 2],
    /// Input history, zero-padded at the start so the first output has full support.
    history: Vec<i16>,
    /// Next output position, in 48 kHz samples from the start of `history`.
    position: usize,
}

impl Default for Resampler3to2 {
    fn default() -> Self {
        Self::new()
    }
}

impl Resampler3to2 {
    pub fn new() -> Self {
        let centre = (TAPS - 1) as f64 / 2.0;
        let mut taps = [0f64; TAPS];
        for (k, tap) in taps.iter_mut().enumerate() {
            let t = k as f64 - centre;
            let sinc = if t == 0.0 {
                2.0 * CUTOFF
            } else {
                (2.0 * std::f64::consts::PI * CUTOFF * t).sin() / (std::f64::consts::PI * t)
            };
            let x = 2.0 * std::f64::consts::PI * k as f64 / (TAPS - 1) as f64;
            let blackman = 0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos();
            *tap = sinc * blackman;
        }
        // Each phase sees every other tap; normalise each to unity gain at DC.
        let mut phases = [[0f32; TAPS / 2]; 2];
        for (p, phase) in phases.iter_mut().enumerate() {
            let sum: f64 = (0..TAPS / 2).map(|j| taps[2 * j + p]).sum();
            for (j, tap) in phase.iter_mut().enumerate() {
                *tap = (taps[2 * j + p] / sum) as f32;
            }
            phase.reverse();
        }
        let pad = TAPS / 2 - 1;
        Self { phases, history: vec![0; pad], position: 2 * pad }
    }

    /// Appends the resampled form of `input` to `output`.
    pub fn process(&mut self, input: &[i16], output: &mut Vec<i16>) {
        // A few samples at a time: they are converted on the capture thread's small stack, which
        // is in internal RAM (this runs all the time; PSRAM would make it wait for the screen).
        input.chunks(PART).for_each(|part| self.process_part(part, output));
    }

    #[inline(never)]
    fn process_part(&mut self, input: &[i16], output: &mut Vec<i16>) {
        self.history.extend_from_slice(input);
        let mut samples = [0f32; PART + PHASE + 8];
        assert!(self.history.len() <= samples.len(), "resampler history too long");
        for (to, &from) in samples.iter_mut().zip(&self.history) {
            *to = f32::from(from);
        }
        loop {
            let base = self.position / 2;
            if base >= self.history.len() {
                break;
            }
            let window = &samples[base + 1 - PHASE..=base];
            let acc = dot(window, &self.phases[self.position % 2]);
            output.push(acc.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16);
            self.position += 3;
        }
        // Drop input no output will need again.
        let keep_from = (self.position / 2).saturating_sub(PHASE - 1);
        self.history.drain(..keep_from);
        self.position -= 2 * keep_from;
    }
}

/// esp-dsp's dot product: with the FPU's multiply-add, a few times faster than what Rust makes.
#[cfg(target_os = "espidf")]
fn dot(a: &[f32], b: &[f32; PHASE]) -> f32 {
    unsafe extern "C" {
        fn dsps_dotprod_f32_ae32(a: *const f32, b: *const f32, out: *mut f32, len: i32) -> i32;
    }
    assert_eq!(a.len(), PHASE);
    let mut out = 0f32;
    // SAFETY: both slices hold PHASE floats.
    unsafe { dsps_dotprod_f32_ae32(a.as_ptr(), b.as_ptr(), &mut out, PHASE as i32) };
    out
}

#[cfg(not(target_os = "espidf"))]
fn dot(a: &[f32], b: &[f32; PHASE]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, rate: f64, n: usize, amplitude: f64) -> Vec<i16> {
        (0..n).map(|i| (amplitude * (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin()) as i16).collect()
    }

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    fn run(input: &[i16], chunk: usize) -> Vec<i16> {
        let mut r = Resampler3to2::new();
        let mut out = Vec::new();
        for c in input.chunks(chunk) {
            r.process(c, &mut out);
        }
        out
    }

    #[test]
    fn output_is_two_thirds_of_input() {
        let out = run(&vec![0; 24_000], 480);
        assert!((out.len() as i64 - 16_000).abs() <= 1, "{}", out.len());
    }

    #[test]
    fn dc_passes_unchanged() {
        let out = run(&vec![1000; 2400], 240);
        assert!(out[100..].iter().all(|&s| (s - 1000).abs() <= 1));
    }

    #[test]
    fn speech_band_passes_and_alias_band_is_cut() {
        let pass = run(&sine(1000.0, 24_000.0, 24_000, 10_000.0), 480);
        let ratio = rms(&pass[200..]) / (10_000.0 / 2f64.sqrt());
        assert!((ratio - 1.0).abs() < 0.01, "1 kHz gain {ratio}");

        let stop = run(&sine(10_000.0, 24_000.0, 24_000, 10_000.0), 480);
        let ratio = rms(&stop[200..]) / (10_000.0 / 2f64.sqrt());
        assert!(ratio < 0.01, "10 kHz leaks {ratio}");
    }

    #[test]
    fn chunking_does_not_change_the_output() {
        let input = sine(440.0, 24_000.0, 4800, 8000.0);
        assert_eq!(run(&input, 7), run(&input, 480));
    }
}
