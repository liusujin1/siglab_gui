use super::{Input,Measurement,Mode};
use crate::{Error,Result};
use nalgebra::{Rotation3,Vector3};
use num_complex::Complex64;
use serde::{Deserialize,Serialize};
use std::{collections::{BTreeSet,HashMap},f64::consts::PI};

#[path = "preview_bins.rs"]
mod preview_bins;
pub use preview_bins::nearest_spectrum_bin;

pub struct PreviewSpectrum<'a> {
    pub point: &'a str,
    pub coordinates: [f64; 3],
    pub axis: usize,
    pub factor: f64,
    pub force_factor: f64,
    pub frequency: &'a [f64],
    pub values: &'a [Option<Complex64>],
    pub coherence: &'a [Option<f64>],
    pub reference: Option<(&'a str, &'a str)>,
    pub autospectrum: bool,
    pub shared_phase_reference: Option<&'a str>,
}

impl<'a> From<&'a Measurement> for PreviewSpectrum<'a> {
    fn from(measurement: &'a Measurement) -> Self {
        Self {
            point: &measurement.point, coordinates: measurement.coordinates, axis: measurement.axis,
            factor: measurement.response_factor, force_factor: measurement.force_factor,
            frequency: &measurement.frequency_hz, values: &measurement.values, coherence: &measurement.coherence,
            reference: Some((&measurement.file_name, &measurement.force_key)), autospectrum: false, shared_phase_reference: None,
        }
    }
}

pub struct PreviewPointRow<'a> {
    pub point: &'a str,
    pub coordinates: Option<[f64; 3]>,
    pub expected: [bool; 3],
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PreviewQuality {
    pub missing_directions: Vec<String>,
    pub amplitude_only: bool,
}

impl PreviewQuality {
    pub fn is_empty(&self) -> bool {
        self.missing_directions.is_empty() && !self.amplitude_only
    }
}

fn fill_zero_coordinates(coordinates: &mut [f64; 3], source: [f64; 3]) {
    for (coordinate, value) in coordinates.iter_mut().zip(source) {
        if *coordinate == 0. && value != 0. {
            *coordinate = value;
        }
    }
}

#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Point {
    pub label:String,pub coordinates:[f64;3],pub displacement:[Complex64;3],
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Shape {
    pub points:Vec<Point>,
    pub lines:Vec<[usize;2]>,
    pub frequency_hz:f64,
    pub preview_only:bool,
}
impl Shape {
    pub fn from_frequency<'a>(
        measurements: &'a [Measurement], included: &[bool], target_hz: f64,
        geometry: impl IntoIterator<Item = (&'a str, [f64; 3])>, lines: &[[String; 2]],
    ) -> Result<(Self, f64, PreviewQuality)> {
        if measurements.len() != included.len() {
            return Err(Error::Invalid("单频点预览需要有效的正频率和测点映射".into()));
        }
        let mapped = measurements.iter().zip(included);
        let enabled = mapped.clone().filter_map(|(measurement, &included)| included.then(|| measurement.into()));
        let disabled = mapped.filter_map(|(measurement, &included)| {
            (!included).then_some((measurement.point.as_str(), measurement.coordinates))
        });
        Self::from_frequency_rows(enabled, target_hz, geometry.into_iter().chain(disabled), lines, &[])
    }

