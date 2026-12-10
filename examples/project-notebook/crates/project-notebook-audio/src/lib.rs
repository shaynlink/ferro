//! Portable real-time audio analysis for the Project Notebook visualizer.
//!
//! [`Analyzer`] consumes mono PCM samples as they arrive from any capture backend and keeps an
//! [`AudioFrame`] describing what is audible right now: a log-frequency spectrum, an oscilloscope
//! trace, loudness, bass/mid/treble energy, and a running count of detected beats. It allocates
//! nothing after construction, so it can run on a real-time capture queue.

use std::collections::VecDeque;
use std::f32::consts::PI;
use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

/// Spectrum bands, log-spaced between [`MIN_FREQUENCY`] and [`MAX_FREQUENCY`].
pub const BANDS: usize = 64;
/// Points in the oscilloscope trace.
pub const WAVEFORM: usize = 128;
/// Lowest analysed frequency, in hertz.
pub const MIN_FREQUENCY: f32 = 30.0;
/// Highest analysed frequency, in hertz.
pub const MAX_FREQUENCY: f32 = 16_000.0;

/// Samples per FFT: about 43 ms at 48 kHz, enough to resolve bass notes.
const FFT_SIZE: usize = 2048;
/// Samples between analyses: about 11 ms at 48 kHz.
const HOP: usize = 512;
/// Samples spanned by the oscilloscope trace.
const TRACE_SPAN: usize = 512;
/// Levels mapped to 0 and 1 in the spectrum.
const SPECTRUM_FLOOR_DB: f32 = -78.0;
const SPECTRUM_CEILING_DB: f32 = -12.0;
/// Levels mapped to 0 and 1 for loudness.
const LEVEL_FLOOR_DB: f32 = -60.0;
const LEVEL_CEILING_DB: f32 = -6.0;
/// Band smoothing: rises quickly, falls slowly, like a VU meter.
const ATTACK: f32 = 0.6;
const RELEASE: f32 = 0.12;
/// Upper bounds of the bass and mid ranges, in hertz.
const BASS_LIMIT: f32 = 150.0;
const MID_LIMIT: f32 = 2_000.0;
/// Analyses of bass flux averaged for the adaptive beat threshold (about half a second).
const FLUX_MEMORY: usize = 43;
/// Minimum analyses between two beats (about 110 ms), so one kick is counted once.
const BEAT_REFRACTORY: usize = 10;

#[allow(
    clippy::cast_precision_loss,
    reason = "sizes here are at most a few thousand"
)]
const fn as_f32(value: usize) -> f32 {
    value as f32
}

/// What is audible right now.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioFrame {
    /// Smoothed loudness of each band, 0–1.
    pub bands: [f32; BANDS],
    /// Recent samples, -1–1, starting at a rising zero crossing so periodic sounds stay still.
    pub waveform: [f32; WAVEFORM],
    /// Overall loudness, 0–1.
    pub level: f32,
    /// Average loudness below 150 Hz, 0–1.
    pub bass: f32,
    /// Average loudness between 150 Hz and 2 kHz, 0–1.
    pub mid: f32,
    /// Average loudness above 2 kHz, 0–1.
    pub treble: f32,
    /// Beats detected since the analyzer started; a change signals a new beat.
    pub beats: u64,
}

impl Default for AudioFrame {
    fn default() -> Self {
        Self {
            bands: [0.0; BANDS],
            waveform: [0.0; WAVEFORM],
            level: 0.0,
            bass: 0.0,
            mid: 0.0,
            treble: 0.0,
            beats: 0,
        }
    }
}

/// Centre frequency of spectrum band `index`, in hertz.
#[must_use]
pub fn band_frequency(index: usize) -> f32 {
    let ratio = MAX_FREQUENCY / MIN_FREQUENCY;
    MIN_FREQUENCY * ratio.powf((as_f32(index) + 0.5) / as_f32(BANDS))
}

fn band_edges(index: usize) -> (f32, f32) {
    let ratio = MAX_FREQUENCY / MIN_FREQUENCY;
    let edge = |position: usize| MIN_FREQUENCY * ratio.powf(as_f32(position) / as_f32(BANDS));
    (edge(index), edge(index + 1))
}

fn normalised_db(amplitude: f32, floor: f32, ceiling: f32) -> f32 {
    let db = 20.0 * amplitude.max(1e-9).log10();
    ((db - floor) / (ceiling - floor)).clamp(0.0, 1.0)
}

fn average(values: &[f32]) -> f32 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f32>() / as_f32(values.len())
    }
}

