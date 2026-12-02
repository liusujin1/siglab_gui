use crate::{dsp::{self, Spectrum, Window}, Error, Result};
use nalgebra::{DMatrix, DVector};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "mimo_joint_preview.rs"]
mod joint_preview;
pub use joint_preview::synthesize_joint_preview;

type Matrix = DMatrix<Complex64>;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixSpectrum {
    pub frequencies: Vec<f64>,
    /// Frequency-major, then row, then column. Never a diagonal-only shortcut.
    pub values: Vec<Vec<Vec<Complex64>>>,
}
impl MatrixSpectrum {
    pub(crate) fn is_diagonal(&self) -> bool {
        self.values.iter().all(|matrix| matrix.iter().enumerate().all(|(i, row)|
            row.iter().enumerate().all(|(j, value)| value.im == 0.
                && if i == j { value.re >= 0. } else { value.re == 0. })))
    }
    pub fn dimensions(&self) -> Result<(usize, usize)> {
        let rows = self.values.first().map_or(0, Vec::len);
        let columns = self.values.first().and_then(|m|m.first()).map_or(0,Vec::len);
        if self.frequencies.len() != self.values.len() || rows == 0 || columns == 0
            || rows > 64 || columns > 64 || self.frequencies.is_empty()
            || self.frequencies.iter().any(|f| !f.is_finite() || *f <= 0.0)
            || self.frequencies.windows(2).any(|f|f[1] <= f[0])
            || self.values.iter().any(|m|m.len() != rows || m.iter().any(|row|row.len() != columns
                || row.iter().any(|v| !v.re.is_finite() || !v.im.is_finite()))) {
            return Err(Error::Invalid("Malformed MIMO spectrum, frequency grid or matrix".into()));
        }
        Ok((rows,columns))
    }
    fn matrix(&self, frequency: usize) -> Matrix {
        let values = &self.values[frequency];
        Matrix::from_fn(values.len(),values[0].len(),|i,j|values[i][j])
    }
    fn from_matrices(frequencies: Vec<f64>, values: Vec<Matrix>) -> Result<Self> {
        let result = Self { frequencies, values: values.iter().map(|matrix|(0..matrix.nrows())
            .map(|i|(0..matrix.ncols()).map(|j|matrix[(i,j)]).collect()).collect()).collect() };
        result.dimensions()?;
        Ok(result)
    }
}

fn validate_grid(frequencies: &[f64], values: &[Vec<f64>]) -> Result<usize> {
    let columns = values.first().map_or(0,Vec::len);
    if frequencies.is_empty() || frequencies.len() != values.len() || columns == 0 || columns > 64
        || frequencies.iter().any(|f| !f.is_finite() || *f <= 0.0)
        || frequencies.windows(2).any(|v|v[1] <= v[0])
        || values.iter().any(|row|row.len() != columns || row.iter().any(|v| !v.is_finite())) {
        return Err(Error::Invalid("Invalid PSD axis or matrix dimensions".into()));
    }
    Ok(columns)
}
fn aligned(a: &MatrixSpectrum, b: &MatrixSpectrum) -> Result<()> {
    if a.frequencies != b.frequencies { return Err(Error::Invalid("MIMO frequency grids must be aligned before matrix operations".into())); }
    Ok(())
}
fn psd_projection(matrix: Matrix) -> Result<Matrix> {
    project_psd(matrix).map(|(matrix, _)| matrix)
}

