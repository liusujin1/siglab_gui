use super::Snapshot;
use num_complex::Complex64;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Weak,
};
use vna_core::{dsp, filter, time_pair, Dataset};
use vna_core::transfer_coherence::{Profile, Source};
use vna_formats::project::AnalysisChannelKey;

#[derive(Clone)]
struct Channel {
    key: AnalysisChannelKey,
    source: Weak<Dataset>,
    index: usize,
    start: usize,
    end: usize,
    factor: f64,
}

#[derive(Clone)]
struct RecordingPair(super::DatasetEntry);

impl PartialEq for RecordingPair {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0.dataset, &other.0.dataset)
            && self.0.source == other.0.source
            && self.0.options == other.0.options
    }
}

impl PartialEq for Channel {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && Weak::ptr_eq(&self.source, &other.source)
            && self.start == other.start
            && self.end == other.end
            && self.factor == other.factor
    }
}

impl Channel {
    fn samples<'a>(&self, source: &'a Dataset) -> (&'a [f64], Vec<f64>, f64) {
        let rate = source.sample_rate;
        let origin = source.time_origin_seconds();
        let time = (self.start..self.end)
            .map(|index| origin + index as f64 / rate)
            .collect();
        (&source.values[self.index][self.start..self.end], time, rate)
    }
}

#[derive(Clone, PartialEq)]
pub struct SelectedTransferInput {
    channels: [Channel; 2],
    filter: filter::FilterConfig,
    block_size: usize,
    recording: Option<RecordingPair>,
}

pub struct SelectedTransferSpectrum {
    pub keys: [AnalysisChannelKey; 2],
    pub frequencies: Vec<f64>,
    pub values: Vec<Complex64>,
    pub(crate) coherence: Option<Profile>,
}

pub(super) struct SelectedTransfer {
    pub input: SelectedTransferInput,
    pub spectrum: Option<SelectedTransferSpectrum>,
}

impl Snapshot {
    pub fn selected_transfer_input(
        &self,
        keys: &[AnalysisChannelKey],
    ) -> Option<SelectedTransferInput> {
        self.time_pair_input(keys, false)
    }

    pub(crate) fn time_pair_input(
        &self,
        keys: &[AnalysisChannelKey],
        include_archived: bool,
    ) -> Option<SelectedTransferInput> {
        let [first, second] = keys else {
            return None;
        };
        let resolve = |key: &AnalysisChannelKey| {
            let (dataset_index, entry) = self
                .datasets
                .iter()
                .enumerate()
                .find(|(_, entry)| entry.id == key.dataset)?;
            if !include_archived && self.has_archived_transfer(entry) {
                return None;
            }
            let index = entry
                .dataset
                .channel_names
                .iter()
                .position(|name| *name == key.channel)?;
            let values = entry.dataset.values.get(index)?;
            let start = entry.options.sample_start.min(values.len());
            let end = entry
                .options
                .sample_end
                .unwrap_or(values.len())
                .min(values.len());
            if end.saturating_sub(start) < 2 {
                return None;
            }
            let factor = entry.options.editable_calibrations(&entry.dataset).ok()?
                .get(index)
                .map_or(1., |calibration| calibration.factor);
            let channel = Channel {
                key: key.clone(),
                source: Arc::downgrade(&entry.dataset),
                index,
                start,
                end,
                factor: if factor == 0. { 1. } else { factor },
            };
            Some(((dataset_index, index), channel, entry))
        };
        let mut ordered = [resolve(first)?, resolve(second)?];
        ordered.sort_by_key(|(order, _, _)| *order);
        let [(_, reference, reference_entry), (_, response, response_entry)] = ordered;
        let reference_recording = reference_entry.requires_recording_spectra(&reference_entry.options);
        let response_recording = response_entry.requires_recording_spectra(&response_entry.options);
        if (reference_recording || response_recording) && reference_entry.id != response_entry.id {
            return None;
        }
        let options = &reference_entry.options;
        Some(SelectedTransferInput {
            channels: [reference, response],
            filter: options.filter.clone(),
            block_size: options.block_size,
            recording: reference_recording.then(|| RecordingPair(reference_entry.clone())),
        })
    }

    pub fn has_archived_transfer(&self, entry: &super::DatasetEntry) -> bool {
        self.workspace.curves.iter().any(|curve| {
            curve.trace == vna_core::traces::TraceKind::Frf && entry.owns_archive_curve(curve)
        })
    }

    pub fn selected_transfer(
        &self,
        input: &SelectedTransferInput,
    ) -> Option<Option<&SelectedTransferSpectrum>> {
        self.selected_transfer
            .as_ref()
            .filter(|result| result.input == *input)
            .map(|result| result.spectrum.as_ref())
    }
}

fn filtered(values: Vec<f64>, rate: f64, config: &filter::FilterConfig) -> (Vec<f64>, usize) {
    let mut config = config.clone();
    let valid_cutoff = |cutoff: f64| cutoff.is_finite() && cutoff > 0. && cutoff < rate / 2.;
    config.lowpass_enabled &= valid_cutoff(config.lowpass_hz);
    config.highpass_enabled &= valid_cutoff(config.highpass_hz);
    if config.lowpass_enabled && config.highpass_enabled && config.highpass_hz >= config.lowpass_hz
    {
        return (values, 0);
    }
    match filter::apply(&values, rate, &config) {
        Ok(output) => (output.values, output.trim_samples),
        Err(_) => (values, 0),
    }
}