/// Streaming spectrum, loudness and beat analysis.
pub struct Analyzer {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    window_gain: f32,
    history: VecDeque<f32>,
    pending: usize,
    input: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    /// Fractional FFT bin range covered by each band.
    bins: [(f32, f32); BANDS],
    bass_bands: usize,
    mid_bands: usize,
    raw: [f32; BANDS],
    frame: AudioFrame,
    previous_bass: f32,
    flux: VecDeque<f32>,
    since_beat: usize,
}

impl Analyzer {
    /// Creates an analyzer for audio sampled at `sample_rate` hertz.
    #[must_use]
    pub fn new(sample_rate: f32) -> Self {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        let window = (0..FFT_SIZE)
            .map(|index| 0.5 - 0.5 * (2.0 * PI * as_f32(index) / as_f32(FFT_SIZE - 1)).cos())
            .collect::<Vec<_>>();
        let window_gain = window.iter().sum::<f32>() / 2.0;
        let resolution = sample_rate / as_f32(FFT_SIZE);
        let mut bins = [(0.0, 0.0); BANDS];
        for (index, range) in bins.iter_mut().enumerate() {
            let (low, high) = band_edges(index);
            *range = (low / resolution, high / resolution);
        }
        let bass_bands = (0..BANDS)
            .take_while(|index| band_frequency(*index) < BASS_LIMIT)
            .count();
        let mid_bands = (0..BANDS)
            .take_while(|index| band_frequency(*index) < MID_LIMIT)
            .count()
            - bass_bands;
        Self {
            input: fft.make_input_vec(),
            spectrum: fft.make_output_vec(),
            scratch: fft.make_scratch_vec(),
            fft,
            window,
            window_gain,
            history: VecDeque::from(vec![0.0; FFT_SIZE]),
            pending: 0,
            bins,
            bass_bands,
            mid_bands,
            raw: [0.0; BANDS],
            frame: AudioFrame::default(),
            previous_bass: 0.0,
            flux: VecDeque::with_capacity(FLUX_MEMORY + 1),
            since_beat: BEAT_REFRACTORY,
        }
    }

    /// Adds mono samples; returns whether a new analysis was produced.
    pub fn push(&mut self, samples: &[f32]) -> bool {
        for sample in samples {
            self.history.pop_front();
            self.history.push_back(*sample);
        }
        self.pending += samples.len();
        if self.pending < HOP {
            return false;
        }
        self.pending = 0;
        self.analyse();
        true
    }

    /// The latest analysis.
    #[must_use]
    pub fn frame(&self) -> &AudioFrame {
        &self.frame
    }

    fn analyse(&mut self) {
        for ((input, sample), weight) in self.input.iter_mut().zip(&self.history).zip(&self.window)
        {
            *input = sample * weight;
        }
        if self
            .fft
            .process_with_scratch(&mut self.input, &mut self.spectrum, &mut self.scratch)
            .is_err()
        {
            return;
        }
        self.measure_bands();
        self.measure_level();
        self.detect_beat();
        self.trace_waveform();
    }

    fn amplitude(&self, bin: usize) -> f32 {
        self.spectrum
            .get(bin)
            .map_or(0.0, |value| value.norm() / self.window_gain)
    }

