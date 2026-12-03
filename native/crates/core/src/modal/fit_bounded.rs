use crate::{Error, Result};
use nalgebra::{DMatrix, DVector, SymmetricEigen};

const TOLERANCE: f64 = 1e-10;
const MAX_EVALUATIONS: usize = 80;

pub(super) fn refine(
    mut x: DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    residual: impl Fn(&DVector<f64>) -> Result<DVector<f64>>,
    progress: &mut impl FnMut(usize, &str),
) -> Result<(DVector<f64>, bool)> {
    // Modal parameter bounds are positive, so stepping the IEEE representation moves toward the interior.
    let inner_lower = lower.map(|value| f64::from_bits(value.to_bits() + 1));
    let inner_upper = upper.map(|value| f64::from_bits(value.to_bits() - 1));
    for i in 0..x.len() {
        if inner_lower[i] > inner_upper[i] {
            return Err(Error::Invalid("模态精修的约束区间过窄".into()));
        }
        let margin = 1e-10 * lower[i].max(upper[i]).max(1.);
        let margin = margin.min(0.5 * (upper[i] - lower[i]));
        x[i] = x[i]
            .clamp(lower[i] + margin, upper[i] - margin)
            .clamp(inner_lower[i], inner_upper[i]);
    }
    let mut errors = residual(&x)?;
    let mut cost = 0.5 * errors.norm_squared();
    let mut evaluations = 1;
    let mut inverse_scale = DVector::zeros(x.len());
    let mut radius = 0.;
    while evaluations < MAX_EVALUATIONS {
        let mut jacobian = DMatrix::zeros(errors.len(), x.len());
        for i in 0..x.len() {
            let h = f64::EPSILON.sqrt() * x[i].abs().max(1.);
            let mut sample = x.clone();
            sample[i] = if x[i] + h <= inner_upper[i] {
                x[i] + h
            } else if x[i] - h >= inner_lower[i] {
                x[i] - h
            } else if inner_upper[i] - x[i] >= x[i] - inner_lower[i] {
                inner_upper[i]
            } else {
                inner_lower[i]
            };
            let delta = sample[i] - x[i];
            if delta == 0. {
                continue;
            }
            let derivative = (residual(&sample)? - &errors) / delta;
            inverse_scale[i] = derivative.norm().max(inverse_scale[i]);
            jacobian.set_column(i, &derivative);
        }
        let gradient = jacobian.transpose() * &errors;
        let mut distance = DVector::from_element(x.len(), 1.);
        let mut direction = DVector::zeros(x.len());
        for i in 0..x.len() {
            if gradient[i] < 0. {
                distance[i] = upper[i] - x[i];
                direction[i] = -1.;
            } else if gradient[i] > 0. {
                distance[i] = x[i] - lower[i];
                direction[i] = 1.;
            }
        }
        let optimality = gradient.component_mul(&distance).amax();
        if optimality < TOLERANCE {
            return Ok((x, true));
        }

        // Scale by the Jacobian columns and the distance to the bound in the descent direction.
        let scale = inverse_scale.map(|value| if value > 0. { value.recip() } else { 1. });
        let transform = DVector::from_fn(x.len(), |i, _| {
            if direction[i] == 0. {
                scale[i]
            } else {
                (distance[i] * scale[i]).sqrt()
            }
        });
        if evaluations == 1 {
            radius = x.component_div(&transform).norm();
            if radius == 0. {
                radius = 1.;
            }
        }
        let scaled_gradient = gradient.component_mul(&transform);
        for i in 0..x.len() {
            jacobian.column_mut(i).scale_mut(transform[i]);
        }
        let mut hessian = jacobian.transpose() * jacobian;
        for i in 0..x.len() {
            hessian[(i, i)] += gradient[i] * direction[i] * scale[i];
        }
        let Some(eigen) = SymmetricEigen::try_new(hessian.clone(), f64::EPSILON, 1_000) else {
            return Ok((x, false));
        };
        let spectral_gradient = eigen.eigenvectors.transpose() * &scaled_gradient;
        let interior = 0.995_f64.max(1. - optimality);
        while evaluations < MAX_EVALUATIONS {
            let unconstrained =
                &eigen.eigenvectors * trust_step(&eigen.eigenvalues, &spectral_gradient, radius);
            let step = choose_step(
                &x,
                lower,
                upper,
                &transform,
                &scaled_gradient,
                &hessian,
                unconstrained,
                radius,
                interior,
            );
            let step_norm = step.norm();
            let cost_prediction = -quadratic(&hessian, &scaled_gradient, &step);
            let physical_step = step.component_mul(&transform);
            let mut candidate = &x + &physical_step;
            for i in 0..candidate.len() {
                candidate[i] = candidate[i].clamp(inner_lower[i], inner_upper[i]);
            }
            let next_errors = residual(&candidate)?;
            let next_cost = 0.5 * next_errors.norm_squared();
            let reduction = cost - next_cost;
            evaluations += 1;
            progress(
                70 + evaluations * 25 / MAX_EVALUATIONS,
                "联合拟合模态留数与带外残余项",
            );
            let ratio = if cost_prediction > 0. {
                reduction / cost_prediction
            } else if cost_prediction == 0. && reduction == 0. {
                1.
            } else {
                0.
            };
            if ratio < 0.25 {
                radius = 0.25 * step_norm;
            } else if ratio > 0.75 && step_norm > 0.95 * radius {
                radius *= 2.;
            }
            let converged = (reduction.abs() < TOLERANCE * cost && ratio > 0.25)
                || physical_step.norm() < TOLERANCE * (TOLERANCE + x.norm());
            if reduction > 0. {
                x = candidate;
                errors = next_errors;
                cost = next_cost;
                if converged {
                    return Ok((x, true));
                }
                break;
            }
            if converged {
                return Ok((x, true));
            }
        }
    }
    Ok((x, false))
}