pub(super) fn calculate(
    input: &SelectedTransferInput,
    cancel: &AtomicBool,
) -> Option<SelectedTransferSpectrum> {
    calculate_inner(input, cancel, false)
}

pub(crate) fn workspace_time_transfer(
    input: &SelectedTransferInput,
    cancel: &AtomicBool,
) -> Option<SelectedTransferSpectrum> {
    calculate_inner(input, cancel, true)
}

fn estimate(
    input: &SelectedTransferInput,
    cancel: &AtomicBool,
) -> Option<dsp::Welch> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let [reference, response] = &input.channels;
    if let Some(RecordingPair(entry)) = &input.recording {
        use vna_core::analysis::SpectralMethod;
        let mut options = entry.options.clone();
        options.method = SpectralMethod::Workbench;
        options.reference_channel = reference.index;
        options.correlations = false;
        let mut calibrated = options.editable_calibrations(&entry.dataset).ok()?;
        let mut changed = false;
        for index in [reference.index, response.index] {
            let calibration = calibrated.get_mut(index)?;
            if calibration.factor == 0. {
                calibration.factor = 1.;
                changed = true;
            }
        }
        if changed {
            options.calibrations = calibrated;
        }
        let computed;
        let analysis = match entry.analysis.as_deref() {
            Some(current) if current.recording_spectrum.is_some() && current.options == options => current,
            _ => {
                computed = crate::runtime::recording_analysis(entry, &options, cancel).ok()?;
                &computed
            }
        };
        let data = &analysis.channels[response.index];
        let scale = |index: usize| vna_core::units::physical(&analysis.channels[index].calibration_unit).scale;
        let ratio = scale(reference.index) / scale(response.index);
        return Some(dsp::Welch {
            frequencies: analysis.frequencies.clone(),
            reference_psd: analysis.channels[reference.index].psd.clone(),
            response_psd: data.psd.clone(),
            cross_psd: data.cross_psd.clone(),
            frf: data.frf.iter().map(|value| value * ratio).collect(),
            coherence: data.coherence.clone(),
        });
    }
    let ref_source = reference.source.upgrade()?;
    let resp_source = response.source.upgrade()?;
    let (ref_values, ref_time, ref_rate) = reference.samples(&ref_source);
    let (resp_values, resp_time, resp_rate) = response.samples(&resp_source);
    let pair = time_pair::align(
        (&ref_time, ref_values, ref_rate),
        (&resp_time, resp_values, resp_rate),
    )?;
    drop((ref_time, resp_time));
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let (ref_values, ref_trim) = filtered(pair.reference, pair.rate, &input.filter);
    let (resp_values, resp_trim) = filtered(pair.response, pair.rate, &input.filter);
    let trim = ref_trim.max(resp_trim);
    let slice = |len| {
        if len > 2 * trim {
            trim..len - trim
        } else {
            0..len
        }
    };
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let result = dsp::welch(
        &ref_values[slice(ref_values.len())],
        &resp_values[slice(resp_values.len())],
        pair.rate,
        input.block_size,
        0.,
        dsp::Window::HannPeriodic,
        true,
    )
    .ok()?;
    (!cancel.load(Ordering::Relaxed)).then_some(result)
}

fn welch_coherence(spectrum: &dsp::Welch) -> Option<Profile> {
    let samples = spectrum.frequencies.iter().copied().zip(spectrum.coherence.iter().copied())
        .filter(|(f, value)| f.is_finite() && *f > 0. && value.is_finite());
    (samples.clone().take(2).count() == 2).then(|| Profile::from_samples(Source::Welch, samples))
}

pub(crate) fn workspace_pair_coherence(input: &SelectedTransferInput, cancel: &AtomicBool) -> Option<Profile> {
    welch_coherence(&estimate(input, cancel)?)
}

fn calculate_inner(
    input: &SelectedTransferInput,
    cancel: &AtomicBool,
    preserve_zero: bool,
) -> Option<SelectedTransferSpectrum> {
    let estimate = estimate(input, cancel)?;
    let [reference, response] = &input.channels;
    let coherence = preserve_zero.then(|| welch_coherence(&estimate)).flatten();
    let gain = if input.recording.is_some() { 1. } else { response.factor / reference.factor };
    let (frequencies, values): (Vec<_>, Vec<_>) = estimate
        .frequencies
        .into_iter()
        .zip(estimate.frf)
        .filter_map(|(freq, sample)| {
            let sample = sample * gain;
            let magnitude = sample.norm();
            (freq.is_finite()
                && freq > 0.
                && magnitude.is_finite()
                && (preserve_zero || magnitude > 0.))
                .then_some((freq, sample))
        })
        .unzip();
    (frequencies.len() >= 2 && !cancel.load(Ordering::Relaxed)).then(|| SelectedTransferSpectrum {
        keys: [reference.key.clone(), response.key.clone()],
        frequencies,
        values,
        coherence,
    })
}