    /// Loudest amplitude among the bins whose frequency lies in `[low, high)`, given as
    /// fractional bins. Bands narrower than one bin interpolate between the two nearest bins.
    fn band_peak(&self, low: f32, high: f32) -> f32 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "bin indices are small and positive"
        )]
        let (first, last) = (low.ceil() as usize, high.ceil() as usize);
        if first < last {
            return (first..last)
                .map(|bin| self.amplitude(bin))
                .fold(0.0, f32::max);
        }
        let centre = f32::midpoint(low, high);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "bin indices are small and positive"
        )]
        let below = centre.floor() as usize;
        let fraction = centre - centre.floor();
        self.amplitude(below) * (1.0 - fraction) + self.amplitude(below + 1) * fraction
    }

    fn measure_bands(&mut self) {
        for index in 0..BANDS {
            let (low, high) = self.bins[index];
            let peak = self.band_peak(low, high);
            let value = normalised_db(peak, SPECTRUM_FLOOR_DB, SPECTRUM_CEILING_DB);
            self.raw[index] = value;
            let smoothed = &mut self.frame.bands[index];
            let rate = if value > *smoothed { ATTACK } else { RELEASE };
            *smoothed += (value - *smoothed) * rate;
        }
        let bands = &self.frame.bands;
        self.frame.bass = average(&bands[..self.bass_bands]);
        self.frame.mid = average(&bands[self.bass_bands..self.bass_bands + self.mid_bands]);
        self.frame.treble = average(&bands[self.bass_bands + self.mid_bands..]);
    }

    fn measure_level(&mut self) {
        let recent = self.history.range(FFT_SIZE - HOP..);
        let rms = (recent.map(|sample| sample * sample).sum::<f32>() / as_f32(HOP)).sqrt();
        let level = normalised_db(rms, LEVEL_FLOOR_DB, LEVEL_CEILING_DB);
        let rate = if level > self.frame.level {
            ATTACK
        } else {
            RELEASE
        };
        self.frame.level += (level - self.frame.level) * rate;
    }

    /// Spectral flux on the bass range against an adaptive threshold.
    fn detect_beat(&mut self) {
        let bass = average(&self.raw[..self.bass_bands]);
        let flux = (bass - self.previous_bass).max(0.0);
        self.previous_bass = bass;
        let threshold = average(self.flux.make_contiguous()) * 1.6 + 0.03;
        self.since_beat += 1;
        if flux > threshold && bass > 0.2 && self.since_beat >= BEAT_REFRACTORY {
            self.frame.beats += 1;
            self.since_beat = 0;
        }
        if self.flux.len() == FLUX_MEMORY {
            self.flux.pop_front();
        }
        self.flux.push_back(flux);
    }

    fn trace_waveform(&mut self) {
        // Search the older half of the window for a rising zero crossing, then trace forwards.
        let search = FFT_SIZE - 2 * TRACE_SPAN..FFT_SIZE - TRACE_SPAN;
        let start = search
            .clone()
            .find(|index| self.history[*index] <= 0.0 && self.history[index + 1] > 0.0)
            .unwrap_or(search.start);
        let step = TRACE_SPAN / WAVEFORM;
        for (point, value) in self.frame.waveform.iter_mut().enumerate() {
            *value = self.history[start + point * step].clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;

    use super::{Analyzer, BANDS, band_frequency};

    const RATE: f32 = 48_000.0;

    fn sine(frequency: f32, seconds: f32, amplitude: f32) -> Vec<f32> {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "test durations are short"
        )]
        let count = (RATE * seconds) as usize;
        (0..count)
            .map(|index| amplitude * (2.0 * PI * frequency * super::as_f32(index) / RATE).sin())
            .collect()
    }

    fn feed(analyzer: &mut Analyzer, samples: &[f32]) {
        for chunk in samples.chunks(1024) {
            analyzer.push(chunk);
        }
    }

    #[test]
    fn silence_stays_dark_and_beatless() {
        let mut analyzer = Analyzer::new(RATE);
        feed(&mut analyzer, &vec![0.0; 48_000]);
        let frame = analyzer.frame();
        assert!(frame.bands.iter().all(|band| *band == 0.0));
        assert_eq!(frame.level, 0.0);
        assert_eq!(frame.beats, 0);
    }

    #[test]
    fn a_tone_lights_the_band_that_contains_it() {
        let mut analyzer = Analyzer::new(RATE);
        // Quiet enough that neighbouring bands do not saturate at the ceiling.
        feed(&mut analyzer, &sine(440.0, 1.0, 0.02));
        let frame = analyzer.frame();
        let loudest = (0..BANDS)
            .max_by(|a, b| frame.bands[*a].total_cmp(&frame.bands[*b]))
            .expect("bands exist");
        let ratio = band_frequency(loudest) / 440.0;
        assert!(
            (0.9..1.1).contains(&ratio),
            "loudest band is centred on {} Hz",
            band_frequency(loudest)
        );
        assert!(frame.level > 0.3);
        assert!(frame.mid > frame.treble);
    }

    #[test]
    fn regular_kicks_are_counted_once_each() {
        let mut analyzer = Analyzer::new(RATE);
        let kick = sine(55.0, 0.08, 0.9);
        let gap = vec![0.0; 20_160];
        for _ in 0..8 {
            feed(&mut analyzer, &kick);
            feed(&mut analyzer, &gap);
        }
        let beats = analyzer.frame().beats;
        assert!((7..=8).contains(&beats), "detected {beats} beats");
    }

    #[test]
    fn waveform_of_a_tone_starts_on_a_rising_crossing() {
        let mut analyzer = Analyzer::new(RATE);
        feed(&mut analyzer, &sine(300.0, 0.5, 0.8));
        let trace = analyzer.frame().waveform;
        assert!(trace[0].abs() < 0.1);
        assert!(trace[1] > trace[0]);
    }
}
