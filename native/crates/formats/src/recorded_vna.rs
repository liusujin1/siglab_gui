//! Original VNA spectra and settings, separate from the editable workspace.
use super::{legacy_vna::{numeric, object_rows, scalar, structure}, mat::MatValue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use vna_core::{Dataset, Error, Result, SessionConfig};

const MAX_CHANNELS: usize = 256;
const MAX_VALUES: usize = 16_000_000;
pub(crate) const MODAL_RAW_TIME: &str = "modal_raw_time";

// JSON cannot represent nonfinite bins. IEEE bits retain gaps, signed zero,
// and complex phase without round-trip error or a change of engineering units.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Bins {
    real: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    imaginary: Vec<u64>,
}

impl Bins {
    fn read(value: Option<&MatValue>) -> Self {
        match value {
            Some(MatValue::Numeric { real, imaginary, .. }) => Self {
                real: real.iter().map(|v| v.to_bits()).collect(),
                imaginary: imaginary.iter().map(|v| v.to_bits()).collect(),
            },
            _ => Self::default(),
        }
    }

    fn mat(&self) -> MatValue {
        if self.real.is_empty() { return MatValue::Empty; }
        MatValue::Numeric {
            dims: vec![self.real.len(), 1],
            real: self.real.iter().copied().map(f64::from_bits).collect(),
            imaginary: self.imaginary.iter().copied().map(f64::from_bits).collect(),
        }
    }

    fn validate(&self, total: &mut usize) -> bool {
        *total = total.saturating_add(self.real.len()).saturating_add(self.imaginary.len());
        *total <= MAX_VALUES && (self.imaginary.is_empty() || self.real.len() == self.imaginary.len())
    }
}

const SINGLE_FIELDS: [&str; 3] = ["fft", "aspec", "acor"];
const PAIR_FIELDS: [&str; 5] = ["xfer", "coh", "cspec", "ccor", "imp"];
const DIALOG_FIELDS: &[&str] = &[
    "num_io", "SampleRate", "CenterFreq", "vdlg1_s1", "vdlg1_s2", "ChanStat", "ChanLabel", "EULabel",
    "hdlg1_s1", "hdlg2_s1", "vdlg2_s1", "exdlg2_s1",
    "PythonVNAAcquisition_json", "PythonVNADcRemoval_json",
];
const CHANNEL_FIELDS: &[&str] = &[
    "label", "eu_string", "fs_val", "db_ref", "euscale_fac", "eu_on_off", "eu_val", "a_r_flag",
];
const DISPLAY_UNIT_FIELDS: &[&str] = &["val", "str"];
const MAX_SETTINGS_SIZE: usize = 1024 * 1024;
type Single = [Bins; SINGLE_FIELDS.len()];
type Cross = [Bins; PAIR_FIELDS.len()];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Setting {
    Numbers { dims: [usize; 2], bits: Vec<u64> },
    Text(String),
    TextRows(Vec<String>),
    Empty,
}

impl Setting {
    fn read(value: &MatValue) -> Option<Self> {
        let setting = match value {
            MatValue::Numeric { dims, real, imaginary } if imaginary.is_empty()
                && real.len() <= MAX_SETTINGS_SIZE / 8 =>
                Self::Numbers { dims: dims.as_slice().try_into().ok()?, bits: real.iter().map(|v| v.to_bits()).collect() },
            MatValue::Text(value) if value.len() <= MAX_SETTINGS_SIZE => Self::Text(value.clone()),
            MatValue::TextRows(rows) if rows.iter().map(String::len).sum::<usize>() <= MAX_SETTINGS_SIZE =>
                Self::TextRows(rows.clone()),
            MatValue::Empty => Self::Empty,
            _ => return None,
        };
        setting.size().filter(|size| *size <= MAX_SETTINGS_SIZE).map(|_| setting)
    }

