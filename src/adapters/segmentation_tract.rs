//! Overlap-aware speech segmentation (pyannote segmentation 3.0) through tract:
//! 10 s windows of audio, decoded from the 7-class powerset to the number of
//! voices in each frame, stitched by a Hamming-weighted mean at the window edges.

use std::path::Path;
use std::sync::Arc;

use tract_onnx::prelude::*;

use crate::ports::{SAMPLE_RATE, SegmentationError, SpeechSegmenter, Voices};

/// The model was trained on 10 s windows.
const WINDOW: usize = SAMPLE_RATE as usize * 10;
/// Half a window: every sample is in a window, and a decision settles at most
/// one window after it is heard.
const HOP: usize = WINDOW / 2;
/// The model's receptive field step at 16 kHz: one output frame.
const FRAME: usize = 270;
/// The powerset of up to two of three speakers: silence, three singles, three pairs.
const CLASSES: usize = 7;
/// A speech run shorter than this many frames (~100 ms) is dropped.
const MIN_SPEECH: usize = 6;
/// A silence gap shorter than this many frames is filled.
const MIN_GAP: usize = 6;
/// An overlap run shorter than this many frames (~200 ms) is one speaker.
const MIN_OVERLAP: usize = 12;

impl From<TractError> for SegmentationError {
    fn from(error: TractError) -> Self {
        Self(format!("{error:#}"))
    }
}

/// One optimised plan; `voices` may run from several threads.
pub struct TractSegmenter {
    plan: Arc<TypedRunnableModel>,
}

/// One output frame: how many voices, and which local slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    count: u8,
    slots: u8,
}

impl TractSegmenter {
    pub fn load(path: &Path) -> Result<Self, SegmentationError> {
        let mut model = tract_onnx::onnx().model_for_path(path)?;
        // Batch and time stay symbolic: one window of any length runs, and the
        // model's own frame step sizes the output.
        let batch = model.symbols.sym("N");
        let time = model.symbols.sym("T");
        model.set_input_fact(
            0,
            f32::fact([batch.into(), TDim::from(1), time.into()]).into(),
        )?;
        let plan = model.into_optimized()?.into_runnable()?;
        Ok(Self { plan })
    }

    /// The segmenter of the model `eco setup` installs, when it is there.
    pub fn installed() -> Result<Option<Self>, SegmentationError> {
        let path = crate::paths::segmentation_model();
        if !path.exists() {
            return Ok(None);
        }
        Self::load(&path).map(Some)
    }

    /// The powerset class of every output frame of one 10 s window.
    fn classes(&self, samples: &[f32]) -> Result<Vec<usize>, SegmentationError> {
        let input = Tensor::from_shape(&[1, 1, WINDOW], samples)?;
        let outputs = self.plan.run(tvec!(input.into()))?;
        let tensor = outputs[0].to_plain_array_view::<f32>()?;
        let frames = tensor.shape()[1];
        let values = tensor
            .as_slice()
            .ok_or_else(|| SegmentationError("the model's output is not flat".into()))?;
        Ok(values
            .chunks_exact(CLASSES)
            .take(frames)
            .map(|row| {
                row.iter()
                    .enumerate()
                    .max_by(|a, b| a.1.total_cmp(b.1))
                    .map(|(class, _)| class)
                    .unwrap_or(0)
            })
            .collect())
    }

    /// Each frame of `pcm`: the Hamming-weighted mean voice count over the
    /// windows that hear it, and the local slots of the window that hears it best.
    fn frames(&self, pcm: &[i16]) -> Result<Vec<(f32, u8)>, SegmentationError> {
        let samples: Vec<f32> = pcm.iter().map(|&s| f32::from(s) / 32768.0).collect();
        let frames = pcm.len().div_ceil(FRAME);
        let mut chunks = Vec::new();
        for at in (0..pcm.len()).step_by(HOP) {
            let mut window = vec![0f32; WINDOW];
            let heard = &samples[at..samples.len().min(at + WINDOW)];
            window[..heard.len()].copy_from_slice(heard);
            let frames: Vec<Frame> = self
                .classes(&window)?
                .into_iter()
                .map(|class| Frame {
                    count: class_count(class),
                    slots: class_slots(class),
                })
                .collect();
            // The frame a window's first output sits on: the reference's
            // `int(i * window_shift / receptive_field_shift + 0.5)`.
            let base = (at as f64 / FRAME as f64).round() as usize;
            chunks.push((base, frames));
        }
        Ok(stitch(&chunks, frames))
    }
}