fn project_psd(matrix: Matrix) -> Result<(Matrix, bool)> {
    let mut hermitian = (&matrix + matrix.adjoint()) * Complex64::new(0.5,0.0);
    let mut adjusted = false;
    for i in 0..hermitian.nrows() {
        adjusted |= hermitian[(i,i)].re < 0.;
        hermitian[(i,i)] = Complex64::new(hermitian[(i,i)].re.max(0.0),0.0);
    }
    let eigen = nalgebra::linalg::SymmetricEigen::try_new(hermitian.clone(),f64::EPSILON,10_000)
        .ok_or_else(|| Error::Invalid("PSD eigendecomposition did not converge".into()))?;
    if eigen.eigenvalues.iter().any(|v| *v < -1e-12) {
        adjusted = true;
        let diagonal = Matrix::from_diagonal(&DVector::from_iterator(eigen.eigenvalues.len(),
            eigen.eigenvalues.iter().map(|v|Complex64::new(v.max(0.0),0.0))));
        hermitian = &eigen.eigenvectors * diagonal * eigen.eigenvectors.adjoint();
        hermitian = (&hermitian + hermitian.adjoint()) * Complex64::new(0.5,0.0);
        for i in 0..hermitian.nrows() { hermitian[(i,i)] = Complex64::new(hermitian[(i,i)].re.max(0.0),0.0); }
    }
    if hermitian.iter().any(|v| !v.re.is_finite() || !v.im.is_finite()) {
        return Err(Error::Invalid("PSD projection produced nonfinite values".into()));
    }
    Ok((hermitian, adjusted))
}
fn pseudo_inverse(matrix: &Matrix, relative_cutoff: f64) -> Result<Matrix> {
    let decomposition = matrix.clone().svd(true,true);
    let maximum = decomposition.singular_values.iter().copied().fold(0.0,f64::max);
    decomposition.pseudo_inverse(relative_cutoff.max(1e-15) * maximum)
        .map_err(|message|Error::Invalid(format!("MIMO pseudoinverse failed: {message}")))
}
fn rank_deficient(matrix: &Matrix) -> bool {
    if matrix.nrows()<matrix.ncols(){return true;}
    let singular = matrix.clone().svd(false,false).singular_values;
    let maximum = singular.iter().copied().fold(0.0,f64::max);
    maximum==0.0 || singular.iter().any(|v|*v<=maximum*1e-15)
}
fn regularization(value: f64) -> Result<f64> {
    if !value.is_finite() || value < 0.0 { return Err(Error::Invalid("MIMO regularization must be finite and nonnegative".into())); }
    Ok(value)
}

pub fn diagonal(frequencies: &[f64], psd: &[Vec<f64>]) -> Result<MatrixSpectrum> {
    let channels = validate_grid(frequencies,psd)?;
    let values = psd.iter().map(|row| Matrix::from_diagonal(&DVector::from_iterator(channels,
        row.iter().map(|v|Complex64::new(v.max(0.0),0.0))))).collect();
    MatrixSpectrum::from_matrices(frequencies.to_vec(),values)
}
pub fn fully_correlated(frequencies: &[f64], psd: &[Vec<f64>], phase: Option<&[Vec<f64>]>) -> Result<MatrixSpectrum> {
    let channels = validate_grid(frequencies,psd)?;
    if phase.map_or(false,|phase|(phase.len()!=1 && phase.len()!=psd.len()) ||
        phase.iter().any(|row|row.len()!=channels || row.iter().any(|v| !v.is_finite()))) {
        return Err(Error::Invalid("Invalid correlated PSD phase matrix".into()));
    }
    let values = psd.iter().enumerate().map(|(index,row)| {
        let amplitude = DVector::from_iterator(channels,row.iter().enumerate().map(|(channel,power)| {
            let phase = phase.map_or(0.0,|phase|phase[if phase.len()==1{0}else{index}][channel]);
            Complex64::from_polar(power.max(0.0).sqrt(),phase)
        }));
        psd_projection(&amplitude * amplitude.adjoint())
    }).collect::<Result<Vec<_>>>()?;
    MatrixSpectrum::from_matrices(frequencies.to_vec(),values)
}

