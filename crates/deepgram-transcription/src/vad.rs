//! Voice activity detection with the Silero VAD v5 model for 16 kHz mono audio.
//!
//! The network and its embedded weights follow govad
//! (<https://github.com/zserge/govad>), so both implementations score a frame
//! alike: Conv-STFT, magnitude, four Conv1d + ReLU layers, an LSTM cell, a
//! linear layer and a sigmoid.

use crate::{Error, timeline::Range};

/// The speech probability at or above which a frame counts as speech.
pub const DEFAULT_THRESHOLD: f64 = 0.5;
/// Detected speech shorter than this many seconds is dropped.
pub const DEFAULT_MIN_SPEECH: f64 = 0.25;
/// Seconds of non-speech that end a speech range.
pub const DEFAULT_MIN_SILENCE: f64 = 1.0;

/// The only sample rate the model accepts.
pub const SAMPLE_RATE: u32 = 16_000;
/// Samples the model scores at a time.
pub const FRAME_SAMPLES: usize = 512;

/// How far below the threshold a probability must fall before it counts as
/// silence, as in Silero's reference segmentation. The gap stops a probability
/// hovering at the threshold from flickering between speech and silence.
const NEGATIVE_MARGIN: f64 = 0.15;
const MIN_NEGATIVE_THRESHOLD: f64 = 0.01;
const PCM_SCALE: f32 = 32_768.0;

static WEIGHTS: &[u8] = include_bytes!("../model/silero_vad.bin");

const FFT: usize = 256;
const HOP: usize = 128;
const PAD: usize = 64;
const CUTOFF: usize = FFT / 2 + 1;
const HIDDEN: usize = 128;

/// Tunes speech detection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VadOptions {
    /// Speech probability, between 0 and 1 exclusive.
    pub threshold: f64,
    /// Shortest speech kept, in seconds.
    pub min_speech: f64,
    /// Shortest pause cut, in seconds.
    pub min_silence: f64,
}

impl Default for VadOptions {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_THRESHOLD,
            min_speech: DEFAULT_MIN_SPEECH,
            min_silence: DEFAULT_MIN_SILENCE,
        }
    }
}

impl VadOptions {
    /// Reports options that cannot describe a detection.
    pub fn validate(&self) -> Result<(), Error> {
        if !(self.threshold > 0.0 && self.threshold < 1.0) {
            return Err(Error::Invalid(format!(
                "speech threshold {} is outside (0, 1)",
                self.threshold
            )));
        }
        if self.min_speech.is_nan() || self.min_speech < 0.0 {
            return Err(Error::Invalid(format!(
                "minimum speech duration {} is negative",
                self.min_speech
            )));
        }
        if self.min_silence.is_nan() || self.min_silence < 0.0 {
            return Err(Error::Invalid(format!(
                "minimum silence duration {} is negative",
                self.min_silence
            )));
        }
        Ok(())
    }
}

/// One convolution whose weights are stored by input sample, then by output
/// channel. Every output channel still accumulates its products in the same
/// order as a channel-by-channel loop, so results do not depend on the layout.
struct Conv {
    inputs: usize,
    outputs: usize,
    kernel: usize,
    weights: Vec<f32>,
    bias: Vec<f32>,
}

impl Conv {
    fn read(
        weights: &mut Weights,
        inputs: usize,
        outputs: usize,
        kernel: usize,
        has_bias: bool,
    ) -> Self {
        let stored = weights.take(outputs * inputs * kernel);
        Self {
            inputs,
            outputs,
            kernel,
            weights: transpose(&stored, outputs, inputs * kernel),
            bias: if has_bias {
                weights.take(outputs)
            } else {
                vec![0.0; outputs]
            },
        }
    }

