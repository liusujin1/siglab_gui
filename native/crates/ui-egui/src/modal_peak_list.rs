use super::{peak_rules, ModalViewState};
use vna_ui::runtime::Snapshot;

impl ModalViewState {
    pub(super) fn render_candidate_list(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) -> Option<f64> {
        let details = self.visible_candidates(snapshot);
        let rows = peak_rules::candidate_rows(&self.manual_candidates, self.automatic_candidates());
        let current = peak_rules::selected_row(&rows, self.frequency_applied.then_some(self.target_freq_hz));
        let mut selected = None;
        egui::ScrollArea::vertical()
            .id_source("modal_cand_list_scroll")
            .max_height(210.)
            .min_scrolled_height(50.)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (position, row) in rows.iter().enumerate() {
                    let frequency = row.frequency;
                    let number = format_frequency(frequency);
                    let mut text = match row.number {
                        Some(index) => format!("{index:02}: {number} Hz"),
                        None => format!("[手动] {number} Hz"),
                    };
                    let mut tooltip = String::new();
                    if let Some((result, candidate)) = details.and_then(|result| result.candidates.iter()
                        .find(|candidate| (candidate.frequency_hz - frequency).abs() <= 1e-8 + 1e-7 * frequency.abs())
                        .map(|candidate| (result, candidate))) {
                        let state = if self.candidates_stale || result.stale { "待更新" }
                            else if candidate.confirmed { "交叉支持" } else { "候选" };
                        let methods = candidate.methods.join(" + ");
                        if row.number.is_some() {
                            text.push_str(&format!(" [{state} · {methods}]"));
                        }
                        let channels = candidate.channels.iter().filter_map(|&index| result.labels.get(index))
                            .map(String::as_str).collect::<Vec<_>>().join("\n");
                        tooltip = format!("{state} | {methods}\n连续稳定阶次：{}\n{channels}", candidate.stable_orders);
                    }
                    let response = ui.add_enabled(!snapshot.busy, egui::SelectableLabel::new(current == Some(position), text));
                    let response = if tooltip.is_empty() { response } else { response.on_hover_text(tooltip) };
                    if response.clicked() && current != Some(position) {
                        selected = Some(frequency);
                    }
                }
            });
        selected
    }
}

fn format_frequency(frequency: f64) -> String {
    let scientific = format!("{frequency:.7e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else { return scientific };
    let Ok(exponent) = exponent.parse::<i32>() else { return scientific };
    let trim = |value: &str| {
        value.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    if (-4..8).contains(&exponent) {
        let decimals = (7 - exponent) as usize;
        let rounded = format!("{frequency:.decimals$}");
        if decimals == 0 { rounded } else { trim(&rounded) }
    } else {
        format!("{}e{exponent:+03}", trim(mantissa))
    }
}