pub fn synthesize(
    spectrum: &MatrixSpectrum, sample_rate: f64, count: usize, seed: u64, cancel: &AtomicBool,
    progress: &mut impl FnMut(usize, usize),
) -> Result<Vec<Vec<f64>>> {
    let (channels, columns) = spectrum.dimensions()?;
    let start = spectrum.frequencies[0];
    let end = *spectrum.frequencies.last().unwrap();
    if channels != columns || channels > 3 || spectrum.frequencies.len() < 2
        || !(2..=crate::resample::MAX_POINTS).contains(&count)
        || !sample_rate.is_finite() || sample_rate / 2. < end {
        return Err(Error::Invalid("矩阵维度、点数或采样率不适合时程合成".into()));
    }
    let bins = count / 2 + 1;
    let df = sample_rate / count as f64;
    let first = ((start / df).ceil() as usize).max(1);
    let last = ((end / df).floor() as usize).min(bins - 1);
    if first > last {
        return Err(Error::Invalid("合成时间长度不足以覆盖 PSD 频段".into()));
    }
    let mut fft = vec![vec![Complex64::default(); bins]; channels];
    let mut state = seed;
    for bin in first..=last {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid("已取消耦合时程合成".into()));
        }
        let frequency = (bin as f64 * df).clamp(start, end);
        let upper = spectrum.frequencies.partition_point(|&value| value < frequency);
        let matrix = if spectrum.frequencies[upper] == frequency {
            spectrum.matrix(upper)
        } else {
            let left = spectrum.frequencies[upper - 1];
            let fraction = (frequency - left) / (spectrum.frequencies[upper] - left);
            spectrum.matrix(upper - 1) * Complex64::from(1. - fraction)
                + spectrum.matrix(upper) * Complex64::from(fraction)
        };
        let nyquist = count % 2 == 0 && bin == bins - 1;
        let hermitian = (&matrix + matrix.adjoint()) * Complex64::from(0.5);
        let matrix = if nyquist { hermitian.map(|value| Complex64::from(value.re)) } else { hermitian };
        let eigen = nalgebra::linalg::SymmetricEigen::try_new(matrix, f64::EPSILON, 10_000)
            .ok_or_else(|| Error::Invalid("互谱矩阵分解未收敛".into()))?;
        let tolerance = eigen.eigenvalues.iter().fold(0_f64, |max, value| max.max(value.abs())) * 1e-10;
        if eigen.eigenvalues.iter().any(|&value| !value.is_finite() || value < -tolerance) {
            return Err(Error::Invalid(format!("{frequency:.4} Hz 的互谱矩阵不是半正定矩阵")));
        }
        let noise = DVector::from_iterator(channels, eigen.eigenvalues.iter().map(|&value| {
            let radius = (-2. * crate::excitation::uniform(&mut state).ln()).sqrt();
            let phase = std::f64::consts::TAU * crate::excitation::uniform(&mut state);
            let (sine, cosine) = phase.sin_cos();
            let scale = value.max(0.).sqrt() * df.sqrt() * count as f64;
            if nyquist { Complex64::from(radius * cosine * scale) }
            else { Complex64::new(radius * cosine, radius * sine) * (scale * 0.5) }
        }));
        let values = eigen.eigenvectors * noise;
        for (channel, sample) in fft.iter_mut().zip(values.iter()) {
            channel[bin] = if nyquist { Complex64::from(sample.re) } else { *sample };
        }
        if bin % 64 == 0 || bin == last { progress(bin - first + 1, last - first + 1); }
    }
    fft.iter().map(|spectrum| {
        let time = dsp::inverse_real(spectrum, count)?;
        if time.iter().any(|value| !value.is_finite()) {
            return Err(Error::Invalid("合成时程超出数值范围".into()));
        }
        Ok(time)
    }).collect()
}
pub fn predict(transfer: &MatrixSpectrum, input_psd: &MatrixSpectrum) -> Result<MatrixSpectrum> {
    let (_,inputs) = transfer.dimensions()?;
    let (rows,columns) = input_psd.dimensions()?;
    aligned(transfer,input_psd)?;
    if rows!=inputs || columns!=inputs { return Err(Error::Invalid("Input PSD dimensions do not match transfer columns".into())); }
    let values = (0..transfer.values.len()).map(|index| {
        let h = transfer.matrix(index);
        let source = psd_projection(input_psd.matrix(index))?;
        psd_projection(&h * source * h.adjoint())
    }).collect::<Result<_>>()?;
    MatrixSpectrum::from_matrices(transfer.frequencies.clone(),values)
}
pub fn invert(transfer: &MatrixSpectrum, target: &MatrixSpectrum, floor: f64) -> Result<MatrixSpectrum> {
    invert_with_target_projection(transfer, target, floor).map(|(spectrum, _)| spectrum)
}