impl SpeechSegmenter for TractSegmenter {
    fn voices(&self, pcm: &[i16]) -> Result<Vec<Voices>, SegmentationError> {
        if pcm.is_empty() {
            return Ok(Vec::new());
        }
        let heard = self.frames(pcm)?;
        Ok(runs(&heard, pcm.len()))
    }
}

/// How many voices a powerset class holds.
fn class_count(class: usize) -> u8 {
    match class {
        0 => 0,
        1..=3 => 1,
        _ => 2,
    }
}

/// Which local speaker slots a powerset class holds, one bit each.
fn class_slots(class: usize) -> u8 {
    match class {
        0 => 0,
        1..=3 => 1 << (class - 1),
        4 => 0b011,
        5 => 0b101,
        _ => 0b110,
    }
}

fn count_of(mean: f32) -> u8 {
    if mean >= 1.5 {
        2
    } else if mean >= 0.5 {
        1
    } else {
        0
    }
}

/// The Hamming window of `n` weights, which gives a window's middle more say.
fn hamming(n: usize) -> impl Iterator<Item = f64> {
    (0..n).map(move |i| {
        let turns = std::f64::consts::TAU * i as f64 / (n.saturating_sub(1)).max(1) as f64;
        0.54 - 0.46 * turns.cos()
    })
}

/// The mean voice count of each frame over the chunks that hear it, weighted by
/// a Hamming window, and the slots of the chunk that hears it best.
fn stitch(chunks: &[(usize, Vec<Frame>)], frames: usize) -> Vec<(f32, u8)> {
    let mut summed = vec![0f64; frames];
    let mut weights = vec![0f64; frames];
    let mut slots = vec![0u8; frames];
    let mut best = vec![0f64; frames];
    for (base, chunk) in chunks {
        for (index, weight) in hamming(chunk.len()).enumerate() {
            let frame = base + index;
            if frame >= frames {
                break;
            }
            summed[frame] += f64::from(chunk[index].count) * weight;
            weights[frame] += weight;
            if weight > best[frame] {
                best[frame] = weight;
                slots[frame] = chunk[index].slots;
            }
        }
    }
    summed
        .iter()
        .zip(&weights)
        .zip(slots)
        .map(|((&sum, &weight), slots)| ((sum / weight.max(1e-12)) as f32, slots))
        .collect()
}

/// The runs of `values`, as (start, end, value), ends exclusive.
fn runs_of(values: &[u8]) -> Vec<(usize, usize, u8)> {
    let mut runs: Vec<(usize, usize, u8)> = Vec::new();
    for (index, &value) in values.iter().enumerate() {
        match runs.last_mut() {
            Some(last) if last.2 == value => last.1 = index + 1,
            _ => runs.push((index, index + 1, value)),
        }
    }
    runs
}

/// Fill silence gaps between speech shorter than [`MIN_GAP`] with the lower of
/// the neighbours' counts, drop speech runs shorter than [`MIN_SPEECH`], and
/// call overlap runs shorter than [`MIN_OVERLAP`] one speaker.
fn filtered(counts: &[u8]) -> Vec<u8> {
    let mut kept = counts.to_vec();
    for (start, end, value) in runs_of(counts) {
        if value != 0 || start == 0 || end == counts.len() {
            continue;
        }
        let before = counts[start - 1];
        let after = counts[end.min(counts.len() - 1)];
        if before > 0 && after > 0 && end - start < MIN_GAP {
            let fill = before.min(after);
            kept[start..end].fill(fill);
        }
    }
    for (start, end, value) in runs_of(&kept) {
        if value == 1 && end - start < MIN_SPEECH {
            kept[start..end].fill(0);
        }
    }
    for (start, end, value) in runs_of(&kept) {
        if value == 2 && end - start < MIN_OVERLAP {
            kept[start..end].fill(1);
        }
    }
    kept
}