    fn size(&self) -> Option<usize> {
        match self {
            Self::Numbers { dims: [rows, columns], bits } =>
                (rows.checked_mul(*columns)? == bits.len() && *rows <= MAX_SETTINGS_SIZE
                    && *columns <= MAX_SETTINGS_SIZE).then(|| bits.len().saturating_mul(8)),
            Self::Text(value) => Some(value.len()),
            Self::TextRows(rows) => {
                let width = rows.iter().map(String::len).max().unwrap_or(0);
                rows.len().checked_mul(width.max(1))
            }
            Self::Empty => Some(0),
        }
    }

    fn mat(&self) -> MatValue {
        match self {
            Self::Numbers { dims, bits } => MatValue::Numeric {
                dims: dims.to_vec(), real: bits.iter().copied().map(f64::from_bits).collect(), imaginary: vec![],
            },
            Self::Text(value) => MatValue::Text(value.clone()),
            Self::TextRows(rows) => MatValue::TextRows(rows.clone()),
            Self::Empty => MatValue::Empty,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RecordedSettings {
    dialogs: BTreeMap<String, Setting>,
    channels: Vec<BTreeMap<String, Setting>>,
}

fn collect_settings(fields: &BTreeMap<String, MatValue>, names: &[&str]) -> BTreeMap<String, Setting> {
    names.iter().filter_map(|&name| Some((name.into(), Setting::read(fields.get(name)?)?))).collect()
}

impl RecordedSettings {
    fn size(&self, count: usize) -> Option<usize> {
        if self.channels.len() > count { return None; }
        self.dialogs.iter().map(|(key, value)| (DIALOG_FIELDS, key, value)).chain(
            self.channels.iter().flat_map(|row| row.iter().map(|(key, value)| (CHANNEL_FIELDS, key, value)))
        ).try_fold(0usize, |size, (keys, key, value)| {
            if !keys.contains(&key.as_str()) { return None; }
            size.checked_add(value.size()?).filter(|size| *size <= MAX_SETTINGS_SIZE)
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Reference {
    slot: usize,
    responses: Vec<(usize, Cross)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordedSpectra {
    rate: f64,
    channels: Vec<String>,
    slots: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sampled_channels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time_axis: Option<Bins>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    modal_samples: BTreeMap<usize, Bins>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel_list: Option<Bins>,
    frequencies: Bins,
    rbw: Option<f64>,
    window: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    zero_padding: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_correction: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    display_units: BTreeMap<String, Setting>,
    averages: Option<f64>,
    processing_options: Bins,
    singles: Vec<Single>,
    references: Vec<Reference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<RecordedSettings>,
}

impl RecordedSpectra {
    pub(crate) fn read(variables: &BTreeMap<String, MatValue>, slm: &MatValue, dataset: &Dataset, sampled: &[String]) -> Result<Self> {
        let rows = object_rows(slm.field("scmeas"));
        let mut singles: Vec<_> = rows.iter().take(MAX_CHANNELS)
            .map(|row| SINGLE_FIELDS.map(|field| Bins::read(row.and_then(|row| row.get(field))))).collect();
        let slots: Vec<usize> = serde_json::from_value(dataset.metadata["legacy_channel_indices"].clone())?;
        let count = scalar(variables.get("num_io")).map_or(singles.len(), |v| v as usize)
            .max(slots.last().copied().unwrap_or(0) + 1).min(MAX_CHANNELS);
        singles.resize_with(count, Default::default);
        let mut references = Vec::new();
        let slot = |value: f64| (value.is_finite() && value.fract() == 0. && value >= 1. && value <= count as f64)
            .then(|| value as usize - 1);
        if let (Some(state), Some(matrix)) = (slm.field("xcstate"), slm.field("xcmeas")) {
            let dims = match matrix {
                MatValue::Cell { dims, .. } | MatValue::Struct { dims, .. } => dims.as_slice(),
                _ => &[],
            };
            if let [rows, columns] = dims {
                let entries = object_rows(Some(matrix));
                let lists = object_rows(state.field("resp"));
                let refc = state.field("refc").map_or(&[][..], MatValue::numbers);
                let mut seen = BTreeSet::new();
                for (row, &source) in refc.iter().take(*rows).enumerate() {
                    let Some(source) = slot(source).filter(|source| seen.insert(*source)) else { continue; };
                    let numbers = lists.get(row).copied().flatten().and_then(|response| response.get("r"))
                        .map_or(&[][..], MatValue::numbers);
                    let mut responses = Vec::new();
                    let mut targets = BTreeSet::new();
                    for target in numbers.iter().copied().filter_map(slot).filter(|&index| index < *columns) {
                        if !targets.insert(target) { continue; }
                        let entry = entries.get(row + target * rows).copied().flatten();
                        responses.push((target, PAIR_FIELDS.map(|field|
                            Bins::read(entry.and_then(|entry| entry.get(field))))));
                    }
                    references.push(Reference { slot: source, responses });
                }
            }
        }
        let time_axis = Bins::read(slm.field("tdxvec"));
        let modal_samples = rows.iter().enumerate().filter_map(|(slot, row)| {
            let values = row.and_then(|fields| fields.get(MODAL_RAW_TIME))?;
            Some((slot, Bins::read(Some(values))))
        }).collect();
        let spectra = Self {
            rate: dataset.sample_rate, channels: dataset.channel_names.clone(), slots,
            sampled_channels: (!sampled.is_empty() && sampled != dataset.channel_names).then(|| sampled.to_vec()),
            time_axis: (!time_axis.real.is_empty()).then_some(time_axis),
            modal_samples,
            channel_list: slm.field("clist").map(|value| Bins::read(Some(value))),
            frequencies: Bins::read(slm.field("fdxvec")), rbw: scalar(slm.field("rbw")),
            window: scalar(slm.field("winsel")), averages: scalar(slm.field("navg")),
            zero_padding: scalar(slm.field("zpad")),
            window_correction: scalar(slm.field("wincor")),
            display_units: object_rows(slm.field("units")).into_iter().next().flatten()
                .map_or_else(BTreeMap::new, |row| collect_settings(row, DISPLAY_UNIT_FIELDS)),
            processing_options: Bins::read(variables.get("vdlg2_s1")),
            singles, references,
            settings: Some(RecordedSettings {
                dialogs: collect_settings(variables, DIALOG_FIELDS),
                channels: rows.into_iter().take(count).map(|row| row
                    .map_or_else(BTreeMap::new, |row| collect_settings(row, CHANNEL_FIELDS))).collect(),
            }),
        };
        spectra.validate(spectra.sampled_channel_names(), dataset.sample_rate)?;
        Ok(spectra)
    }

    pub(crate) fn validate(&self, channels: &[String], sample_rate: f64) -> Result<()> {
        let mut total = 0;
        let mut seen = BTreeSet::new();
        let count = self.singles.len();
        let sampled = self.sampled_channel_names();
        let mut catalog = self.channels.iter();
        if self.rate != sample_rate || sampled != channels || self.slots.len() != self.channels.len()
            || self.channels.iter().any(String::is_empty)
            || self.channels.iter().collect::<BTreeSet<_>>().len() != self.channels.len()
            || sampled.iter().any(|name| !catalog.any(|candidate| candidate == name))
            || self.sampled_channels.as_ref().is_some_and(Vec::is_empty)
            || count == 0 || count > MAX_CHANNELS || self.slots.iter().any(|&slot| slot >= count)
            || self.slots.windows(2).any(|pair| pair[0] >= pair[1])
            || self.references.len() > count || self.references.iter().any(|entry| {
                let mut targets = BTreeSet::new();
                entry.slot >= count || !seen.insert(entry.slot) || entry.responses.len() > count
                    || entry.responses.iter().any(|(slot, _)| *slot >= count || !targets.insert(*slot))
            }) || [self.rbw, self.window, self.averages, self.window_correction]
                .into_iter().flatten().any(|value| !value.is_finite())
            || self.display_units.iter().any(|(name, value)| {
                !DISPLAY_UNIT_FIELDS.contains(&name.as_str()) || value.size().map_or(true, |size| size > MAX_SETTINGS_SIZE)
            })
            || self.settings.as_ref().is_some_and(|settings| settings.size(count).is_none())
            || self.time_axis.as_ref().is_some_and(|axis| !axis.validate(&mut total))
            || self.modal_samples.iter().any(|(slot, bins)| {
                *slot >= count || !bins.imaginary.is_empty() || !bins.validate(&mut total)
            })
            || self.channel_list.as_ref().is_some_and(|list| !list.validate(&mut total))
            || !self.frequencies.validate(&mut total) || !self.processing_options.validate(&mut total)
            || self.singles.iter().flatten().chain(self.references.iter()
                .flat_map(|entry| entry.responses.iter().flat_map(|(_, bins)| bins))).any(|bins| !bins.validate(&mut total)) {
            return Err(Error::Invalid("原始 VNA 频谱与时程通道不一致或超出大小限制".into()));
        }
        Ok(())
    }

    pub fn bin_values(&self) -> usize {
        self.time_axis.iter().chain(self.channel_list.iter()).chain([&self.frequencies, &self.processing_options])
            .chain(self.modal_samples.values())
            .chain(self.singles.iter().flatten())
            .chain(self.references.iter().flat_map(|entry| entry.responses.iter().flat_map(|(_, bins)| bins)))
            .map(|bins| bins.real.len().saturating_add(bins.imaginary.len()))
            .fold(0, usize::saturating_add).saturating_add(self.settings.as_ref()
                .and_then(|settings| settings.size(self.singles.len())).unwrap_or(0).div_ceil(8))
    }

    fn sampled_channel_names(&self) -> &[String] {
        self.sampled_channels.as_deref().unwrap_or(&self.channels)
    }

    pub fn channel_names(&self) -> &[String] { &self.channels }

    pub fn channel_number(&self, index: usize) -> Option<usize> {
        self.slots.get(index).map(|slot| slot + 1)
    }

    pub(crate) fn modal_axes(&self) -> (MatValue, MatValue) {
        (
            self.time_axis.as_ref().map_or(MatValue::Empty, Bins::mat),
            self.frequencies.mat(),
        )
    }

    pub(crate) fn modal_raw_samples(&self, slot: usize) -> Option<MatValue> {
        self.modal_samples.get(&slot).map(Bins::mat)
    }

    pub(crate) fn has_modal_samples(&self) -> bool {
        !self.modal_samples.is_empty()
    }

    pub(crate) fn modal_calibration(&self, slot: usize) -> Option<vna_core::analysis::Calibration> {
        let row = self.settings.as_ref()?.channels.get(slot)?;
        let unit = row.get("eu_string").map(Setting::mat);
        let factor = row.get("euscale_fac").map(Setting::mat);
        Some(vna_core::analysis::Calibration {
            unit: unit.as_ref().map(MatValue::text).unwrap_or("").to_owned(),
            factor: scalar(factor.as_ref()).filter(|factor| *factor != 0.).unwrap_or(1.),
        })
    }

    pub(crate) fn modal_arrays(
        &self,
    ) -> impl Iterator<Item = (&'static str, usize, Option<usize>, MatValue)> + '_ {
        let autospectra = self.singles.iter().enumerate().map(|(slot, bins)| {
            ("autospectrum", slot, None, &bins[1])
        });
        let pairs = self.references.iter().flat_map(|entry| {
            entry.responses.iter().flat_map(move |(slot, bins)| {
                ["frf", "coherence", "cross_spectra"]
                    .into_iter()
                    .zip(bins)
                    .map(move |(field, bins)| (field, entry.slot, Some(*slot), bins))
            })
        });
        autospectra.chain(pairs)
            .filter(|(_, _, _, bins)| !bins.real.is_empty())
            .map(|(field, left, right, bins)| (field, left, right, bins.mat()))
    }

    pub fn modal_autospectrum(&self, channel: usize) -> Option<(Vec<f64>, Vec<Option<num_complex::Complex64>>)> {
        let bins = self.singles.get(channel.checked_sub(1)?)?.get(1)?;
        self.modal_spectrum(bins)
    }

    pub fn modal_transfer(&self, reference: usize, response: usize) -> Option<(Vec<f64>, Vec<Option<num_complex::Complex64>>)> {
        let reference = reference.checked_sub(1)?;
        let response = response.checked_sub(1)?;
        let pair = self.references.iter().find(|entry| entry.slot == reference)?;
        let (_, bins) = pair.responses.iter().find(|(slot, _)| *slot == response)?;
        self.modal_spectrum(&bins[0])
    }

    fn modal_spectrum(&self, bins: &Bins) -> Option<(Vec<f64>, Vec<Option<num_complex::Complex64>>)> {
        let count = bins.real.len().min(self.frequencies.real.len());
        if count == 0 { return None; }
        let frequency: Vec<_> = self.frequencies.real[..count].iter().copied().map(f64::from_bits).collect();
        if frequency.iter().any(|value| !value.is_finite()) || frequency.windows(2).any(|pair| pair[0] >= pair[1]) {
            return None;
        }
        let values = bins.real[..count].iter().enumerate().map(|(index, &bits)| {
            let value = num_complex::Complex64::new(f64::from_bits(bits),
                bins.imaginary.get(index).copied().map_or(0., f64::from_bits));
            (value.re.is_finite() && value.im.is_finite()).then_some(value)
        }).collect();
        Some((frequency, values))
    }

    pub(super) fn sample_rate(&self) -> f64 { self.rate }

    pub fn average_count(&self) -> usize { self.averages.unwrap_or(0.) as usize }

    pub(crate) fn has_spectra(&self) -> bool {
        self.singles.iter().flatten().chain(self.references.iter()
            .flat_map(|entry| entry.responses.iter().flat_map(|(_, bins)| bins)))
            .any(|bins| !bins.real.is_empty())
    }

    pub(super) fn export_session(&self, session: &SessionConfig) -> Result<SessionConfig> {
        self.validate(self.sampled_channel_names(), session.acquisition.sample_rate)?;
        let mut expanded = session.clone();
        expanded.ai_channels.clear();
        let mut slots = self.slots.iter().copied().zip(&self.channels).peekable();
        for index in 0..self.singles.len() {
            if slots.peek().is_some_and(|(slot, _)| *slot == index) {
                let (_, name) = slots.next().unwrap();
                let channel = session.ai_channels.iter().find(|channel| channel.enabled && channel.name == *name);
                if channel.is_none() && self.sampled_channel_names().contains(name) {
                    return Err(Error::Invalid("原始 VNA 通道已不在导出配置中".into()));
                }
                expanded.ai_channels.push(channel.cloned().unwrap_or_else(|| vna_core::ChannelConfig {
                    name: name.clone(), ..Default::default()
                }));
            } else {
                let mut name = format!("__vna_empty_{index}");
                while self.channels.contains(&name) { name.push('_'); }
                expanded.ai_channels.push(vna_core::ChannelConfig { name, enabled: false, ..Default::default() });
            }
        }
        if let Some(reference) = self.references.first().filter(|entry| expanded.ai_channels[entry.slot].enabled) {
            expanded.acquisition.reference_channel.clone_from(&expanded.ai_channels[reference.slot].name);
        }
        Ok(expanded)
    }

    pub(super) fn restore_fields(&self, row: &mut BTreeMap<String, MatValue>) -> Option<MatValue> {
        let single = row.get_mut("scmeas").expect("VNA writer creates channel rows");
        let MatValue::Struct { values, .. } = single else { unreachable!() };
        for (fields, spectra) in values.iter_mut().zip(&self.singles) {
            fields.extend(SINGLE_FIELDS.into_iter().zip(spectra).map(|(name, data)| (name.into(), data.mat())));
        }
        if let Some(settings) = &self.settings {
            for (index, fields) in values.iter_mut().enumerate() {
                for name in CHANNEL_FIELDS { fields.remove(*name); }
                if let Some(channel) = settings.channels.get(index) {
                    fields.extend(channel.iter().map(|(name, value)| (name.clone(), value.mat())));
                }
            }
        }
        if let Some(axis) = &self.time_axis { row.insert("tdxvec".into(), axis.mat()); }
        if let Some(list) = &self.channel_list {
            row.insert("clist".into(), list.mat());
        } else {
            row.remove("clist");
        }
        row.insert("fdxvec".into(), self.frequencies.mat());
        for (field, value) in [("rbw", self.rbw), ("winsel", self.window), ("navg", self.averages)] {
            row.insert(field.into(), value.map_or(MatValue::Empty, |v| numeric(vec![v])));
        }
        if let Some(value) = self.window_correction {
            row.insert("wincor".into(), numeric(vec![value]));
        }
        row.remove("zpad");
        if let Some(value) = self.zero_padding {
            row.insert("zpad".into(), numeric(vec![value]));
        }
        if !self.display_units.is_empty() {
            let units = self.display_units.iter().map(|(name, value)| (name.clone(), value.mat())).collect();
            row.insert("units".into(), structure(1, 1, vec![units]));
        }
        let count = self.singles.len();
        let rows = self.references.len();
        let references: Vec<_> = self.references.iter().map(|entry| (entry.slot + 1) as f64).collect();
        let responses = self.references.iter().map(|entry| [("r".into(),
            numeric(entry.responses.iter().map(|(index, _)| (index + 1) as f64).collect()))].into()).collect();
        let clist = numeric((1..=count).map(|index| index as f64).collect());
        row.insert("xcstate".into(), structure(1, 1, vec![[
            ("refc".into(), numeric(references)), ("clist".into(), clist),
            ("resp".into(), if rows == 0 { MatValue::Empty } else { structure(1, rows, responses) }),
        ].into()]));
        let mut pairs = Vec::with_capacity(rows * count);
        let mut lookup = vec![None; rows * count];
        for (row, entry) in self.references.iter().enumerate() {
            for (column, bins) in &entry.responses { lookup[row + column * rows] = Some(bins); }
        }
        for bins in lookup {
            pairs.push(PAIR_FIELDS.into_iter().enumerate().map(|(index, field)| {
                (field.into(), bins.map_or(MatValue::Empty, |bins| bins[index].mat()))
            }).collect());
        }
        row.insert("xcmeas".into(), if rows == 0 { MatValue::Empty } else { structure(rows, count, pairs) });
        (!self.processing_options.real.is_empty()).then(|| {
            // Historical files and the Python reader expect this parameter vector as a row.
            let mut value = self.processing_options.mat();
            if let MatValue::Numeric { dims, .. } = &mut value { dims.swap(0, 1); }
            value
        })
    }

    pub(super) fn restore_dialogs(&self, variables: &mut BTreeMap<String, MatValue>) {
        let Some(settings) = &self.settings else { return };
        // A historical export retains its original calibration fallbacks.
        for name in ["SampleRate", "vdlg1_s1", "PythonVNAAcquisition_json", "PythonVNADcRemoval_json"] {
            variables.remove(name);
        }
        for (name, value) in &settings.dialogs {
            let value = value.mat();
            if name != "num_io" || scalar(Some(&value)) == Some(self.singles.len() as f64) {
                variables.insert(name.clone(), value);
            }
        }
    }
}