pub(crate) fn invert_with_target_projection(
    transfer: &MatrixSpectrum, target: &MatrixSpectrum, floor: f64,
) -> Result<(MatrixSpectrum, usize)> {
    let floor = regularization(floor)?;
    let (outputs,inputs) = transfer.dimensions()?;
    let (rows,columns) = target.dimensions()?;
    aligned(transfer,target)?;
    if rows!=outputs || columns!=outputs { return Err(Error::Invalid("Target PSD dimensions do not match transfer rows".into())); }
    let mut values = vec![];
    let mut adjusted_bins = 0;
    for index in 0..transfer.values.len() {
        let h = transfer.matrix(index);
        let (target, adjusted) = project_psd(target.matrix(index))?;
        adjusted_bins += usize::from(adjusted);
        let adjoint = h.adjoint();
        let gram = &adjoint * &h + Matrix::identity(inputs,inputs) * Complex64::new(floor * floor,0.0);
        let inverse = match if floor==0.0 && rank_deficient(&h){None}else{gram.lu().solve(&adjoint)} {
            Some(solution) => solution,
            None => pseudo_inverse(&h,floor)?,
        };
        values.push(psd_projection(&inverse * target * inverse.adjoint())?);
    }
    Ok((MatrixSpectrum::from_matrices(transfer.frequencies.clone(),values)?, adjusted_bins))
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndependentSolution {
    pub frequencies: Vec<f64>,
    pub input_psd: Vec<Vec<f64>>,
    pub predicted_psd: MatrixSpectrum,
}
pub fn invert_independent(transfer: &MatrixSpectrum, target: &[Vec<f64>], floor: f64) -> Result<IndependentSolution> {
    let input_psd = infer_independent_power(transfer, target, floor)?;
    let predicted_psd = predict(transfer, &diagonal(&transfer.frequencies, &input_psd)?)?;
    Ok(IndependentSolution { frequencies: transfer.frequencies.clone(), input_psd, predicted_psd })
}

pub(crate) fn predict_independent_power(transfer: &MatrixSpectrum, input: &[Vec<f64>]) -> Result<MatrixSpectrum> {
    let (_, inputs) = transfer.dimensions()?;
    if validate_grid(&transfer.frequencies, input)? != inputs {
        return Err(Error::Invalid("Input PSD dimensions do not match transfer columns".into()));
    }
    let power = transfer.values.iter().zip(input).map(|(matrix, input)| {
        matrix.iter().map(|row| row.iter().zip(input).map(|(gain, value)| gain.norm_sqr() * value).sum())
            .collect::<Vec<f64>>()
    }).collect::<Vec<_>>();
    diagonal(&transfer.frequencies, &power)
}

pub(crate) fn infer_independent_power(transfer: &MatrixSpectrum, target: &[Vec<f64>], floor: f64) -> Result<Vec<Vec<f64>>> {
    let floor = regularization(floor)?;
    let (outputs,inputs) = transfer.dimensions()?;
    if validate_grid(&transfer.frequencies,target)?!=outputs { return Err(Error::Invalid("Target channel count does not match transfer rows".into())); }
    let mut input_psd = vec![];
    for (index,target) in target.iter().enumerate() {
        let matrix = transfer.matrix(index).map(|v|v.norm_sqr());
        let transpose = matrix.transpose();
        let normal = &transpose * &matrix + DMatrix::<f64>::identity(inputs,inputs) * (floor * floor);
        let target = DVector::from_iterator(outputs,target.iter().map(|v|v.max(0.0)));
        let rhs = &transpose * &target;
        let decomposition = matrix.svd(true,true);
        let maximum = decomposition.singular_values.iter().copied().fold(0.0,f64::max);
        let singular = outputs<inputs || maximum==0.0 ||
            decomposition.singular_values.iter().any(|v|*v<=maximum*1e-15);
        let solution = match if floor==0.0 && singular{None}else{normal.lu().solve(&rhs)} {
            Some(solution) => solution,
            None => {
                decomposition.solve(&target, f64::EPSILON * (outputs.max(inputs) as f64) * maximum)
                    .map_err(|message|Error::Invalid(format!("Independent PSD inverse failed: {message}")))?
            }
        };
        if solution.iter().any(|v| !v.is_finite()) { return Err(Error::Invalid("Independent PSD inversion overflow".into())); }
        input_psd.push(solution.iter().map(|v|v.max(0.0)).collect());
    }
    Ok(input_psd)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EstimateOptions {
    pub block_size: usize,
    pub overlap_percent: f64,
    pub regularization_floor: f64,
}
impl Default for EstimateOptions {
    fn default() -> Self { Self { block_size:2048,overlap_percent:0.0,regularization_floor:1e-9 } }
}
pub fn estimate(inputs: &[Vec<f64>], outputs: &[Vec<f64>], rate: f64, options: &EstimateOptions,
    cancel: &AtomicBool, progress: &mut impl FnMut(usize,usize)) -> Result<MatrixSpectrum> {
    Ok(estimate_joint(inputs,outputs,rate,options,cancel,progress)?.transfer)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JointEstimate {
    pub transfer: MatrixSpectrum,
    pub input_psd: MatrixSpectrum,
    pub output_psd: MatrixSpectrum,
    pub block_size: usize,
    pub segments: usize,
}
pub fn estimate_joint(inputs: &[Vec<f64>], outputs: &[Vec<f64>], rate: f64, options: &EstimateOptions,
    cancel: &AtomicBool, progress: &mut impl FnMut(usize,usize)) -> Result<JointEstimate> {
    let count = inputs.first().map_or(0,Vec::len);
    if inputs.iter().chain(outputs).any(|row| row.len() != count || row.iter().any(|v| !v.is_finite())) {
        return Err(Error::Invalid("Invalid joint MIMO input/output data".into()));
    }
    estimate_joint_windows(count, inputs.len(), outputs.len(), rate, options, false, cancel, progress,
        |start, block, fft, window| inputs.iter().chain(outputs)
            .map(|row| fft.transform(&row[start..start + block], window, true)).collect())
}

pub(crate) fn estimate_joint_windows(
    count: usize, inputs: usize, outputs: usize, rate: f64, options: &EstimateOptions, include_tail: bool,
    cancel: &AtomicBool, progress: &mut impl FnMut(usize, usize),
    mut transform: impl FnMut(usize, usize, &mut Spectrum, &[f64]) -> Result<Vec<Vec<Complex64>>>,
) -> Result<JointEstimate> {
    regularization(options.regularization_floor)?;
    if !(1..=32).contains(&inputs) || !(1..=32).contains(&outputs) || count<2
        || !rate.is_finite() || rate<=0.0 || options.block_size<2
        || !options.overlap_percent.is_finite() || !(0.0..100.0).contains(&options.overlap_percent) {
        return Err(Error::Invalid("Invalid joint MIMO input/output data or spectral settings".into()));
    }
    let mut block = options.block_size.min(count);
    let overlap_count = |n:usize| {
        let scaled = n as f64 * options.overlap_percent / 100.0;
        let lower = scaled.floor();
        let up = scaled-lower>0.5 || (scaled-lower==0.5 && lower as usize%2==1);
        (lower as usize+usize::from(up)).min(n-1)
    };
    if overlap_count(block)==0 && count/(inputs+1)>=2 { block=block.min(count/(inputs+1)); }
    let overlap = overlap_count(block);
    let hop = block-overlap;
    let bins = block/2+1;
    let window = dsp::window(block,Window::HannPeriodic);
    let energy = window.iter().map(|v|v*v).sum::<f64>();
    let mut fft = Spectrum::new(block)?;
    let mut sxx = vec![Matrix::zeros(inputs,inputs);bins];
    let mut syx = vec![Matrix::zeros(outputs,inputs);bins];
    let mut syy = vec![Matrix::zeros(outputs,outputs);bins];
    let tail = (count - block) % hop;
    let has_tail = include_tail && tail > 0;
    let regular = (count - block) / hop + 1;
    let total = regular + usize::from(has_tail);
    let weight_sum = regular as f64 + if has_tail { tail as f64 / hop as f64 } else { 0. };
    let starts = (0..=count - block).step_by(hop).map(|start| (start, 1.))
        .chain(has_tail.then_some((count - block, tail as f64 / hop as f64)));
    for (segment, (start, weight)) in starts.enumerate() {
        if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("MIMO estimation cancelled".into())); }
        let spectra = transform(start, block, &mut fft, &window)?;
        let (x, y) = spectra.split_at(inputs);
        for frequency in 0..bins {
            let sided = if frequency==0 || (block%2==0 && frequency==block/2) {1.0} else {2.0};
            let scale = sided * weight / (rate * energy);
            for i in 0..inputs {
                for j in 0..inputs { sxx[frequency][(i,j)]+=x[i][frequency].conj()*x[j][frequency]*scale; }
                for output in 0..outputs { syx[frequency][(output,i)]+=x[i][frequency].conj()*y[output][frequency]*scale; }
            }
            for i in 0..outputs {
                for j in 0..outputs { syy[frequency][(i,j)]+=y[i][frequency]*y[j][frequency].conj()*scale; }
            }
        }
        progress(segment + 1, total);
    }
    let mut transfer = vec![];
    for frequency in 1..bins {
        if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("MIMO estimation cancelled".into())); }
        let mut a = &sxx[frequency]/Complex64::from(weight_sum);
        let rhs = syx[frequency].transpose()/Complex64::from(weight_sum);
        let scale = a.trace().re / inputs as f64;
        if scale>0.0 && options.regularization_floor>0.0 {
            for i in 0..inputs { a[(i,i)]+=options.regularization_floor*scale; }
        }
        // Sxx stores conj(X_i) X_j, matching the baseline's CSD orientation.
        let solution = match if rank_deficient(&a){None}else{a.clone().lu().solve(&rhs)} {
            Some(solution)=>solution,
            None=>pseudo_inverse(&a,1e-15)?*rhs,
        };
        transfer.push(solution.transpose());
    }
    let frequencies=dsp::frequencies(block,rate)[1..].to_vec();
    // The solver's Sxx uses conj(X_i) X_j. Physical PSD propagation H S H*
    // uses X_i conj(X_j), hence the transpose when publishing input spectra.
    let input=sxx.into_iter().skip(1).map(|matrix|matrix.transpose()/Complex64::from(weight_sum)).collect();
    let output=syy.into_iter().skip(1).map(|matrix|matrix/Complex64::from(weight_sum)).collect();
    Ok(JointEstimate{
        transfer:MatrixSpectrum::from_matrices(frequencies.clone(),transfer)?,
        input_psd:MatrixSpectrum::from_matrices(frequencies.clone(),input)?,
        output_psd:MatrixSpectrum::from_matrices(frequencies,output)?,
        block_size:block,segments:total,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag="operation",rename_all="snake_case")]