// The trust-region subproblem is diagonal in the eigenspace of the scaled Hessian.
fn trust_step(eigenvalues: &DVector<f64>, gradient: &DVector<f64>, radius: f64) -> DVector<f64> {
    if radius <= 0. {
        return DVector::zeros(gradient.len());
    }
    let damping_step = |damping: f64| {
        DVector::from_iterator(
            gradient.len(),
            eigenvalues
                .iter()
                .zip(gradient)
                .map(|(&value, &gradient)| -gradient / (value.max(0.) + damping)),
        )
    };
    if eigenvalues.min() > 0. {
        let step = damping_step(0.);
        if step.norm() <= radius {
            return step;
        }
    }
    let mut low = 0.;
    let mut high = gradient.norm() / radius;
    for _ in 0..54 {
        let damping = 0.5 * (low + high);
        let norm_squared: f64 = eigenvalues
            .iter()
            .zip(gradient)
            .map(|(&value, &gradient)| (gradient / (value.max(0.) + damping)).powi(2))
            .sum();
        if norm_squared > radius * radius {
            low = damping;
        } else {
            high = damping;
        }
    }
    damping_step(high)
}

fn quadratic(hessian: &DMatrix<f64>, gradient: &DVector<f64>, step: &DVector<f64>) -> f64 {
    gradient.dot(step) + 0.5 * step.dot(&(hessian * step))
}

fn box_stride(
    x: &DVector<f64>,
    step: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
) -> DVector<f64> {
    DVector::from_fn(x.len(), |i, _| {
        if step[i] > 0. {
            (upper[i] - x[i]) / step[i]
        } else if step[i] < 0. {
            (lower[i] - x[i]) / step[i]
        } else {
            f64::INFINITY
        }
    })
}

fn line_stride(
    hessian: &DMatrix<f64>,
    gradient: &DVector<f64>,
    direction: &DVector<f64>,
    lower: f64,
    upper: f64,
) -> f64 {
    let curvature = direction.dot(&(hessian * direction));
    let slope = gradient.dot(direction);
    if curvature > 0. {
        (-slope / curvature).clamp(lower, upper)
    } else if slope < 0. {
        upper
    } else {
        lower
    }
}

#[allow(clippy::too_many_arguments)]
fn choose_step(
    x: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    transform: &DVector<f64>,
    gradient: &DVector<f64>,
    hessian: &DMatrix<f64>,
    step: DVector<f64>,
    radius: f64,
    interior: f64,
) -> DVector<f64> {
    let physical = step.component_mul(transform);
    let bounds = box_stride(x, &physical, lower, upper);
    let first_hit = bounds.min();
    if first_hit >= 1. {
        return step;
    }
    let boundary = &step * first_hit;
    let mut best = &boundary * interior;
    let mut best_cost = quadratic(hessian, gradient, &best);

    let mut reflected = step;
    for (component, &bound) in reflected.iter_mut().zip(&bounds) {
        if bound == first_hit {
            *component = -*component;
        }
    }
    let x_boundary = x + boundary.component_mul(transform);
    let reflected_bound = box_stride(
        &x_boundary,
        &reflected.component_mul(transform),
        lower,
        upper,
    )
    .min();
    let direction_norm_squared = reflected.norm_squared();
    let projection = boundary.dot(&reflected);
    let margin = (radius * radius - boundary.norm_squared()).max(0.);
    let region_bound = ((projection * projection + direction_norm_squared * margin).sqrt()
        - projection)
        / direction_norm_squared;
    let limit = reflected_bound.min(region_bound);
    if limit > 0. {
        let start = (1. - interior) * first_hit / limit;
        let end = if reflected_bound <= region_bound {
            interior * reflected_bound
        } else {
            region_bound
        };
        if start <= end {
            let shifted = gradient + hessian * &boundary;
            let reflected_step =
                &boundary + &reflected * line_stride(hessian, &shifted, &reflected, start, end);
            let cost = quadratic(hessian, gradient, &reflected_step);
            if cost < best_cost {
                best = reflected_step;
                best_cost = cost;
            }
        }
    }

    let descent = -gradient;
    let region_limit = radius / descent.norm();
    let bound = box_stride(x, &descent.component_mul(transform), lower, upper).min();
    let limit = if bound < region_limit {
        interior * bound
    } else {
        region_limit
    };
    let steepest = &descent * line_stride(hessian, gradient, &descent, 0., limit.max(0.));
    if quadratic(hessian, gradient, &steepest) < best_cost {
        steepest
    } else {
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refines_coupled_parameters_at_both_bounds() {
        let lower = DVector::from_vec(vec![0.2, 0.1]);
        let upper = DVector::from_vec(vec![1., 0.9]);
        let seed = DVector::from_vec(vec![0.5, 0.5]);
        let (solution, converged) = refine(
            seed,
            &lower,
            &upper,
            |x| {
                Ok(DVector::from_vec(vec![
                    2. * x[0] + x[1] - 4.,
                    x[0] - 3. * x[1] - 2.,
                ]))
            },
            &mut |_, _| {},
        )
        .unwrap();
        assert!(converged);
        assert!(solution[0] < upper[0] && solution[0] > upper[0] - 1e-9);
        assert!(solution[1] > lower[1] && solution[1] < lower[1] + 1e-9);
    }
}