/// The filtered runs of `heard`, in seconds over `samples`; a run carries the
/// slots of its middle frame.
fn runs(heard: &[(f32, u8)], samples: usize) -> Vec<Voices> {
    let counts: Vec<u8> = heard.iter().map(|&(mean, _)| count_of(mean)).collect();
    let kept = filtered(&counts);
    let at = |frame: usize| (frame * FRAME).min(samples) as f64 / f64::from(SAMPLE_RATE);
    runs_of(&kept)
        .into_iter()
        .map(|(start, end, count)| {
            let slots = heard[(start + end) / 2].1;
            Voices {
                start: at(start),
                end: at(end),
                count,
                slots: if count == 0 {
                    0
                } else if count == 1 && slots.count_ones() != 1 {
                    slots & slots.wrapping_neg()
                } else {
                    slots
                },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::paths;

    fn means_of(chunks: &[(usize, Vec<Frame>)], frames: usize) -> Vec<f32> {
        stitch(chunks, frames)
            .into_iter()
            .map(|(mean, _)| mean)
            .collect()
    }

    fn heard(count: u8, slots: u8, n: usize) -> Vec<Frame> {
        vec![Frame { count, slots }; n]
    }

    #[test]
    fn powerset_classes_are_their_speaker_count_and_slots() {
        let counts: Vec<u8> = (0..CLASSES).map(class_count).collect();
        assert_eq!(counts, [0, 1, 1, 1, 2, 2, 2]);
        let slots: Vec<u8> = (0..CLASSES).map(class_slots).collect();
        assert_eq!(slots, [0, 1, 2, 4, 3, 5, 6]);
        assert_eq!(count_of(0.49), 0);
        assert_eq!(count_of(0.5), 1);
        assert_eq!(count_of(1.49), 1);
        assert_eq!(count_of(1.5), 2);
    }

    #[test]
    fn windows_are_averaged_by_their_hamming_weight_at_the_edges() {
        // Two windows half a window apart: frame 0 is heard only by the first
        // window, at its very edge; the middle of the second only by it, at its
        // centre; the first frame of the second by both.
        let chunks = [(0, heard(1, 1, 589)), (296, heard(2, 3, 589))];
        let means = means_of(&chunks, 900);
        assert!((means[0] - 1.0).abs() < 1e-6, "{}", means[0]);
        assert!(means[590] > 1.99, "{}", means[590]);
        assert!(means[296] > 1.0 && means[296] < 2.0, "{}", means[296]);
        // The slots are those of the window that hears a frame best.
        let stitched = stitch(&chunks, 900);
        assert_eq!(stitched[0].1, 1);
        assert_eq!(stitched[590].1, 3);
        // One window alone is exactly its count everywhere it reaches.
        let one = means_of(&[(0, heard(2, 3, 589))], 100);
        assert!(one.iter().all(|&mean| (mean - 2.0).abs() < 1e-6));
    }

    #[test]
    fn a_hamming_window_of_one_frame() {
        let [weight]: [f64; 1] = hamming(1).collect::<Vec<_>>().try_into().unwrap();
        assert!((weight - 0.08).abs() < 1e-12, "{weight}");
    }

    #[test]
    fn short_runs_are_dropped_gaps_filled_and_brief_overlap_joined() {
        let mut counts = vec![0u8; 50];
        counts[5..25].fill(1);
        counts[25..28].fill(2); // brief overlap: one speaker
        counts[28..30].fill(1);
        counts[30..33].fill(0); // brief gap: filled
        counts[33..35].fill(1);
        counts[45..47].fill(1); // brief speech after a long pause: dropped
        let kept = filtered(&counts);
        assert_eq!(&kept[..5], &[0; 5]);
        assert_eq!(&kept[5..35], &[1; 30]);
        assert_eq!(&kept[35..], &[0; 15]);
        let heard: Vec<(f32, u8)> = counts.iter().map(|&count| (count as f32, 1u8)).collect();
        assert_eq!(
            runs(&heard, SAMPLE_RATE as usize),
            [
                Voices {
                    start: 0.0,
                    end: 5.0 * FRAME as f64 / f64::from(SAMPLE_RATE),
                    count: 0,
                    slots: 0
                },
                Voices {
                    start: 5.0 * FRAME as f64 / f64::from(SAMPLE_RATE),
                    end: 35.0 * FRAME as f64 / f64::from(SAMPLE_RATE),
                    count: 1,
                    slots: 1
                },
                Voices {
                    start: 35.0 * FRAME as f64 / f64::from(SAMPLE_RATE),
                    end: 50.0 * FRAME as f64 / f64::from(SAMPLE_RATE),
                    count: 0,
                    slots: 0
                }
            ]
        );
    }

    #[test]
    fn a_run_called_one_speaker_keeps_one_slot() {
        let mut heard: Vec<(f32, u8)> = vec![(1.0, 1); 10];
        heard.extend(vec![(2.0, 3); 4]);
        heard.extend(vec![(1.0, 2); 10]);
        let runs = runs(&heard, SAMPLE_RATE as usize);
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].count, runs[0].slots), (1, 1));
    }

    /// A stretch of TS3004a (AMI, CC BY 4.0) gives the classes of the pyannote
    /// segmentation through ONNX Runtime, the means and the runs.
    #[test]
    fn matches_the_pyannote_segmentation() {
        let model = paths::segmentation_model();
        let shown = model.display();
        assert!(
            model.exists(),
            "run `mise run setup` first: {shown} is missing"
        );
        let bytes = include_bytes!("../../tests/fixtures/segmentation-clips.s16");
        let samples: Vec<i16> = bytes
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]]))
            .collect();
        let reference: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/segmentation-reference.json"
        ))
        .unwrap();
        let segmenter = TractSegmenter::load(&model).unwrap();
        let floats: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
        let mut chunks = Vec::new();
        for (index, expected) in reference["chunks"].as_array().unwrap().iter().enumerate() {
            let mut window = vec![0f32; WINDOW];
            let at = index * HOP;
            let heard = &floats[at..floats.len().min(at + WINDOW)];
            window[..heard.len()].copy_from_slice(heard);
            let classes = segmenter.classes(&window).unwrap();
            let expected: Vec<usize> = expected
                .as_array()
                .unwrap()
                .iter()
                .map(|class| class.as_u64().unwrap() as usize)
                .collect();
            assert_eq!(classes, expected, "chunk {index}");
            let frames: Vec<Frame> = classes
                .into_iter()
                .map(|class| Frame {
                    count: class_count(class),
                    slots: class_slots(class),
                })
                .collect();
            let base = (at as f64 / FRAME as f64).round() as usize;
            chunks.push((base, frames));
        }
        let frames = samples.len().div_ceil(FRAME);
        let stitched = stitch(&chunks, frames);
        for (index, expected) in reference["means"].as_array().unwrap().iter().enumerate() {
            let expected = expected.as_f64().unwrap() as f32;
            assert!(
                (stitched[index].0 - expected).abs() < 1e-4,
                "frame {index}: rust {} python {expected}",
                stitched[index].0
            );
        }
        let expected: Vec<Voices> = reference["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|run| {
                let run = run.as_array().unwrap();
                Voices {
                    start: run[0].as_f64().unwrap(),
                    end: run[1].as_f64().unwrap(),
                    count: run[2].as_u64().unwrap() as u8,
                    slots: run[3].as_u64().unwrap() as u8,
                }
            })
            .collect();
        assert_eq!(segmenter.voices(&samples).unwrap(), expected);
    }

    #[test]
    fn a_file_that_is_not_a_model_is_an_error() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "not onnx").unwrap();
        let error = TractSegmenter::load(file.path())
            .err()
            .expect("not a model");
        assert!(error.to_string().len() > 1, "{error}");
    }

    #[test]
    fn no_audio_has_no_voices() {
        let model = paths::segmentation_model();
        if !model.exists() {
            return;
        }
        let segmenter = TractSegmenter::load(&model).unwrap();
        assert_eq!(segmenter.voices(&[]).unwrap(), []);
    }
}