pub enum Request {
    Estimate { inputs:Vec<Vec<f64>>, outputs:Vec<Vec<f64>>, sample_rate:f64, options:EstimateOptions },
    Diagonal { frequencies:Vec<f64>, psd:Vec<Vec<f64>> },
    FullyCorrelated { frequencies:Vec<f64>, psd:Vec<Vec<f64>>, phase:Option<Vec<Vec<f64>>> },
    Predict { transfer:MatrixSpectrum, input_psd:MatrixSpectrum },
    Invert { transfer:MatrixSpectrum, target_psd:MatrixSpectrum, regularization_floor:f64 },
    InvertIndependent { transfer:MatrixSpectrum, target_psd:Vec<Vec<f64>>, regularization_floor:f64 },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag="kind",rename_all="snake_case")]
pub enum Response {
    Matrix { spectrum:MatrixSpectrum },
    Independent { solution:IndependentSolution },
}
pub fn execute(request: &Request, cancel: &AtomicBool, progress: &mut impl FnMut(usize,usize)) -> Result<Response> {
    if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("MIMO operation cancelled".into())); }
    let spectrum = match request {
        Request::Estimate{inputs,outputs,sample_rate,options}=>estimate(inputs,outputs,*sample_rate,options,cancel,progress)?,
        Request::Diagonal{frequencies,psd}=>diagonal(frequencies,psd)?,
        Request::FullyCorrelated{frequencies,psd,phase}=>fully_correlated(frequencies,psd,phase.as_deref())?,
        Request::Predict{transfer,input_psd}=>predict(transfer,input_psd)?,
        Request::Invert{transfer,target_psd,regularization_floor}=>invert(transfer,target_psd,*regularization_floor)?,
        Request::InvertIndependent{transfer,target_psd,regularization_floor}=>
            return Ok(Response::Independent{solution:invert_independent(transfer,target_psd,*regularization_floor)?}),
    };
    Ok(Response::Matrix{spectrum})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthesized_matrix_keeps_quadrature_and_band_limits() {
        let matrix = vec![
            vec![Complex64::from(1.), Complex64::new(0., -2.)],
            vec![Complex64::new(0., 2.), Complex64::from(4.)],
        ];
        let spectrum = MatrixSpectrum { frequencies: vec![16., 128.], values: vec![matrix.clone(), matrix] };
        let cancel = AtomicBool::new(false);
        let count = 1024;
        let rate = 512.;
        let time = synthesize(&spectrum, rate, count, 2, &cancel, &mut |_, _| {}).unwrap();
        let window = vec![1.; count];
        let mut transform = Spectrum::new(count).unwrap();
        let a = transform.transform(&time[0], &window, false).unwrap();
        let b = transform.transform(&time[1], &window, false).unwrap();
        for (index, (&a, &b)) in a.iter().zip(&b).enumerate() {
            if (32..=256).contains(&index) {
                assert!((b - a * Complex64::new(0., 2.)).norm() < 1e-10);
            } else {
                assert!(a.norm() < 1e-10 && b.norm() < 1e-10);
            }
        }
        let variance = time[0].iter().map(|value| value * value).sum::<f64>() / count as f64;
        assert!((variance - 112.).abs() < 25.);
        cancel.store(true, Ordering::Relaxed);
        assert!(synthesize(&spectrum, rate, count, 2, &cancel, &mut |_, _| {}).is_err());
    }
    fn transfer() -> MatrixSpectrum {
        MatrixSpectrum { frequencies:vec![1.0,2.0],values:vec![
            vec![vec![1.0.into(),0.2.into(),Complex64::new(0.0,0.1)],
                 vec![0.1.into(),2.0.into(),0.3.into()],
                 vec![0.2.into(),0.1.into(),1.5.into()]];2] }
    }
    #[test]
    fn full_correlated_matrix_survives_forward_inverse() {
        let h=transfer();
        let source=fully_correlated(&h.frequencies,&vec![vec![3.0,2.0,1.0];2],Some(&[vec![0.2,-0.3,0.5]])).unwrap();
        let target=predict(&h,&source).unwrap();
        let (restored, adjusted) = invert_with_target_projection(&h, &target, 0.).unwrap();
        assert_eq!(adjusted, 0);
        for (a,b) in restored.values.iter().flatten().flatten().zip(source.values.iter().flatten().flatten()) {
            assert!((*a-*b).norm()<1e-9);
        }
    }
    #[test]
    fn inverse_counts_only_projected_target_bins_and_preserves_original_values() {
        let frequencies = vec![1., 2.];
        let identity = diagonal(&frequencies, &[vec![1., 1.], vec![1., 1.]]).unwrap();
        let mut target = identity.clone();
        let cross = Complex64::new(0., 2.);
        target.values[1][0][1] = cross;
        target.values[1][1][0] = cross.conj();
        let (result, adjusted) = invert_with_target_projection(&identity, &target, 0.).unwrap();
        assert_eq!(adjusted, 1);
        assert_eq!(target.values[1][0][1], cross);
        assert_eq!(result.values[0], identity.values[0]);
        assert!((result.values[1][0][0].re - 1.5).abs() < 1e-12);
        assert!((result.values[1][0][1] - Complex64::new(0., 1.5)).norm() < 1e-12);
    }
    #[test]
    fn independent_inverse_preserves_small_unitful_transfer() {
        let h=MatrixSpectrum{frequencies:vec![1.0],values:vec![vec![vec![Complex64::new(1e-8,0.0)]]]};
        let result=invert_independent(&h,&[vec![2e-16]],0.0).unwrap();
        assert!((result.input_psd[0][0]-2.0).abs()<1e-12);
    }
    #[test]
    fn joint_estimation_keeps_correlated_inputs_and_gain() {
        let mut seed=17u32;
        let mut noise=||{seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);seed as f64/u32::MAX as f64-0.5};
        let a:Vec<_>=(0..8192).map(|_|noise()).collect();
        let b:Vec<_>=a.iter().map(|v|v*0.6+noise()*0.8).collect();
        let y:Vec<_>=a.iter().zip(&b).map(|(a,b)|2.0*a-3.0*b).collect();
        let result=estimate(&[a,b],&[y],1024.0,&EstimateOptions{block_size:512,overlap_percent:50.0,
            regularization_floor:0.0},&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        for matrix in result.values {
            assert!((matrix[0][0]-Complex64::new(2.0,0.0)).norm()<1e-9);
            assert!((matrix[0][1]-Complex64::new(-3.0,0.0)).norm()<1e-9);
        }
    }
    #[test]
    fn identical_inputs_have_a_stable_minimum_norm_solution() {
        let values:Vec<_>=(0..4096).map(|i|(i as f64*0.113).sin()+(i as f64*0.057).cos()).collect();
        let output=values.iter().map(|v|v*3.0).collect();
        let result=estimate(&[values.clone(),values],&[output],1024.0,&EstimateOptions{
            block_size:256,overlap_percent:0.0,regularization_floor:0.0},
            &AtomicBool::new(false),&mut|_,_|{}).unwrap();
        for matrix in result.values {
            for coefficient in &matrix[0]{assert!((*coefficient-Complex64::new(1.5,0.0)).norm()<1e-8);}
        }
    }
}