    pub fn from_frequency_rows<'a>(
        spectra: impl IntoIterator<Item = PreviewSpectrum<'a>>, target_hz: f64,
        geometry: impl IntoIterator<Item = (&'a str, [f64; 3])>, lines: &[[String; 2]],
        point_rows: &[PreviewPointRow<'_>],
    ) -> Result<(Self, f64, PreviewQuality)> {
        if !target_hz.is_finite() || target_hz <= 0. {
            return Err(Error::Invalid("单频点预览需要有效的正频率和测点映射".into()));
        }
        let spectra: Vec<_> = spectra.into_iter().collect();
        let mut actual_frequency = target_hz;
        let autospectra_only = spectra.iter().all(|source| source.autospectrum);
        let mut active_grids = spectra.iter().filter(|source| source.autospectrum == autospectra_only)
            .map(|source| source.frequency);
        if let Some(grid) = active_grids.next() {
            if grid.first().zip(grid.last()).is_some_and(|(&low, &high)| low <= target_hz && target_hz <= high)
                && active_grids.all(|source| source == grid)
            {
                actual_frequency = grid[nearest_spectrum_bin(grid, target_hz).unwrap()];
            }
        }
        #[derive(PartialEq, Eq)]
        enum Reference<'a> {
            File(String, &'a str),
            Shared(&'a str),
        }
        struct Sample<'a> {
            value: Complex64,
            sign: f64,
            coherence: Option<f64>,
            reference: Option<Reference<'a>>,
            file_reference: Option<(String, &'a str)>,
            autospectrum: bool,
        }
        struct Group<'a> {
            label: &'a str,
            coordinates: [f64; 3],
            components: [Option<Sample<'a>>; 3],
        }
        let mut groups: Vec<Group<'a>> = Vec::new();
        let mut by_point = HashMap::new();
        for source in spectra {
            let label = source.point.trim();
            let index = *by_point.entry(label.to_uppercase()).or_insert_with(|| {
                groups.push(Group { label, coordinates: [0.; 3], components: [None, None, None] });
                groups.len() - 1
            });
            let group = &mut groups[index];
            let axis = source.axis;
            if label.is_empty() || axis >= 3
                || source.coordinates.iter().any(|value| !value.is_finite())
                || !source.factor.is_finite()
                || !source.force_factor.is_finite() || source.force_factor <= 0. {
                return Err(Error::Invalid(format!("{label}：测点坐标、方向或通道系数无效")));
            }
            fill_zero_coordinates(&mut group.coordinates, source.coordinates);
            let grid = source.frequency;
            if grid.len() != source.values.len() || grid.is_empty()
                || grid.iter().any(|value| !value.is_finite())
                || grid.windows(2).any(|pair| pair[0] >= pair[1]) {
                return Err(Error::Invalid(format!("{label}：频率轴无效")));
            }
            let upper = grid.partition_point(|&frequency| frequency < actual_frequency);
            let coherence_at = |index: usize| source.coherence.get(index).copied().flatten()
                .filter(|value| (0. ..=1.).contains(value));
            let (raw, coherence) = if grid.get(upper) == Some(&actual_frequency) {
                let Some(raw) = source.values[upper] else { continue; };
                (raw, coherence_at(upper))
            } else if upper > 0 && upper < grid.len() {
                let (Some(low), Some(high)) = (source.values[upper - 1], source.values[upper]) else { continue; };
                let fraction = (actual_frequency - grid[upper - 1]) / (grid[upper] - grid[upper - 1]);
                let coherence = coherence_at(upper - 1).zip(coherence_at(upper))
                    .map(|(low, high)| low * (1. - fraction) + high * fraction);
                (low * (1. - fraction) + high * fraction, coherence)
            } else {
                continue;
            };
            let raw = if source.autospectrum {
                if raw.im != 0. || raw.re < 0. { continue; }
                Complex64::new(raw.re.sqrt(), 0.)
            } else { raw };
            let value = raw * (source.factor / source.force_factor);
            if !value.re.is_finite() || !value.im.is_finite() {
                return Err(Error::Invalid(format!("{label}：单频点换算溢出或数据无效")));
            }
            let file_reference = source.reference.filter(|(file, force)| !file.trim().is_empty() && !force.trim().is_empty())
                .map(|(file, force)| (file.trim().replace('\\', "/").to_lowercase(), force));
            let reference = file_reference.as_ref().map(|(file, force)| source.shared_phase_reference
                .map_or_else(|| Reference::File(file.clone(), force), Reference::Shared));
            let component = &mut group.components[axis];
            if component.as_ref().map_or(true, |old| (!source.autospectrum, reference.is_some(), coherence) > (!old.autospectrum, old.reference.is_some(), old.coherence)) {
                *component = Some(Sample { value, sign: source.factor.signum(), coherence, reference, file_reference, autospectrum: source.autospectrum });
            }
        }
        struct RowGroup {
            order: usize,
            coordinates: Option<[f64; 3]>,
            expected: [bool; 3],
            label: String,
        }
        let mut row_groups = HashMap::new();
        for (index, row) in point_rows.iter().enumerate() {
            let group = row_groups.entry(row.point.trim().to_uppercase()).or_insert_with(|| RowGroup {
                order: index, coordinates: None, expected: [false; 3], label: row.point.trim().into(),
            });
            for (expected, configured) in group.expected.iter_mut().zip(row.expected) {
                *expected |= configured;
            }
            if let Some(position) = row.coordinates {
                if position.iter().any(|value| !value.is_finite()) {
                    return Err(Error::Invalid(format!("{}：测点坐标无效", row.point)));
                }
                fill_zero_coordinates(group.coordinates.get_or_insert([0.; 3]), position);
            }
        }
        if !row_groups.is_empty() {
            groups.sort_by_cached_key(|group| {
                row_groups.get(&group.label.to_uppercase()).map_or(usize::MAX, |rows| rows.order)
            });
        }
        // FRF and autospectrum power have different units. Use autospectra only as a fallback.
        if groups.iter().flat_map(|group| group.components.iter().flatten())
            .any(|sample| !sample.autospectrum && sample.value != Complex64::default())
        {
            for component in groups.iter_mut().flat_map(|group| &mut group.components) {
                if component.as_ref().is_some_and(|sample| sample.autospectrum) {
                    *component = None;
                }
            }
        }
        let samples = groups.iter().flat_map(|group| group.components.iter().flatten());
        let first = samples.clone().find(|sample| sample.value != Complex64::default()).ok_or_else(|| {
            Error::Invalid(format!("{actual_frequency} Hz 没有可用的非零谱数据，请检查频率覆盖和缺测方向"))
        })?;
        let mut force_by_file = HashMap::new();
        let multiple_references_in_file = samples.clone().filter_map(|sample| sample.file_reference.as_ref())
            .any(|(file, force)| force_by_file.insert(file, force).is_some_and(|previous| previous != force));
        let amplitude_only = multiple_references_in_file || first.reference.is_none()
            || samples.clone().any(|sample| sample.reference != first.reference);
        let reference = first.value * first.sign;
        let amplitude = samples.map(|sample| sample.value.norm()).fold(0.0_f64, f64::max);
        let mut quality = PreviewQuality { amplitude_only, ..Default::default() };
        let available: HashMap<_, _> = groups.iter().map(|group| (group.label.to_uppercase(), &group.components)).collect();
        let mut configured: Vec<_> = row_groups.iter().collect();
        configured.sort_by_key(|(_, group)| group.order);
        for (key, group) in configured {
            for (axis, expected) in group.expected.iter().enumerate() {
                if *expected && available.get(key).map_or(true, |components| components[axis].is_none()) {
                    quality.missing_directions.push(format!("{} {}", group.label, ["X", "Y", "Z"][axis]));
                }
            }
        }
        // Normalize against the first available direction, retaining a negative mapping sign.
        let entries = groups.iter().flat_map(|group| {
            // Use the mapping table order when it supplies coordinates for this point.
            let coordinates = row_groups.get(&group.label.to_uppercase())
                .and_then(|rows| rows.coordinates)
                .unwrap_or(group.coordinates);
            group.components.iter().enumerate().map(move |(axis, component)| {
                (group.label, coordinates, axis, component.as_ref().map(|sample| {
                    if amplitude_only { Complex64::new(sample.value.norm() / amplitude, 0.) }
                    else { sample.value / reference }
                }))
            })
        });
        // Keep omitted endpoints addressable by lines without inventing a displacement.
        let entries = entries.chain(geometry.into_iter().map(|(point, coordinates)| (point, coordinates, 0, None)));
        let shape = Self::from_points(entries, actual_frequency, lines)?;
        let mut low = [f64::INFINITY; 3];
        let mut high = [f64::NEG_INFINITY; 3];
        let mut max_displacement = 0.0_f64;
        for point in &shape.points {
            for axis in 0..3 {
                low[axis] = low[axis].min(point.coordinates[axis]);
                high[axis] = high[axis].max(point.coordinates[axis]);
                max_displacement = max_displacement.max(point.displacement[axis].re.abs());
            }
        }
        let span = low.into_iter().zip(high).map(|(low, high)| high - low).fold(0.0_f64, f64::max);
        let base_scale = if max_displacement > 1e-20 {
            0.18 * if span > 0. { span } else { 1. } / max_displacement
        } else { 1. };
        if !base_scale.is_finite() || base_scale <= 0. {
            return Err(Error::Invalid("单频点振型的显示比例超出范围".into()));
        }
        Ok((shape, base_scale, quality))
    }

    pub fn maximum_displacement(&self) -> f64 {
        self.points.iter().map(|point| {
            point.displacement.iter().fold(0.0_f64, |norm, value| norm.hypot(value.norm()))
        }).fold(0.0_f64, f64::max)
    }

    pub fn from_skeleton(measurements: &[Measurement], included: &[bool], lines: &[[String; 2]]) -> Result<Self> {
        Self::from_skeleton_with_geometry(measurements, included, [], lines)
    }

    pub fn from_skeleton_with_geometry<'a>(
        measurements: &'a [Measurement], included: &[bool],
        geometry: impl IntoIterator<Item = (&'a str, [f64; 3], bool)>, lines: &[[String; 2]],
    ) -> Result<Self> {
        if measurements.len() != included.len() {
            return Err(Error::Invalid("测点映射与勾选状态数量不一致".into()));
        }
        let values = measurements.iter().zip(included).map(|(measurement, enabled)| {
            (measurement.point.as_str(), measurement.coordinates, measurement.axis,
                enabled.then_some(Complex64::default()))
        });
        let geometry = geometry.into_iter().map(|(point, coordinates, enabled)| {
            (point, coordinates, 0, enabled.then_some(Complex64::default()))
        });
        Self::from_points(values.chain(geometry), 0., lines)
    }

    pub fn from_mode(input:&Input,mode:&Mode,lines:&[[String;2]])->Result<Self> {
        if mode.frequency_hz <= 0. {
            return Err(Error::Invalid("振型频率必须为正数".into()));
        }
        Self::from_values(&input.measurements,&mode.shape.iter().map(|v|Some(*v)).collect::<Vec<_>>(),mode.frequency_hz,lines)
    }
    pub fn from_local(input:&Input,preview:&super::LocalPreview,lines:&[[String;2]])->Result<Self> {
        if preview.fingerprint!=input.fingerprint||!preview.preview_only||preview.mass_kg.is_some()
            ||preview.frequency_hz<=0.||preview.accepted.len()!=preview.coefficients.len()
            ||preview.coefficients.iter().zip(&preview.accepted).any(|(v,accepted)|v.is_some()!=*accepted) {
            return Err(Error::Invalid("局部振型与当前输入不一致或含无效拟合通道".into()));
        }
        Self::from_values(&input.measurements,&preview.coefficients,preview.frequency_hz,lines)
    }
    fn from_values(measurements:&[Measurement],values:&[Option<Complex64>],frequency:f64,lines:&[[String;2]])->Result<Self> {
        if values.len() != measurements.len() {
            return Err(Error::Invalid("振型通道与测点映射不一致".into()));
        }
        Self::from_points(measurements.iter().zip(values).map(|(measurement, value)| {
            (measurement.point.as_str(), measurement.coordinates, measurement.axis, *value)
        }), frequency, lines)
    }
    fn from_points<'a>(
        entries: impl IntoIterator<Item = (&'a str, [f64; 3], usize, Option<Complex64>)>,
        frequency: f64, lines: &[[String; 2]],
    ) -> Result<Self> {
        let mut points:Vec<Point>=vec![];let mut indices=HashMap::new();
        for (label, coordinates, axis, value) in entries {
            let label = label.trim();
            let key=label.to_uppercase();
            let slot=indices.entry(key).or_insert(None);
            let Some(value)=value else{continue};
            if axis > 2 || label.is_empty() || coordinates.iter().any(|coordinate| !coordinate.is_finite()) {
                return Err(Error::Invalid("测点名称、坐标或方向无效".into()));
            }
            let index = *slot.get_or_insert_with(|| {
                points.push(Point{label:label.into(),coordinates,
                    displacement:[Complex64::default();3]});
                points.len() - 1
            });
            let point = &mut points[index];
            fill_zero_coordinates(&mut point.coordinates, coordinates);
            point.displacement[axis] = value;
        }
        let mut edges=BTreeSet::new();
        for [a,b] in lines {
            let first=a.trim().to_uppercase();
            let second=b.trim().to_uppercase();
            if first==second{return Err(Error::Invalid("骨架线两个端点不能相同".into()));}
            let start=indices.get(&first).ok_or_else(||Error::Invalid(format!("骨架线引用不存在的测点：{a}")))?;
            let end=indices.get(&second).ok_or_else(||Error::Invalid(format!("骨架线引用不存在的测点：{b}")))?;
            if let (Some(start),Some(end))=(*start,*end){edges.insert(edge(start,end));}
        }
        let shape=Self{points,lines:edges.into_iter().collect(),frequency_hz:frequency,preview_only:true};
        shape.validate()?;Ok(shape)
    }
    pub fn validate(&self)->Result<()> {
        if self.points.is_empty()||self.points.len()>10_000||self.lines.len()>100_000
            ||!self.frequency_hz.is_finite()||self.frequency_hz<0.
            ||self.points.iter().any(|p|p.coordinates.iter().any(|v|!v.is_finite())
                ||p.displacement.iter().any(|v|!v.re.is_finite()||!v.im.is_finite()))
            ||self.lines.iter().any(|[a,b]|*a>=self.points.len()||*b>=self.points.len()||a==b) {
            return Err(Error::Invalid("无效的骨架或复数振型数据".into()));
        }Ok(())
    }
    pub fn center_radius(&self)->([f64;3],f64) {
        let mut low=[f64::INFINITY;3];let mut high=[f64::NEG_INFINITY;3];
        for point in &self.points {for i in 0..3{low[i]=low[i].min(point.coordinates[i]);high[i]=high[i].max(point.coordinates[i]);}}
        let center=[(low[0]+high[0])*0.5,(low[1]+high[1])*0.5,(low[2]+high[2])*0.5];
        let radius=self.points.iter().map(|p|p.coordinates.iter().zip(center).map(|(p,c)|(p-c).powi(2)).sum::<f64>().sqrt())
            .fold(0.,f64::max).max(1e-6);
        (center,radius)
    }
    pub fn positions(&self,phase:f64,amplitude:f64)->Result<Vec<[f64;3]>> {
        if !phase.is_finite()||!amplitude.is_finite()||amplitude<0. {
            return Err(Error::Invalid("振型动画相位或幅值无效".into()));
        }
        let (_,radius)=self.center_radius();
        let maximum = self.maximum_displacement();
        let scale=if maximum>0.{radius*amplitude/maximum}else{0.};
        let harmonic=Complex64::from_polar(1.,phase);
        Ok(self.points.iter().map(|p|{
            let mut coordinates=p.coordinates;
            for i in 0..3{coordinates[i]+=(p.displacement[i]*harmonic).re*scale;}
            coordinates
        }).collect())
    }
}

fn edge(left: usize, right: usize) -> [usize; 2] {
    [left.min(right), left.max(right)]
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() { return None; }
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    Some(if values.len() % 2 == 0 { 0.5 * values[middle - 1] + 0.5 * values[middle] } else { values[middle] })
}

fn root(parents: &mut [usize], mut node: usize) -> usize {
    while parents[node] != node {
        parents[node] = parents[parents[node]];
        node = parents[node];
    }
    node
}

pub struct InferredLine {
    pub endpoints: [String; 2],
    pub bridge: bool,
}

pub fn infer_lines(shape: &Shape) -> Result<Vec<[String; 2]>> {
    Ok(infer_lines_with_existing(shape, &[])?.into_iter().map(|line| line.endpoints).collect())
}

pub fn infer_lines_with_existing(shape: &Shape, existing: &[[String; 2]]) -> Result<Vec<InferredLine>> {
    shape.validate()?;
    let coordinates: Vec<_> = shape.points.iter().map(|point| point.coordinates).collect();
    let count = coordinates.len();
    let spacing: [(f64, f64); 3] = std::array::from_fn(|axis| {
        let mut values: Vec<_> = coordinates.iter().map(|point| point[axis]).collect();
        values.sort_by(f64::total_cmp);
        let spread = (values[count - 1] - values[0]).max(1.);
        let noise = 1e-3 * spread;
        let spacing = median(values.windows(2).map(|pair| pair[1] - pair[0])
            .filter(|gap| gap.is_finite() && *gap > noise).collect()).unwrap_or(spread);
        ((5. * noise).max(0.2 * spacing), spacing)
    });
    let tolerance = spacing.map(|(tolerance, _)| tolerance);
    let mut edges = BTreeSet::new();
    let mut long_aligned = BTreeSet::new();
    for (index, point) in coordinates.iter().enumerate() {
        let mut nearest = [None; 6];
        for (other, target) in coordinates.iter().enumerate().filter(|(other, _)| *other != index) {
            let delta = [target[0] - point[0], target[1] - point[1], target[2] - point[2]];
            for axis in 0..3 {
                let gap = delta[axis].abs();
                if !gap.is_finite() || gap <= tolerance[axis]
                    || (0..3).any(|cross| cross != axis && delta[cross].abs() > tolerance[cross]) {
                    continue;
                }
                let slot = &mut nearest[axis * 2 + usize::from(delta[axis] > 0.)];
                if slot.map_or(true, |(distance, _)| gap < distance) {
                    *slot = Some((gap, other));
                }
            }
        }
        for (direction, neighbor) in nearest.into_iter().enumerate() {
            let Some((gap, other)) = neighbor else { continue; };
            let pair = edge(index, other);
            if gap > 3. * spacing[direction / 2].1 {
                long_aligned.insert(pair);
            } else {
                edges.insert(pair);
            }
        }
    }
    let mut parents: Vec<_> = (0..count).collect();
    let mut bridges = BTreeSet::new();
    let index_by_label: HashMap<_, _> = shape.points.iter().enumerate()
        .map(|(index, point)| (point.label.trim().to_uppercase(), index)).collect();
    for [left, right] in existing {
        if let (Some(&left), Some(&right)) = (index_by_label.get(&left.trim().to_uppercase()),
            index_by_label.get(&right.trim().to_uppercase()))
        {
            let first = root(&mut parents, left);
            let second = root(&mut parents, right);
            parents[first] = second;
        }
    }
    for &[left, right] in &edges {
        let first = root(&mut parents, left);
        let second = root(&mut parents, right);
        parents[first] = second;
    }
    let first = root(&mut parents, 0);
    if (1..count).any(|index| root(&mut parents, index) != first) {
        let distance = |left: usize, right: usize| {
            let delta = Vector3::from(coordinates[left]) - Vector3::from(coordinates[right]);
            let length = delta.norm();
            if length.is_finite() && length != 0. {
                length
            } else {
                delta[0].hypot(delta[1]).hypot(delta[2])
            }
        };
        let mut fallback = BTreeSet::new();
        let mut nearest = vec![(f64::INFINITY, 0); count];
        let mut visited = vec![false; count];
        let mut nearest_positive = vec![f64::INFINITY; count];
        let mut current = 0;
        for _ in 1..count {
            visited[current] = true;
            for other in (0..count).filter(|other| !visited[*other]) {
                let gap = distance(current, other);
                if gap > 0. {
                    nearest_positive[other] = nearest_positive[other].min(gap);
                    nearest_positive[current] = nearest_positive[current].min(gap);
                }
                if (gap, current) < nearest[other] { nearest[other] = (gap, current); }
            }
            let next = (0..count).filter(|index| !visited[*index])
                .min_by(|&left, &right| {
                    let (left_gap, left_source) = nearest[left];
                    let (right_gap, right_source) = nearest[right];
                    left_gap.total_cmp(&right_gap).then(left_source.cmp(&right_source)).then(left.cmp(&right))
                }).unwrap();
            if !nearest[next].0.is_finite() {
                return Err(Error::Invalid("测点坐标跨度过大，无法推断骨架线".into()));
            }
            fallback.insert(edge(nearest[next].1, next));
            current = next;
        }
        let limit = median(nearest_positive.into_iter().filter(|gap| gap.is_finite()).collect())
            .map_or(f64::INFINITY, |gap| gap * 1.8);
        for index in 0..count {
            let mut best = None;
            for other in (0..count).filter(|other| *other != index) {
                let pair = edge(index, other);
                if fallback.contains(&pair) { continue; }
                let gap = distance(index, other);
                if gap.is_finite() && gap <= limit && best.map_or(true, |(previous, _)| gap < previous) {
                    best = Some((gap, pair));
                }
            }
            if let Some((_, pair)) = best { fallback.insert(pair); }
        }
        if edges.is_empty() && existing.is_empty() {
            bridges.extend(fallback.iter().copied().filter(|&[left, right]|
                long_aligned.contains(&[left, right]) || distance(left, right) > limit));
            edges = fallback;
        } else {
            for [left, right] in fallback {
                let start = root(&mut parents, left);
                let end = root(&mut parents, right);
                if start != end {
                    parents[start] = end;
                    edges.insert([left, right]);
                    bridges.insert([left, right]);
                }
            }
        }
    }
    Ok(edges.into_iter().map(|[left, right]| InferredLine {
        endpoints: [shape.points[left].label.clone(), shape.points[right].label.clone()],
        bridge: bridges.contains(&[left, right]),
    }).collect())
}

#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Camera {
    pub center:[f64;3],pub distance:f64,pub azimuth:f64,pub elevation:f64,pub fov:f64,
    pub pan:[f64;2],pub zoom:f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub legacy_projection: bool,
}

fn is_false(value: &bool) -> bool { !value }

impl Camera {
    pub fn fit(shape:&Shape)->Self {
        let (center,radius)=shape.center_radius();
        Self{center,distance:radius*3.4,azimuth:-35.,elevation:25.,fov:45.,pan:[0.;2],zoom:1.,legacy_projection:false}
    }

