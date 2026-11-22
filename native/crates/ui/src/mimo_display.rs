use std::{
    io::Write,
    path::Path,
    sync::{atomic::{AtomicBool, Ordering}, Arc, Weak},
};
use vna_core::{
    coupling::{Direction, Evaluation, MatrixGroup, Model},
    ground::{self, Quantity, RealCurve},
    mimo::MatrixSpectrum,
    resample::visible_psd_time,
    traces::XAxisUnit,
    units, vc, Error, Result,
};

#[path = "mimo_display_power.rs"]
mod power;
#[path = "mimo_time_grid.rs"]
mod time_grid;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MimoDisplay {
    pub quantity: Quantity,
    pub highpass: Option<f64>,
}

impl MimoDisplay {
    pub fn for_axis(self, unit: &str) -> PsdAxis {
        let physical = units::physical(unit);
        let convert = matches!(physical.kind, units::Kind::Motion(_))
            && !matches!(self.quantity, Quantity::Original | Quantity::Force);
        let (conversion, input_scale) = if convert {
            (
                units::Conversion::new(&physical, self.quantity),
                physical.scale,
            )
        } else {
            (
                units::Conversion {
                    derivative: 0,
                    scale: 1.,
                    unit: unit.into(),
                },
                1.,
            )
        };
        PsdAxis {
            conversion,
            input_scale,
            highpass: self.highpass,
        }
    }
}

pub struct PsdAxis {
    conversion: units::Conversion,
    input_scale: f64,
    highpass: Option<f64>,
}

impl PsdAxis {
    pub fn unit(&self) -> String {
        units::density(&self.conversion.unit)
    }

    pub fn sample(&self, frequency: f64, power: f64) -> Option<f64> {
        power::display_power(
            frequency,
            power,
            self.conversion.derivative,
            self.conversion.scale.powi(2) * self.input_scale.powi(2),
            self.highpass,
        )
    }

    pub(crate) fn time_unit(&self) -> &str {
        &self.conversion.unit
    }

