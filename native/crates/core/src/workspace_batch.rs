#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchStep {
    Waiting,
    Running,
    Complete,
    Warning(String),
    Failed(String),
    Cancelled,
}

impl BatchStep {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Waiting => "等待",
            Self::Running => "计算中",
            Self::Complete => "完成",
            Self::Warning(_) => "警告",
            Self::Failed(_) => "失败",
            Self::Cancelled => "已取消",
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::Warning(detail) | Self::Failed(detail) => detail,
            Self::Cancelled => "用户取消任务",
            _ => "",
        }
    }
}

pub(super) fn collect<T, E: std::fmt::Display>(
    targets: &[u64],
    cancelled: impl Fn() -> bool,
    cancel_error: impl Fn() -> E,
    mut observe: Option<&mut dyn FnMut(usize, BatchStep)>,
    mut calculate: impl FnMut(u64) -> Result<(T, Option<String>), E>,
) -> Result<Vec<T>, E> {
    let mut output = Vec::new();
    for (index, &target) in targets.iter().enumerate() {
        if cancelled() {
            let Some(observer) = &mut observe else { return Err(cancel_error()) };
            for row in index..targets.len() {
                observer(row, BatchStep::Cancelled);
            }
            break;
        }
        if let Some(observer) = &mut observe {
            observer(index, BatchStep::Running);
        }
        match calculate(target) {
            Ok((result, warning)) => {
                output.push(result);
                if let Some(observer) = &mut observe {
                    observer(index, warning.map_or(BatchStep::Complete, BatchStep::Warning));
                }
            }
            Err(error) => {
                let Some(observer) = &mut observe else { return Err(error) };
                observer(index, BatchStep::Failed(error.to_string()));
            }
        }
    }
    if observe.is_none() && cancelled() {
        return Err(cancel_error());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn cancel_after_current_target_retains_successes_and_skips_pending_targets() {
        let cancel = Cell::new(false);
        let mut history = Vec::new();
        let results = collect(
            &[10, 20, 30, 40],
            || cancel.get(),
            || "cancelled",
            Some(&mut |index, step| history.push((index, step))),
            |target| match target {
                10 => Err("invalid spectrum"),
                20 => {
                    cancel.set(true);
                    Ok((target, Some("power warning".into())))
                }
                _ => unreachable!("cancelled targets must not calculate"),
            },
        ).unwrap();
        assert_eq!(results, [20]);
        assert_eq!(history, [
            (0, BatchStep::Running),
            (0, BatchStep::Failed("invalid spectrum".into())),
            (1, BatchStep::Running),
            (1, BatchStep::Warning("power warning".into())),
            (2, BatchStep::Cancelled),
            (3, BatchStep::Cancelled),
        ]);
    }
}