    /// Convolves `input`, stored channel by channel, into the same layout.
    fn apply(&self, input: &[f32], stride: usize, padding: usize) -> Vec<f32> {
        let length = input.len() / self.inputs;
        let steps = (length + 2 * padding - self.kernel) / stride + 1;
        let mut output = vec![0.0; self.outputs * steps];
        let mut sums = vec![0.0; self.outputs];
        for step in 0..steps {
            sums.copy_from_slice(&self.bias);
            for channel in 0..self.inputs {
                for offset in 0..self.kernel {
                    let Some(position) = (step * stride + offset)
                        .checked_sub(padding)
                        .filter(|position| *position < length)
                    else {
                        continue;
                    };
                    let sample = input[channel * length + position];
                    let row = (channel * self.kernel + offset) * self.outputs;
                    for (sum, weight) in sums.iter_mut().zip(&self.weights[row..]) {
                        *sum += weight * sample;
                    }
                }
            }
            for (channel, sum) in sums.iter().enumerate() {
                output[channel * steps + step] = *sum;
            }
        }
        output
    }
}

fn transpose(values: &[f32], rows: usize, columns: usize) -> Vec<f32> {
    let mut transposed = vec![0.0; values.len()];
    for row in 0..rows {
        for column in 0..columns {
            transposed[column * rows + row] = values[row * columns + column];
        }
    }
    transposed
}

fn relu(mut values: Vec<f32>) -> Vec<f32> {
    for value in &mut values {
        if *value < 0.0 {
            *value = 0.0;
        }
    }
    values
}

fn sigmoid(value: f32) -> f32 {
    1.0 / (1.0 + f64::from(-value).exp() as f32)
}

fn tanh(value: f32) -> f32 {
    f64::from(value).tanh() as f32
}