    pub(crate) fn time(&self, samples: &[f64], rate: f64) -> Result<Vec<f64>> {
        let normalized: Vec<_> = samples.iter().map(|sample| sample * self.input_scale).collect();
        self.conversion.apply_time(&normalized, rate, self.highpass)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ResultMode {
    #[default]
    Psd,
    Cumulative,
    Foundation,
    Time,
}

impl ResultMode {
    pub const ALL: [Self; 4] = [Self::Psd, Self::Cumulative, Self::Foundation, Self::Time];

    pub fn title(self) -> &'static str {
        match self {
            Self::Psd => "PSD",
            Self::Cumulative => "CumPSD",
            Self::Foundation => "地基振动",
            Self::Time => "近似时域",
        }
    }

    pub fn axes(self) -> (&'static str, [bool; 2]) {
        match self {
            Self::Psd => ("Frequency (Hz)", [true, true]),
            Self::Cumulative => ("Frequency (Hz)", [true, false]),
            Self::Foundation => ("Third-octave center frequency (Hz)", [true, true]),
            Self::Time => ("Time (s)", [false, false]),
        }
    }

    fn export_kind(self) -> &'static str {
        match self {
            Self::Psd => "psd",
            Self::Cumulative => "cumulative",
            Self::Foundation => "foundation",
            Self::Time => "time",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultScope {
    All,
    Axis(MatrixGroup, usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotOptions {
    pub mode: ResultMode,
    pub scope: ResultScope,
    pub display: MimoDisplay,
}

pub struct PlotCurve {
    pub label: String,
    pub unit: String,
    pub data: RealCurve,
    pub reference: bool,
    time_psd: Option<TimePsd>,
}

impl PlotCurve {
    pub fn time_psd(&self) -> Option<&TimePsd> {
        self.time_psd.as_ref()
    }
}

pub struct TimePsd {
    pub spectrum: RealCurve,
    pub vc_level: Option<vna_core::vc::Level>,
}

impl TimePsd {
    pub fn resynthesize(&self, label: &str, grid: vna_core::resample::PlotGrid) -> Option<Result<RealCurve>> {
        use vna_core::resample::PlotGrid;
        if let Err(error) = grid.validate() {
            return Some(Err(error));
        }
        if matches!(grid, PlotGrid::Frequency { .. }) {
            return None;
        }
        Some(visible_psd_time::interpolate(&self.spectrum, label, grid, self.vc_level)
            .ok_or_else(|| Error::Invalid("近似时域的采样网格无效".into())))
    }
}

pub struct PlotData {
    source: Weak<Evaluation>,
    pub options: PlotOptions,
    pub curves: Vec<PlotCurve>,
}

impl PlotData {
    pub fn belongs_to(&self, result: &Arc<Evaluation>) -> bool {
        self.source.ptr_eq(&Arc::downgrade(result))
    }

    pub fn calculate(
        model: &Model, result: &Arc<Evaluation>, options: PlotOptions, cancel: &AtomicBool,
    ) -> Result<Self> {
        let mut plot = Self { source: Arc::downgrade(result), options, curves: Vec::new() };
        let primary = if result.verification.is_some() { "反推输入" } else { "响应" };
        let independent_inverse = (result.direction == Some(Direction::InverseIndependent)
            && !result.psd_sources.is_empty())
            .then_some((model.output_names.as_slice(), result.psd_sources.as_slice()));
        let joint = |group| result.direction != Some(Direction::InverseIndependent)
            && result.can_synthesize(model, group);
        match options.scope {
            ResultScope::All => {
                plot.append(result.axes(model, MatrixGroup::Primary), &result.spectrum,
                    primary, false, joint(MatrixGroup::Primary), None, independent_inverse, cancel)?;
                if let Some(check) = &result.verification {
                    plot.append(result.axes(model, MatrixGroup::Reconstructed), &check.reconstructed,
                        "重建响应", false, joint(MatrixGroup::Reconstructed), None, independent_inverse, cancel)?;
                }
            }
            ResultScope::Axis(MatrixGroup::Primary, axis) => {
                plot.append(result.axes(model, MatrixGroup::Primary), &result.spectrum,
                    primary, false, joint(MatrixGroup::Primary), Some(axis), independent_inverse, cancel)?;
            }
            ResultScope::Axis(MatrixGroup::Reconstructed, axis) => {
                let check = result.verification.as_ref()
                    .ok_or_else(|| Error::Invalid("当前结果没有响应校核".into()))?;
                let axes = result.axes(model, MatrixGroup::Reconstructed);
                plot.append(axes, &check.target, "目标响应", true, false, Some(axis), independent_inverse, cancel)?;
                plot.append(axes, &check.reconstructed, "重建响应", false,
                    joint(MatrixGroup::Reconstructed), Some(axis), independent_inverse, cancel)?;
            }
        }
        Ok(plot)
    }

    fn append(
        &mut self, (names, units): (&[String], &[String]), spectrum: &MatrixSpectrum,
        label: &str, reference: bool, joint: bool, focused: Option<usize>,
        independent_inverse: Option<(&[String], &[String])>, cancel: &AtomicBool,
    ) -> Result<()> {
        let mode = self.options.mode;
        let axes = match focused {
            Some(axis) if axis < names.len() => axis..axis + 1,
            Some(_) => return Err(Error::Invalid("所选结果轴已不存在".into())),
            None => 0..names.len(),
        };
        let seed = label.bytes().fold(7_u64, |seed, byte| {
            (seed ^ u64::from(byte)).wrapping_mul(1_099_511_628_211)
        });
        let joint_time = if mode == ResultMode::Time && joint {
            vna_core::mimo::synthesize_joint_preview(spectrum, seed, cancel)?
        } else {
            None
        };
        let rbw = if mode == ResultMode::Foundation {
            time_grid::median_spacing(&spectrum.frequencies).unwrap_or(1.)
        } else {
            1.
        };
        for axis in axes {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Invalid("已取消生成耦合结果曲线".into()));
            }
            let source_unit = &units[axis];
            let display = self.options.display.for_axis(source_unit);
            let samples = || spectrum.frequencies.iter().copied()
                .zip(spectrum.values.iter().map(|bin| bin[axis][axis].re));
            let displayed = || {
                let (x, y) = samples().filter_map(|(f, p)| display.sample(f, p).map(|v| (f, v))).unzip();
                RealCurve { x, y }
            };
            let mut time_psd = None;
            let (data, unit) = match mode {
                ResultMode::Psd => (displayed(), display.unit()),
                ResultMode::Cumulative => {
                    let psd = displayed();
                    (ground::cumulative(&psd.x, &psd.y), display.conversion.unit)
                }
                ResultMode::Foundation => {
                    let physical = units::physical(source_unit);
                    if !matches!(physical.kind, units::Kind::Motion(_)) { continue; }
                    let power: Vec<_> = samples().map(|(_, value)| value * physical.scale.powi(2)).collect();
                    let acceleration = units::acceleration_psd(&physical, &spectrum.frequencies, &power);
                    (ground::third_octave_velocity(&spectrum.frequencies, &acceleration, rbw), "um/s".into())
                }
                ResultMode::Time => {
                    let psd = displayed();
                    let basis = visible_psd_time::positive_points(&psd.x, &psd.y);
                    let target = independent_inverse.and_then(|(target_axes, sources)| {
                        target_axes.get(axis).zip(sources.get(axis))
                    });
                    let vc_level = target.filter(|_| label != "反推输入")
                        .and_then(|(_, source)| vc::Level::from_name(source));
                    let curve = if let Some(preview) = &joint_time {
                        let rate = preview.sample_rate;
                        let y = display.time(&preview.channels[axis], rate)?;
                        RealCurve { x: (0..y.len()).map(|i| i as f64 / rate).collect(), y }
                    } else if let Some((target_axis, source)) = target {
                        let source_label = target_source_label(target_axis, source);
                        let result_label = curve_label(&names[axis], label, true);
                        let Some(curve) = visible_psd_time::synthesize_result(
                            &basis, &result_label, &source_label, vc_level,
                        ) else { continue; };
                        curve
                    } else {
                        let Some((rate, count)) = time_grid::preview_grid(&psd.x) else { continue; };
                        scalar_preview(&psd, rate, count, seed.wrapping_add(axis as u64))?
                    };
                    if basis.x.len() >= 2 {
                        time_psd = Some(TimePsd { spectrum: basis, vc_level });
                    }
                    (curve, display.conversion.unit)
                }
            };
            if data.x.len() < 2 { continue; }
            let mut title = curve_label(&names[axis], label, focused.is_none());
            if mode == ResultMode::Time {
                title.push_str(" | PSD合成");
            }
            self.curves.push(PlotCurve { label: title, unit, data, reference, time_psd });
        }
        Ok(())
    }
}

fn target_source_label(target_axis: &str, source: &str) -> String {
    match target_axis.split_once(' ') {
        Some(("基底", axis)) => format!("目标地基响应{axis}: {source}"),
        Some(("顶部", axis)) => format!("目标顶部响应{axis}: {source}"),
        _ => format!("目标{target_axis}响应: {source}"),
    }
}

fn curve_label(name: &str, label: &str, full_view: bool) -> String {
    if full_view {
        if let Some((end, axis)) = name.split_once(' ') {
            let endpoint = match end {
                "基底" => Some("地基"),
                "顶部" => Some("顶部"),
                _ => None,
            };
            if let Some(endpoint) = endpoint {
                match label {
                    "反推输入" => return format!("{endpoint}输入{axis}"),
                    "重建响应" => return format!("校核{endpoint}响应{axis}"),
                    _ => {}
                }
            }
        }
    }
    format!("{name} {label}")
}

fn scalar_preview(psd: &RealCurve, rate: f64, count: usize, seed: u64) -> Result<RealCurve> {
    let df = rate / count as f64;
    let first = (psd.x[0] / df).ceil();
    let last = (psd.x[psd.x.len() - 1] / df).floor();
    if first > last {
        // A narrow band can fall between all FFT bins when the preview length is capped.
        return Ok(RealCurve { x: (0..count).map(|i| i as f64 / rate).collect(), y: vec![0.; count] });
    }
    vna_core::resample::synthesize(psd, rate, count, seed)
}

fn export_label(label: &str) -> String {
    let header: String = label
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    header.trim_matches('_').to_owned()
}

pub(super) fn write(
    path: &Path,
    plot: &PlotData,
    cancel: &AtomicBool,
) -> Result<()> {
    let curves: Vec<_> = plot.curves.iter().map(|curve| ExportCurve {
        label: &curve.label, unit: &curve.unit, x: &curve.data.x, y: &curve.data.y,
    }).collect();
    write_curves(path, plot.options.mode, &curves, XAxisUnit::Native, cancel)
}

pub struct ExportCurve<'a> {
    pub label: &'a str,
    pub unit: &'a str,
    pub x: &'a [f64],
    pub y: &'a [f64],
}

pub fn write_curves(
    path: &Path, mode: ResultMode, curves: &[ExportCurve<'_>], x_unit: XAxisUnit, cancel: &AtomicBool,
) -> Result<()> {
    let rows = curves.iter().map(|curve| curve.x.len().min(curve.y.len())).max().unwrap_or(0);
    if rows == 0 || cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid("没有可导出的曲线，或任务已取消".into()));
    }
    let headers = curves.iter().flat_map(|curve| {
        let label = format!("{} [{}]", export_label(curve.label), curve.unit);
        [format!("{label}_x"), format!("{label}_y")]
    });
    vna_formats::session::atomic_write(path, |file| {
        if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"))
        {
            file.write_all(b"\xef\xbb\xbf")?;
        }
        write!(
            file,
            "# python_vna_plot_export=1\n# plot_kind={}\n# title={}\n",
            mode.export_kind(), mode.title(),
        )?;
        let mut csv = csv::Writer::from_writer(file);
        let error = |error: csv::Error| Error::Invalid(error.to_string());
        csv.write_record(headers).map_err(error)?;
        let mut row = csv::StringRecord::new();
        for index in 0..rows {
            if index % 1024 == 0 && cancel.load(Ordering::Relaxed) {
                return Err(Error::Invalid("已取消导出耦合结果曲线".into()));
            }
            row.clear();
            for curve in curves {
                if let Some((x, y)) = curve.x.get(index).zip(curve.y.get(index))
                    .filter(|(x, y)| x.is_finite() && y.is_finite()) {
                    row.push_field(&x_unit.canonical(*x).to_string());
                    row.push_field(&y.to_string());
                } else {
                    row.push_field("");
                    row.push_field("");
                }
            }
            csv.write_record(&row).map_err(error)?;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid("已取消导出耦合结果曲线".into()));
        }
        csv.flush()?;
        Ok(())
    })
}
