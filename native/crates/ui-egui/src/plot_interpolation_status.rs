use vna_core::{resample::PlotGrid, units::format_significant};

pub(super) fn completed(grid: PlotGrid, curves: usize) -> String {
    let specification = match grid {
        PlotGrid::Frequency { step_hz } => format!("{} Hz", format_significant(step_hz, 6)),
        PlotGrid::TimeStep { step_s, duration_s } => {
            format!(
                "{} s / {} s",
                format_significant(step_s, 6),
                format_significant(duration_s, 6)
            )
        }
        PlotGrid::TimePoints { count, .. } => {
            return format!("已按 {count} 点插值 {curves} 条曲线");
        }
    };
    format!("已按 {specification} 插值 {curves} 条曲线")
}