/// Reads the embedded little-endian floats in order.
struct Weights(&'static [u8]);

impl Weights {
    fn take(&mut self, count: usize) -> Vec<f32> {
        let (bytes, rest) = self.0.split_at(count * 4);
        self.0 = rest;
        bytes
            .as_chunks()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect()
    }
}

/// The speech model, with the state it carries from frame to frame.
pub struct Model {
    stft: Conv,
    encoder: [Conv; 4],
    lstm_input: Vec<f32>,
    lstm_hidden: Vec<f32>,
    lstm_bias: Vec<f32>,
    final_weights: Vec<f32>,
    final_bias: f32,
    hidden: [f32; HIDDEN],
    cell: [f32; HIDDEN],
}

impl Default for Model {
    fn default() -> Self {
        Self::new()
    }
}

impl Model {
    pub fn new() -> Self {
        let mut weights = Weights(WEIGHTS);
        let stft = Conv::read(&mut weights, 1, 2 * CUTOFF, FFT, false);
        let encoder = [(CUTOFF, 128), (128, 64), (64, 64), (64, 128)]
            .map(|(inputs, outputs)| Conv::read(&mut weights, inputs, outputs, 3, true));
        let lstm_input = transpose(&weights.take(4 * HIDDEN * HIDDEN), 4 * HIDDEN, HIDDEN);
        let lstm_hidden = transpose(&weights.take(4 * HIDDEN * HIDDEN), 4 * HIDDEN, HIDDEN);
        let input_bias = weights.take(4 * HIDDEN);
        let hidden_bias = weights.take(4 * HIDDEN);
        let final_weights = weights.take(HIDDEN);
        let final_bias = weights.take(1)[0];
        Self {
            stft,
            encoder,
            lstm_input,
            lstm_hidden,
            lstm_bias: input_bias
                .iter()
                .zip(&hidden_bias)
                .map(|(input, hidden)| input + hidden)
                .collect(),
            final_weights,
            final_bias,
            hidden: [0.0; HIDDEN],
            cell: [0.0; HIDDEN],
        }
    }

    /// Returns the probability that a frame of samples in `[-1, 1]` is speech.
    pub fn process(&mut self, samples: &[f32; FRAME_SAMPLES]) -> f32 {
        let mut padded = samples.to_vec();
        padded.extend((0..PAD).map(|index| samples[FRAME_SAMPLES - 2 - index]));

        let stft = self.stft.apply(&padded, HOP, 0);
        let (real, imaginary) = stft.split_at(stft.len() / 2);
        let mut features: Vec<f32> = real
            .iter()
            .zip(imaginary)
            .map(|(real, imaginary)| f64::from(real * real + imaginary * imaginary).sqrt() as f32)
            .collect();
        for (layer, stride) in self.encoder.iter().zip([1, 2, 2, 1]) {
            features = relu(layer.apply(&features, stride, 1));
        }
        self.lstm(&features);

        let mut logit = 0.0;
        for (hidden, weight) in self.hidden.iter().zip(&self.final_weights) {
            logit += hidden.max(0.0) * weight;
        }
        sigmoid(logit + self.final_bias)
    }

    fn lstm(&mut self, features: &[f32]) {
        const GATES: usize = 4 * HIDDEN;
        let mut gates = self.lstm_bias.clone();
        for (index, (feature, hidden)) in features.iter().zip(&self.hidden).enumerate() {
            let inputs = &self.lstm_input[index * GATES..(index + 1) * GATES];
            let hiddens = &self.lstm_hidden[index * GATES..(index + 1) * GATES];
            for ((gate, input_weight), hidden_weight) in gates.iter_mut().zip(inputs).zip(hiddens) {
                *gate += feature * input_weight + hidden * hidden_weight;
            }
        }
        for index in 0..HIDDEN {
            let input = sigmoid(gates[index]);
            let forget = sigmoid(gates[HIDDEN + index]);
            let candidate = tanh(gates[2 * HIDDEN + index]);
            let output = sigmoid(gates[3 * HIDDEN + index]);
            self.cell[index] = forget * self.cell[index] + input * candidate;
            self.hidden[index] = output * tanh(self.cell[index]);
        }
    }
}

/// Finds speech in 16 kHz mono signed 16-bit little-endian PCM fed in chunks of
/// any size.
pub struct SpeechDetector {
    model: Model,
    segmenter: Segmenter,
    pending: Vec<u8>,
    position: usize,
}

impl SpeechDetector {
    pub fn new(options: &VadOptions) -> Self {
        Self {
            model: Model::new(),
            segmenter: Segmenter::new(options),
            pending: Vec::with_capacity(FRAME_SAMPLES * 2),
            position: 0,
        }
    }

    pub fn push(&mut self, mut pcm: &[u8]) {
        while !pcm.is_empty() {
            let wanted = FRAME_SAMPLES * 2 - self.pending.len();
            let (taken, rest) = pcm.split_at(wanted.min(pcm.len()));
            self.pending.extend_from_slice(taken);
            pcm = rest;
            if self.pending.len() == FRAME_SAMPLES * 2 {
                self.score();
            }
        }
    }

    fn score(&mut self) {
        let mut frame = [0.0; FRAME_SAMPLES];
        for (sample, bytes) in frame.iter_mut().zip(self.pending.as_chunks().0) {
            *sample = f32::from(i16::from_le_bytes(*bytes)) / PCM_SCALE;
        }
        self.segmenter
            .add(self.position, self.model.process(&frame));
        self.position += self.pending.len() / 2;
        self.pending.clear();
    }

    /// Scores what is left and returns the speech ranges, in seconds, before
    /// padding.
    pub fn finish(mut self) -> Vec<Range> {
        if !self.pending.is_empty() {
            self.score();
        }
        self.segmenter.finish(self.position)
    }
}

/// Turns per-frame speech probabilities into speech ranges, as Silero's
/// reference `get_speech_timestamps` does: speech starts at the first frame at
/// or above the threshold and ends where frames stay below the threshold minus
/// the margin for at least the minimum silence.
struct Segmenter {
    threshold: f32,
    negative_threshold: f32,
    min_speech: usize,
    min_silence: usize,
    speech_start: Option<usize>,
    silence_start: Option<usize>,
    ranges: Vec<Range>,
}

impl Segmenter {
    fn new(options: &VadOptions) -> Self {
        let samples = |seconds: f64| (seconds * f64::from(SAMPLE_RATE)).round() as usize;
        Self {
            threshold: options.threshold as f32,
            negative_threshold: (options.threshold - NEGATIVE_MARGIN).max(MIN_NEGATIVE_THRESHOLD)
                as f32,
            min_speech: samples(options.min_speech),
            min_silence: samples(options.min_silence),
            speech_start: None,
            silence_start: None,
            ranges: Vec::new(),
        }
    }

    /// Feeds the probability for the frame that starts at sample `position`.
    fn add(&mut self, position: usize, probability: f32) {
        if probability >= self.threshold {
            self.silence_start = None;
            self.speech_start.get_or_insert(position);
            return;
        }
        if self.speech_start.is_none() || probability >= self.negative_threshold {
            return;
        }
        let silence_start = *self.silence_start.get_or_insert(position);
        if position - silence_start >= self.min_silence {
            self.emit(silence_start);
        }
    }

    fn finish(mut self, total: usize) -> Vec<Range> {
        self.emit(total);
        self.ranges
    }

    fn emit(&mut self, end: usize) {
        if let Some(start) = self.speech_start
            && end - start >= self.min_speech
        {
            let seconds = |samples: usize| samples as f64 / f64::from(SAMPLE_RATE);
            self.ranges.push(Range {
                start: seconds(start),
                end: seconds(end),
            });
        }
        self.speech_start = None;
        self.silence_start = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_SECONDS: f64 = FRAME_SAMPLES as f64 / SAMPLE_RATE as f64;

    fn segments(min_speech: usize, min_silence: usize, scores: &[f32]) -> Vec<(usize, usize)> {
        let mut segmenter = Segmenter::new(&VadOptions {
            threshold: 0.5,
            min_speech: min_speech as f64 * FRAME_SECONDS,
            min_silence: min_silence as f64 * FRAME_SECONDS,
        });
        for (index, score) in scores.iter().enumerate() {
            segmenter.add(index * FRAME_SAMPLES, *score);
        }
        segmenter
            .finish(scores.len() * FRAME_SAMPLES)
            .into_iter()
            .map(|range| {
                (
                    (range.start / FRAME_SECONDS).round() as usize,
                    (range.end / FRAME_SECONDS).round() as usize,
                )
            })
            .collect()
    }

    #[test]
    fn segments_close_on_enough_silence_and_drop_short_speech() {
        assert_eq!(
            segments(0, 2, &[0.1, 0.9, 0.9, 0.1, 0.1, 0.1, 0.1]),
            [(1, 3)]
        );
        assert_eq!(
            segments(0, 3, &[0.9, 0.1, 0.1, 0.9, 0.1, 0.1, 0.1, 0.1]),
            [(0, 4)]
        );
        assert_eq!(segments(0, 1, &[0.9, 0.4, 0.4, 0.4, 0.1, 0.1]), [(0, 4)]);
        assert_eq!(
            segments(2, 1, &[0.9, 0.1, 0.1, 0.9, 0.9, 0.9, 0.1, 0.1]),
            [(3, 6)]
        );
        assert_eq!(segments(0, 5, &[0.1, 0.9, 0.9, 0.1]), [(1, 4)]);
        assert!(segments(0, 0, &[0.1, 0.2]).is_empty());
    }

    #[test]
    fn model_reproduces_the_reference_probabilities() {
        let reference = include_bytes!("../tests/data/govad-reference.bin");
        let frames = u32::from_le_bytes(reference[..4].try_into().unwrap()) as usize;
        let values: Vec<f32> = reference[4..]
            .as_chunks()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        let (audio, probabilities) = values.split_at(frames * FRAME_SAMPLES);
        assert_eq!(probabilities.len(), frames);
        let mut model = Model::default();
        for (frame, expected) in audio.as_chunks().0.iter().zip(probabilities) {
            let probability = model.process(frame);
            assert!(
                (probability - expected).abs() <= 0.001,
                "{probability} differs from {expected}"
            );
        }
    }

    #[test]
    fn model_consumes_every_embedded_weight() {
        let floats = 2 * CUTOFF * FFT
            + [(CUTOFF, 128), (128, 64), (64, 64), (64, 128)]
                .iter()
                .map(|(inputs, outputs)| outputs * inputs * 3 + outputs)
                .sum::<usize>()
            + 2 * 4 * HIDDEN * HIDDEN
            + 2 * 4 * HIDDEN
            + HIDDEN
            + 1;
        assert_eq!(WEIGHTS.len(), floats * 4);
    }
}