    pub fn fit_animation(shape: &Shape, amplitude: f64) -> Self {
        let mut camera = Self::fit(shape);
        if amplitude.is_finite() && amplitude > 0. {
            // Shape::positions bounds every point's displacement by radius * amplitude.
            camera.distance *= 1. + amplitude;
        }
        camera
    }
    pub fn project(&self,points:&[[f64;3]],width:f64,height:f64)->Result<Vec<Option<[f64;2]>>> {
        if !width.is_finite()||!height.is_finite()||width<=0.||height<=0.||!self.distance.is_finite()||self.distance<=0.
            ||!self.zoom.is_finite()||self.zoom<=0.||!self.fov.is_finite()||!(1.0..170.0).contains(&self.fov)
            ||self.center.iter().chain(&self.pan).any(|v|!v.is_finite())||!self.azimuth.is_finite()||!self.elevation.is_finite() {
            return Err(Error::Invalid("软件三维相机参数无效".into()));
        }
        // Yaw the model first, then tilt the view. Reversing this order leaves
        // an X-aligned skeleton horizontal regardless of the elevation drag.
        // The saved Qt view measures FOV horizontally and uses the opposite depth convention.
        let (azimuth, focal_width, depth_sign) = if self.legacy_projection {
            (-self.azimuth - 90., width, 1.)
        } else {
            (self.azimuth, width.min(height), -1.)
        };
        let rotation=Rotation3::from_axis_angle(&Vector3::x_axis(),self.elevation*PI/180.)
            *Rotation3::from_axis_angle(&Vector3::z_axis(),azimuth*PI/180.);
        let focal=focal_width*0.5/(self.fov*PI/360.).tan()*self.zoom;
        let center=Vector3::from(self.center);
        Ok(points.iter().map(|point|{
            let rotated=rotation*(Vector3::from(*point)-center);
            let depth=self.distance+depth_sign*rotated.y;
            if depth<=self.distance*1e-6||point.iter().any(|v|!v.is_finite()){return None;}
            Some([width*(0.5+self.pan[0])+rotated.x*focal/depth,
                height*(0.5+self.pan[1])-rotated.z*focal/depth])
        }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measurement(point: &str, coordinates: [f64; 3], axis: usize) -> Measurement {
        Measurement {
            label: point.into(), point: point.into(), coordinates, axis,
            file_name: String::new(), force_key: String::new(), response_key: String::new(),
            frequency_hz: vec![], values: vec![], response_unit: String::new(), force_unit: String::new(),
            response_factor: 1., force_factor: 1., coherence: vec![], force_axis: None,
            mass_warning: String::new(),
        }
    }

    #[test]
    fn frequency_preview_retains_phase_sign_and_selects_the_best_measured_component() {
        let sample = |point: &str, x, axis, frequency, value, coherence, response_factor| {
            let mut result = measurement(point, [x, 0., 0.], axis);
            result.frequency_hz = vec![frequency - 1., frequency, frequency + 1.];
            result.values = vec![Some(value); 3];
            result.file_name = "test.vna".into();
            result.force_key = "ai0".into();
            result.coherence = vec![coherence; 3];
            result.response_factor = response_factor;
            result
        };
        let measurements = [
            sample("A", -1., 0, 10., Complex64::new(2., 1.), None, 1.),
            sample("a", 1., 0, 10., Complex64::new(3., 2.), Some(0.95), -2.),
            sample("B", 2., 1, 10.25, Complex64::new(-2., 3.), Some(0.85), 2.),
            sample("C", 3., 0, 5., Complex64::new(2., 0.), None, 1.),
            sample("D", 4., 0, 12., Complex64::new(4., 0.), None, 1.),
        ];
        let lines = [["A".into(), "B".into()], ["A".into(), "C".into()], ["B".into(), "E".into()]];
        let (shape, scale, quality) = Shape::from_frequency(&measurements, &[true; 5], 10.1,
            [("E", [5., 0., 0.])], &lines).unwrap();
        assert_eq!(shape.frequency_hz, 10.1);
        assert!(!quality.amplitude_only);
        assert_eq!(shape.lines, [[0, 1]]);
        assert_eq!(shape.points.len(), 2);
        assert_eq!(shape.points[0].coordinates, [-1., 0., 0.]);
        assert!((shape.points[0].displacement[0] + 1.).norm() < 1e-12);
        assert!((shape.points[1].displacement[1] - Complex64::i()).norm() < 1e-12);
        assert!((scale - 0.54).abs() < 1e-12);
        assert!(shape.preview_only);
        assert!(Shape::from_frequency(&measurements, &[true; 5], 16., [], &[]).is_err());
    }

    #[test]
    fn skeleton_groups_directions_and_filters_disabled_points_without_frf() {
        let measurements = [
            measurement("测点 A", [0., -4., 0.], 0),
            measurement("测点 a", [2., 0., 6.], 1),
            measurement("测点 B", [1., 0., 0.], 0),
            measurement("测点 C", [1., 1., 0.], 0),
        ];
        let lines = [
            ["测点 a".into(), "测点 B".into()],
            ["测点 B".into(), "测点 A".into()],
            ["测点 A".into(), "测点 C".into()],
        ];
        let shape = Shape::from_skeleton(&measurements, &[true, true, true, false], &lines).unwrap();
        assert_eq!(shape.points.iter().map(|point| point.label.as_str()).collect::<Vec<_>>(), ["测点 A", "测点 B"]);
        assert_eq!(shape.lines, [[0, 1]]);
        assert_eq!(shape.frequency_hz, 0.);
        assert_eq!(shape.positions(1., 10.).unwrap(), [[2., -4., 6.], [1., 0., 0.]]);
        assert!(Shape::from_skeleton(&measurements, &[true; 4], &[["测点 A".into(), "missing".into()]]).is_err());
        assert!(Shape::from_skeleton(&measurements, &[false; 4], &[]).is_err());
    }

    #[test]
    fn fitted_shape_keeps_the_first_nonzero_coordinate_per_axis_and_all_directions() {
        let measurements = [
            measurement("P1", [0., 2., 3.], 0),
            measurement("P1", [4., 5., 6.], 1),
        ];
        let x = Complex64::new(1., 2.);
        let y = Complex64::new(-3., 4.);
        let shape = Shape::from_values(&measurements, &[Some(x), Some(y)], 10., &[]).unwrap();
        assert_eq!(shape.points.len(), 1);
        assert_eq!(shape.points[0].coordinates, [4., 2., 3.]);
        assert_eq!(shape.points[0].displacement, [x, y, Complex64::default()]);
    }

    #[test]
    fn auto_lines_keep_aligned_grid_edges_and_join_disconnected_components() {
        let grid = [
            measurement("A", [0., 0., 0.], 0),
            measurement("B", [1., 0., 0.], 0),
            measurement("C", [0., 1., 0.], 0),
            measurement("D", [1., 1., 0.], 0),
        ];
        let shape = Shape::from_skeleton(&grid, &[true; 4], &[]).unwrap();
        let expected = [["A", "B"], ["A", "C"], ["B", "D"], ["C", "D"]];
        assert_eq!(infer_lines(&shape).unwrap(), expected);
        let mut distant = grid.to_vec();
        distant.push(measurement("E", [6., 4., 3.], 0));
        let shape = Shape::from_skeleton(&distant, &[true; 5], &[]).unwrap();
        let edges = infer_lines(&shape).unwrap();
        assert_eq!(&edges[..3], &expected[..3]);
        assert_eq!(edges[3], ["C", "D"]);
        assert_eq!(edges[4], ["D", "E"]);
        let suggested = infer_lines_with_existing(&shape, &[]).unwrap();
        assert!(suggested.last().unwrap().bridge);
        assert!(suggested[..4].iter().all(|line| !line.bridge));
        assert!(infer_lines_with_existing(&shape, &[["D".into(), "E".into()]]).unwrap()
            .iter().all(|line| !line.bridge));
        let line = [0., 1., 20., 21.].into_iter().zip(["A", "B", "C", "D"])
            .map(|(x, name)| measurement(name, [x, 0., 0.], 0)).collect::<Vec<_>>();
        let line = Shape::from_skeleton(&line, &[true; 4], &[]).unwrap();
        let suggested = infer_lines_with_existing(&line, &[]).unwrap();
        assert_eq!(suggested.iter().filter(|line| line.bridge).map(|line| &line.endpoints).collect::<Vec<_>>(),
            [&[String::from("B"), String::from("C")]]);
        let tetrahedron = [
            measurement("A", [1., 1., 1.], 0), measurement("B", [1., -1., -1.], 0),
            measurement("C", [-1., 1., -1.], 0), measurement("D", [-1., -1., 1.], 0),
        ];
        let shape = Shape::from_skeleton(&tetrahedron, &[true; 4], &[]).unwrap();
        assert_eq!(infer_lines(&shape).unwrap(),
            [["A", "B"], ["A", "C"], ["A", "D"], ["B", "C"], ["B", "D"], ["C", "D"]]);
        let disconnected = [
            measurement("A", [1., 2., -1.], 0), measurement("B", [-2., -2., -2.], 0),
            measurement("C", [-1., 3., 2.], 0), measurement("D", [1., -3., 3.], 0),
            measurement("E", [3., 1., -2.], 0), measurement("F", [-1., -2., 3.], 0),
        ];
        let shape = Shape::from_skeleton(&disconnected, &[true; 6], &[]).unwrap();
        assert_eq!(infer_lines(&shape).unwrap(), [["A", "B"], ["A", "C"], ["A", "E"], ["B", "F"], ["D", "F"]]);
    }

    #[test]
    fn legacy_camera_retains_horizontal_fov_and_depth_order() {
        let camera = Camera { center: [10., 20., 30.], distance: 10., azimuth: -90., elevation: 0.,
            fov: 90., pan: [0.; 2], zoom: 1., legacy_projection: true };
        let projected = camera.project(&[[11., 19., 31.], [11., 21., 31.]], 640., 480.).unwrap();
        let near = projected[0].unwrap();
        let far = projected[1].unwrap();
        assert!((near[0] - (320. + 320. / 9.)).abs() < 1e-10);
        assert!((near[1] - (240. - 320. / 9.)).abs() < 1e-10);
        assert!((far[0] - (320. + 320. / 11.)).abs() < 1e-10);
    }
    fn example()->Shape {Shape{points:vec![
        Point{label:"A".into(),coordinates:[-1.,0.,0.],displacement:[0.0.into(),0.0.into(),1.0.into()]},
        Point{label:"B".into(),coordinates:[1.,0.,0.],displacement:[0.0.into(),0.0.into(),Complex64::new(0.,1.)]},
    ],lines:vec![[0,1]],frequency_hz:10.,preview_only:true}}
    #[test]
    fn mathematical_projection_and_complex_animation_do_not_require_graphics_drivers() {
        let shape=example();shape.validate().unwrap();
        let a=shape.positions(0.,0.2).unwrap();let b=shape.positions(PI/2.,0.2).unwrap();
        assert!((a[0][2]-0.2).abs()<1e-12);
        assert!(a[1][2].abs()<1e-12);
        assert!((b[1][2]+0.2).abs()<1e-12);
        let mut camera=Camera::fit(&shape);
        let projected=camera.project(&a,800.,500.).unwrap();
        assert!(projected.iter().flatten().all(|p|p[0]>0.&&p[0]<800.&&p[1]>0.&&p[1]<500.));
        camera.pan=[0.1,-0.1];
        let shifted=camera.project(&a,800.,500.).unwrap();
        for (a,b) in projected.iter().flatten().zip(shifted.iter().flatten()) {
            assert!((b[0]-a[0]-80.).abs()<1e-10);assert!((b[1]-a[1]+50.).abs()<1e-10);
        }
        camera.zoom=0.;assert!(camera.project(&a,800.,500.).is_err());
    }
    #[test]
    fn fit_animation_frames_large_deformations_for_a_full_cycle() {
        let shape = example();
        let amplitude = 5.;
        let camera = Camera::fit_animation(&shape, amplitude);
        for [width, height] in [[800., 500.], [480., 640.]] {
            for frame in 0..48 {
                let phase = f64::from(frame) * std::f64::consts::TAU / 48.;
                let coordinates = shape.positions(phase, amplitude).unwrap();
                for projected in camera.project(&coordinates, width, height).unwrap() {
                    let [x, y] = projected.expect("point should be in front of the camera");
                    assert!((0. ..width).contains(&x) && (0. ..height).contains(&y));
                }
            }
        }
    }
    #[test]
    fn camera_tilt_changes_the_projected_direction_of_an_x_aligned_skeleton() {
        let shape=example();let mut camera=Camera::fit(&shape);
        camera.azimuth=45.;camera.elevation=45.;
        let projected=camera.project(&shape.points.iter().map(|p|p.coordinates).collect::<Vec<_>>(),800.,500.).unwrap();
        let a=projected[0].unwrap();let b=projected[1].unwrap();
        assert!((a[1]-b[1]).abs()>50.);
        camera.elevation=0.;
        let flat=camera.project(&shape.points.iter().map(|p|p.coordinates).collect::<Vec<_>>(),800.,500.).unwrap();
        assert!((flat[0].unwrap()[1]-flat[1].unwrap()[1]).abs()<1e-10);
    }
}
