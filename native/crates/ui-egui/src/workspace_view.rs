use crate::{
    curve_edit_history::{ControlPoints, CurveEditHistory, HistoryStep, ProfileChange},
    dialogs,
    mimo_view::MimoViewState,
    plot::{workspace_plot_buttons, AnalysisPlotMode, PlotPanelState},
    theme::{self, Palette},
    workspace_operation_view::OperationView,
    workspace_parameters::{frequency_limits, optional_number, FrequencyError, Scalar},
    workspace_slot_picker::{Outcome as SlotOutcome, Picker as SlotPicker},
    workspace_slot_selection::{preferred_transfer, Row as SlotRow},
    workspace_target_selection::{TargetKey, TargetSelection},
};
use egui_plot::PlotPoint;
use std::{collections::BTreeSet, sync::{mpsc, Arc}, time::{Duration, Instant}};
use vna_core::{
    analysis::AnalysisOptions,
    curves::{self, DerivationOptions, Direction as DeriveDir},
    ground::RealCurve,
    traces::TraceKind,
    vc,
    workspace::{
        batch::BatchStep,
        verification::{self, MetricKind},
        BatchDerivation, Command as WsCommand, CurveData, DerivationTarget, PsdResult, WorkspaceCurve,
    },
};
use vna_ui::{
    mimo_display::MimoDisplay,
    runtime::{BatchReport, DatasetCurveSource, LoadReport, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest},
    workspace_display::{Options as WorkspaceDisplayOptions, Preview as WorkspacePreview},
    workspace_export::Prepared,
    workspace_input::{manual_transfer_command, BatchSettings, DerivationSource, InputChoice, MANUAL_TRANSFER_NAME},
};
use vna_formats::workspace::DerivationRecipe;
use vna_formats::project::WorkspaceControls;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WsRightTab {
    Parameters,
    DbEditor,
    Operations,
    TimeFilter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotChoice {
    Transfer(u64),
    ManualTransfer,
    Target(DerivationTarget),
    Dataset(DerivationSource),
}

enum PendingTransfer {
    Preparing { source: DerivationSource, selection: mpsc::Receiver<(u64, u64)> },
    Committed { source: DerivationSource, revision: u64, id: u64 },
}

#[cfg(test)]
mod tests {
    use super::*;
    use vna_core::workspace::DerivationTarget::{Curve, Vc};
    use vna_ui::runtime::MimoDatasetPsd;

    #[test]
    fn workspace_curve_table_selects_whole_rows_and_keeps_source_header_when_scrolling() {
        let curves: Vec<_> = (1..=20).map(|id| WorkspaceCurve {
            id,
            name: format!("Curve {id}"),
            trace: TraceKind::Time,
            unit: "V".into(),
            data: CurveData::real(RealCurve { x: vec![0., 1.], y: vec![0., 1.] }),
            provenance: vna_core::workspace::Provenance {
                source_files: vec![format!("Source {id}.vna")],
                ..Default::default()
            },
            nonpositive_clipped: false,
        }).collect();
        let snapshot = Snapshot::default();
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let ctx = egui::Context::default();
        let mut state = WorkspaceViewState::default();
        let draw = |state: &mut WorkspaceViewState, events| {
            ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_max_width(300.);
                    render_workspace_curve_table(ui, state, &curves, &snapshot, &runtime, Palette::of(false));
                });
            }).shapes
        };
        draw(&mut state, vec![]);
        let shapes = draw(&mut state, vec![]);
        let header = plot_position(&shapes, "来源");
        let source = plot_position(&shapes, "Source 1.vna");
        let pointer = |pressed| egui::Event::PointerButton {
            pos: source, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        draw(&mut state, vec![egui::Event::PointerMoved(source), pointer(true)]);
        draw(&mut state, vec![pointer(false)]);
        assert_eq!(state.selected_ids, BTreeSet::from([1]));
        draw(&mut state, vec![]);
        let key = |key, modifiers| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers,
        };
        draw(&mut state, vec![key(egui::Key::ArrowDown, egui::Modifiers::SHIFT)]);
        assert_eq!(state.selected_ids, BTreeSet::from([1, 2]));
        draw(&mut state, vec![key(egui::Key::End, egui::Modifiers::NONE)]);
        assert_eq!(state.curve_table_selection.current_id(), Some(&2));
        draw(&mut state, vec![key(egui::Key::End, egui::Modifiers::COMMAND)]);
        assert_eq!(state.curve_table_selection.current_id(), Some(&20));
        assert_eq!(state.selected_ids, BTreeSet::from([1, 2]));
        let end = draw(&mut state, vec![]);
        assert_eq!(plot_position(&end, "来源"), header);
        assert!(plot_position(&end, "Curve 20").y > header.y);
    }

    fn plot_position(shapes: &[egui::epaint::ClippedShape], label: &str) -> egui::Pos2 {
        crate::plot::tests::shape_label(shapes, label).unwrap_or_else(|| panic!("Missing {label}"))
    }

    #[test]
    fn current_selection_buttons_apply_the_search_result_and_allow_cancellation() {
        let mut snapshot = Snapshot::default();
        for (id, name, trace) in [
            (1, "First transfer", TraceKind::Frf),
            (2, "Top transfer", TraceKind::Frf),
            (3, "Base input", TraceKind::Psd),
        ] {
            Arc::make_mut(&mut snapshot.workspace).curves.push(WorkspaceCurve {
                id,
                name: name.into(),
                trace,
                unit: "V/V".into(),
                data: CurveData::real(RealCurve { x: vec![10., 20.], y: vec![1., 1.] }),
                provenance: Default::default(),
                nonpositive_clipped: false,
            });
        }
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let mut workspace = WorkspaceViewState::default();
        let mut mimo = MimoViewState::default();
        let context = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let mut paint = |events| {
            let output = context.run(
                egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_workspace_page(
                            ui,
                            &mut workspace,
                            &snapshot,
                            &runtime,
                            Palette::of(false),
                            &mut None,
                            &mut mimo,
                            MimoDisplay {
                                quantity: vna_core::ground::Quantity::Original,
                                highpass: None,
                            },
                            |_, _| {},
                        );
                    });
                },
            );
            let selection = (workspace.right_id, workspace.left_target, workspace.slot_picker.is_some());
            (output, selection)
        };
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let positions = |output: &egui::FullOutput, label| {
            output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    Some(text.pos + text.galley.size() / 2.)
                }
                _ => None,
            }).collect::<Vec<_>>()
        };
        paint(vec![]);
        let buttons = positions(&paint(vec![]).0, "选择");
        assert_eq!(buttons.len(), 2);
        for (button, query, confirmation, expected) in [
            (buttons[0], "Top transfer", egui::Key::Enter, (Some(2), Some(Curve(3)), false)),
            (buttons[1], "VC C", egui::Key::Escape, (Some(2), Some(Curve(3)), false)),
            (buttons[1], "VC C", egui::Key::Enter, (Some(2), Some(Vc(vc::Level::C)), false)),
        ] {
            paint(vec![egui::Event::PointerMoved(button), pointer(button, true)]);
            let (_, (_, _, open)) = paint(vec![pointer(button, false)]);
            assert!(open);
            let (dialog, _) = paint(vec![]);
            assert!(!positions(&dialog, "选择数据").is_empty());
            paint(vec![egui::Event::Text(query.into())]);
            paint(vec![key(confirmation)]);
            let (output, selection) = paint(vec![]);
            assert_eq!(selection, expected, "after searching {query} and pressing {confirmation:?}");
            assert!(positions(&output, "选择数据").is_empty());
        }
    }

    #[test]
    fn workspace_data_manager_deletes_multiple_sources_without_switching_to_survivors() {
        use std::time::{Duration, Instant};

        let directory = std::env::temp_dir().join(format!("vna-data-manager-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let paths: Vec<_> = ["first", "second", "third"].into_iter().map(|name| {
            let path = directory.join(format!("{name}.csv"));
            let mut data = String::from("time_s,A[V]\n");
            for i in 0..128 {
                data.push_str(&format!("{},{}\n", f64::from(i) / 1024., (f64::from(i) * 0.13).sin()));
            }
            std::fs::write(&path, data).unwrap();
            path
        }).collect();
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        runtime.request(Request::LoadMany { paths: paths.clone() });
        let wait = |dataset_count, table_count| {
            let start = Instant::now();
            loop {
                let snapshot = runtime.snapshot();
                if !snapshot.busy && snapshot.datasets.len() == dataset_count && snapshot.tables.len() == table_count {
                    return snapshot;
                }
                assert!(start.elapsed() < Duration::from_secs(10),
                    "expected {dataset_count} datasets/{table_count} tables, got {}/{}: {} {:?}",
                    snapshot.datasets.len(), snapshot.tables.len(), snapshot.status, snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let initial = wait(3, 0);
        assert_eq!(initial.active_dataset, Some(initial.datasets[2].id));
        let context = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let mut workspace = WorkspaceViewState::default();
        let mut mimo = MimoViewState::default();
        let mut paint = |events: Vec<_>| {
            let modifiers = events.iter().find_map(|event| match event {
                egui::Event::PointerButton { modifiers, .. } | egui::Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            }).unwrap_or_default();
            context.run(egui::RawInput { screen_rect: Some(screen), events, modifiers, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let snapshot = runtime.snapshot();
                    render_workspace_page(ui, &mut workspace, &snapshot, &runtime, Palette::of(false), &mut None, &mut mimo,
                        MimoDisplay { quantity: vna_core::ground::Quantity::Original, highpass: None }, |_, _| {});
                });
            })
        };
        // The foreground dialog and the workspace underneath can show the same filename.
        let position = |output: egui::FullOutput, label: &str| output.shapes.iter().rev().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
            _ => None,
        }).unwrap_or_else(|| panic!("label not drawn: {label}"));
        let pointer = |pos, pressed, modifiers| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers,
        };
        let key = |key, modifiers| egui::Event::Key {
            key, physical_key: Some(key), pressed: true, repeat: false, modifiers,
        };
        let open = position(paint(vec![]), "管理数据");
        paint(vec![egui::Event::PointerMoved(open), pointer(open, true, egui::Modifiers::NONE)]);
        paint(vec![pointer(open, false, egui::Modifiers::NONE)]);
        for code in [egui::Key::A, egui::Key::ArrowDown, egui::Key::Space] {
            paint(vec![key(code, egui::Modifiers::CTRL)]);
        }
        let delete = position(paint(vec![]), "删除选中数据");
        paint(vec![egui::Event::PointerMoved(delete), pointer(delete, true, egui::Modifiers::NONE)]);
        paint(vec![pointer(delete, false, egui::Modifiers::NONE)]);
        let final_state = wait(1, 0);
        assert_eq!(final_state.datasets[0].source, paths[0]);
        assert!(final_state.active_dataset.is_none() && final_state.dataset.is_none());
        assert!(Arc::ptr_eq(&initial.workspace, &final_state.workspace));
        assert_eq!(final_state.status, "已删除 2 个数据；图像将在下次绘图时刷新");
        position(paint(vec![]), "first.csv");

        let frequency_table = directory.join("frequency.csv");
        std::fs::write(&frequency_table, b"# plot_kind=psd\nfrequency_hz,A[V^2/Hz]\n1,4\n2,6\n3,9\n").unwrap();
        runtime.request(Request::Load { path: frequency_table.clone() });
        let imported = wait(1, 1);
        assert_eq!(imported.active_table, Some(imported.datasets[0].id));
        assert!(!imported.workspace_lower.is_empty());
        for (label, modifiers) in [("first.csv", egui::Modifiers::NONE), ("frequency.csv", egui::Modifiers::CTRL)] {
            let pos = position(paint(vec![]), label);
            paint(vec![egui::Event::PointerMoved(pos), pointer(pos, true, modifiers)]);
            paint(vec![pointer(pos, false, modifiers)]);
        }
        paint(vec![key(egui::Key::ArrowUp, egui::Modifiers::CTRL)]);
        paint(vec![key(egui::Key::Space, egui::Modifiers::CTRL)]);
        let delete = position(paint(vec![]), "删除选中数据");
        paint(vec![egui::Event::PointerMoved(delete), pointer(delete, true, egui::Modifiers::NONE)]);
        paint(vec![pointer(delete, false, egui::Modifiers::NONE)]);
        let without_table = wait(1, 0);
        assert!(without_table.active_table.is_none());
        assert_eq!(without_table.datasets[0].source, paths[0]);
        assert!(without_table.workspace_lower.is_empty());
        assert!(without_table.workspace.curves.is_empty());
        let closed = paint(vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert!(!closed.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(text) if text.galley.job.text == "删除选中数据")));
        std::fs::remove_file(frequency_table).unwrap();
        for path in paths {
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn calculation_uses_only_compatible_workspace_targets() {
        let curves = [TraceKind::Time, TraceKind::Coherence, TraceKind::Frf, TraceKind::Psd]
            .into_iter().enumerate().map(|(index, trace)| WorkspaceCurve {
                id: index as u64 + 1, name: index.to_string(), trace, unit: "V".into(),
                data: CurveData::real(RealCurve { x: vec![1., 2.], y: vec![1., 1.] }),
                provenance: Default::default(), nonpositive_clipped: false,
            }).collect::<Vec<_>>();
        let mut state = WorkspaceViewState::default();
        state.batch_targets.replace(vec![Curve(1), Curve(2), Curve(3), Curve(4)]);
        assert_eq!(state.derivation_targets(&curves, true), [Curve(4)]);
        state.derive_result = PsdResult::ApproximateTime;
        assert_eq!(state.derivation_targets(&curves, false), [Curve(4)]);
        assert_eq!(state.derivation_targets(&curves, true), [Curve(1), Curve(4)]);
        state.derive_trace = TraceKind::Time;
        assert!(state.derivation_targets(&curves, false).is_empty());
        assert_eq!(state.derivation_targets(&curves, true), [Curve(1)]);
        state.batch_targets.replace(Vec::new());
        state.left_target = Some(Curve(2));
        assert!(state.derivation_targets(&curves, true).is_empty());
    }

    #[test]
    fn batch_targets_keep_qt_order_and_do_not_act_on_workspace_selection() {
        use vna_ui::workspace_input::DatasetInput;

        let mut state = WorkspaceViewState::default();
        let first = DatasetInput { dataset: 8, channel: 0 };
        let second = DatasetInput { dataset: 17, channel: 0 };
        let choices = [
            InputChoice { source: first, label: "Floor.csv+ch1".into() },
            InputChoice { source: second, label: "Floor.csv+ch1#2".into() },
        ];
        let rows: Vec<_> = state.derivation_rows(&[], &choices, true).into_iter()
            .map(|(target, _)| target).take(5).collect();
        assert_eq!(rows, [
            DerivationTarget::Dataset { dataset: 8, channel: 0 },
            DerivationTarget::Dataset { dataset: 17, channel: 0 },
            Vc(vc::Level::A), Vc(vc::Level::B), Vc(vc::Level::C),
        ]);
        state.selected_ids.insert(5);
        state.select_derivation_target(rows[3]);
        state.batch_targets.click(&rows, 0, true, false);
        assert_eq!(state.batch_targets.selected(), [rows[3], rows[0]]);
        state.batch_targets.click(&rows, 2, false, true);
        assert_eq!(state.batch_targets.selected(), [rows[3], rows[0], rows[1], rows[2]]);
        state.batch_targets.click(&rows, 1, false, true);
        assert_eq!(state.batch_targets.selected(), [rows[3], rows[0], rows[1]]);
        state.select_derivation_target(rows[2]);
        assert_eq!(state.batch_targets.selected(), [rows[2]]);
        assert_eq!(state.left_target, Some(rows[2]));
        assert_eq!(state.selected_ids, BTreeSet::from([5]));
    }

    #[test]
    fn upward_batch_range_refreshes_left_target_only_when_the_selected_set_changes() {
        let rows = vc::LEVELS.map(Vc);
        let mut state = WorkspaceViewState::default();
        state.select_derivation_target(rows[0]);
        state.click_derivation_target(&rows, 0, egui::Modifiers::NONE);
        state.click_derivation_target(&rows, 3, egui::Modifiers::COMMAND);
        state.click_derivation_target(&rows, 0, egui::Modifiers::SHIFT);
        assert_eq!(state.left_target, Some(rows[3]));
        assert_eq!(state.batch_targets.selected(), [rows[3], rows[0], rows[1], rows[2]]);
        state.click_derivation_target(&rows, 2, egui::Modifiers::SHIFT);
        assert_eq!(state.left_target, Some(rows[0]));
        assert_eq!(state.batch_targets.selected(), [rows[0], rows[3], rows[2]]);
    }

    #[test]
    fn batch_list_keys_move_the_current_row_and_keep_ordered_selection() {
        let context = egui::Context::default();
        let ids = vc::LEVELS.map(Vc);
        let candidates: Vec<_> = ids.into_iter().enumerate()
            .map(|(index, id)| (id, format!("Target {index}"))).collect();
        let mut state = WorkspaceViewState::default();
        let other = egui::Id::new("other_control");
        let mut text = String::new();
        let mut paint = |state: &mut WorkspaceViewState, events| {
            context.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    state.render_batch_targets(ui, &candidates);
                    ui.add(egui::TextEdit::singleline(&mut text).id(other));
                });
            })
        };
        let first = paint(&mut state, vec![]).shapes.into_iter().find_map(|shape| {
            if let egui::Shape::Text(text) = shape.shape {
                (text.galley.text() == "Target 0").then_some(text.pos + text.galley.size() / 2.)
            } else {
                None
            }
        }).unwrap();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: first, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let key = |key, modifiers| egui::Event::Key {
            key, physical_key: Some(key), pressed: true, repeat: false, modifiers,
        };
        paint(&mut state, vec![egui::Event::PointerMoved(first), pointer(true)]);
        paint(&mut state, vec![pointer(false)]);
        paint(&mut state, vec![key(egui::Key::ArrowDown, egui::Modifiers::COMMAND)]);
        assert_eq!(state.batch_targets.current_index(&ids), Some(1));
        assert_eq!(state.batch_targets.selected(), [ids[0]]);
        paint(&mut state, vec![key(egui::Key::Space, egui::Modifiers::COMMAND)]);
        paint(&mut state, vec![key(egui::Key::ArrowDown, egui::Modifiers::SHIFT)]);
        assert_eq!(state.batch_targets.selected(), [ids[0], ids[1], ids[2]]);
        assert_eq!(state.left_target, Some(ids[0]));
        context.memory_mut(|memory| memory.request_focus(other));
        paint(&mut state, vec![key(egui::Key::End, egui::Modifiers::NONE)]);
        assert_eq!(state.batch_targets.current_index(&ids), Some(2));
        assert_eq!(state.batch_targets.selected(), [ids[0], ids[1], ids[2]]);
    }

    #[test]
    fn clearing_an_imported_psd_profile_keeps_it_cleared_on_the_next_calculation() {
        let label = "载荷 A -> 顶部估算";
        let control = RealCurve { x: vec![10., 50.], y: vec![3., 4.] };
        let mut state = WorkspaceViewState::default();
        state.recipe_options = Some((17, DeriveDir::BaseToTop, DerivationOptions {
            result_psd_profile: Some(curves::ResultPsdProfile { label: label.into(), control: control.clone() }),
            ..Default::default()
        }));
        let mut curve = WorkspaceCurve {
            id: 20, name: "result".into(), trace: TraceKind::Psd, unit: "N^2/Hz".into(),
            data: CurveData::real(RealCurve { x: vec![10., 50.], y: vec![1., 1.] }),
            provenance: Default::default(), nonpositive_clipped: false,
        };
        curve.provenance.metadata.insert("result_psd_profile_label".into(), label.into());
        curve.provenance.metadata.insert("result_psd_control_points".into(), serde_json::Value::Null);
        state.sync_recipe_psd_profile(&curve);
        assert!(state.derivation_options(17).unwrap().result_psd_profile.is_none());
        curve.provenance.metadata.insert("result_psd_control_points".into(), serde_json::to_value(&control).unwrap());
        state.sync_recipe_psd_profile(&curve);
        assert_eq!(state.derivation_options(17).unwrap().result_psd_profile.unwrap().control, control);
    }

    #[test]
    fn slow_batch_progress_accepts_cancel_and_resets_for_the_next_batch() {
        use vna_ui::runtime::BatchRow;

        let now = Instant::now();
        let mut progress = BatchProgress::default();
        let mut report = BatchReport {
            rows: vec![
                BatchRow { label: "有效输入".into(), status: BatchStep::Complete },
                BatchRow { label: "正在处理".into(), status: BatchStep::Running },
                BatchRow { label: "待处理".into(), status: BatchStep::Waiting },
            ],
            finished: false,
            cancel_requested: false,
        };
        let elapsed = |ms| now + Duration::from_millis(ms);
        assert!(progress.visible_report(Some(&report), now).is_none());
        assert!(progress.visible_report(Some(&report), elapsed(249)).is_none());
        assert!(progress.visible_report(Some(&report), elapsed(250)).is_some());

        let context = egui::Context::default();
        theme::install_cjk_fonts(&context);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let paint = |report: &BatchReport, events| {
            let mut cancelled = false;
            let output = context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                cancelled = batch_progress_dialog(ctx, report, Palette::of(false));
            });
            (output, cancelled)
        };
        paint(&report, vec![]);
        let (frame, _) = paint(&report, vec![]);
        let text = |label| frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
            _ => None,
        });
        assert!(text("正在计算 2/3").is_some());
        assert!(text("1/3").is_some());
        let cancel = text("取消").unwrap();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: cancel, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        paint(&report, vec![egui::Event::PointerMoved(cancel), pointer(true)]);
        assert!(paint(&report, vec![pointer(false)]).1);
        report.cancel_requested = true;
        paint(&report, vec![pointer(true)]);
        assert!(!paint(&report, vec![pointer(false)]).1);
        report.rows[1].status = BatchStep::Complete;
        report.rows[2].status = BatchStep::Cancelled;
        let (frame, _) = paint(&report, vec![]);
        assert!(frame.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.job.text == "2/3"
        )));
        report.cancel_requested = false;
        report.rows[2].status = BatchStep::Complete;
        assert!(!report.can_cancel());

        report.finished = true;
        assert!(progress.visible_report(Some(&report), elapsed(300)).is_none());
        report.finished = false;
        report.rows.truncate(1);
        assert!(progress.visible_report(Some(&report), elapsed(600)).is_none());
        assert!(progress.visible_report(Some(&report), elapsed(900)).is_none());
    }

    #[test]
    fn batch_buttons_report_partial_success_and_copy_load_details() {
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
        use vna_core::workspace::batch::BatchStep;
        use vna_ui::runtime::LoadOutcome;

        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let wait = |condition: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let view = runtime.snapshot();
                if !view.busy && condition(&view) {
                    return view;
                }
                assert!(Instant::now() < deadline, "{} {:?}", view.status, view.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let psd = |name: &str, unit: &str| WorkspaceCurve {
            id: 0, name: name.into(), trace: TraceKind::Psd, unit: unit.into(),
            data: CurveData::real(RealCurve { x: vec![10., 20., 30.], y: vec![1.; 3] }),
            provenance: Default::default(), nonpositive_clipped: false,
        };
        runtime.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
            WorkspaceCurve {
                trace: TraceKind::Frf,
                data: CurveData::Complex { x: vec![10., 20., 30.], y: vec![Some(2.0.into()); 3] },
                ..psd("传递率", "V/V")
            },
            WorkspaceCurve {
                data: CurveData::real(RealCurve { x: vec![0., 10., 20., 30.], y: vec![1.; 4] }),
                ..psd("有效输入", "V^2/Hz")
            },
            psd("单位不匹配", "N^2/Hz"),
            WorkspaceCurve {
                data: CurveData::real(RealCurve { x: vec![100., 200., 300.], y: vec![1.; 3] }),
                ..psd("频带不重叠", "V^2/Hz")
            },
        ])));
        let ready = wait(&|view| view.workspace.curves.len() == 4);
        let context = egui::Context::default();
        theme::install_cjk_fonts(&context);
        theme::apply_theme(&context, false);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(754., 538.));
        let mut state = WorkspaceViewState {
            right_id: Some(1), op_unit: "V^2/Hz".into(), ..Default::default()
        };
        state.batch_targets.replace(vec![Curve(2), Curve(3), Curve(4)]);
        let mut paint = |snapshot: &Snapshot, events| {
            context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.allocate_ui(egui::vec2(228., 400.), |ui| {
                        state.render_batch_controls(ui, snapshot, &runtime, Palette::of(false), &mut None);
                        state.submit_pending_batch(&runtime);
                    });
                });
                state.render_load_details(ctx);
            })
        };
        let position = |output: &egui::FullOutput, label| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
                _ => None,
            }).unwrap_or_else(|| panic!("{label} not visible"))
        };
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        paint(&ready, vec![]);
        let calculate = position(&paint(&ready, vec![]), "全部计算");
        paint(&ready, vec![egui::Event::PointerMoved(calculate), pointer(calculate, true)]);
        paint(&ready, vec![pointer(calculate, false)]);
        let mut done = wait(&|view| view.derivation_report.as_ref().is_some_and(|report| report.finished));
        let rows = &done.derivation_report.as_ref().unwrap().rows;
        assert_eq!(rows[0].label, "有效输入");
        assert_eq!(rows[0].status, BatchStep::Complete);
        assert_eq!(rows[1].label, "单位不匹配");
        assert!(matches!(rows[1].status, BatchStep::Failed(_)));
        assert!(rows[2].status.detail().contains("没有可用的重叠频段"));
        assert_eq!(done.last_derivation_ids, [5]);
        assert!(done.fresh_derivation().is_some());

        let (ready, received) = mpsc::channel();
        runtime.request(Request::PrepareDerivationExport {
            expected: done.workspace.clone(), mode: PsdResult::Psd, template: "{name}".into(),
            interpolation: Default::default(), ready,
        });
        let prepared = received.recv_timeout(Duration::from_secs(5)).unwrap();
        wait(&|view| {
            assert!(view.error.is_none(), "{:?}", view.error);
            true
        });
        let names = prepared.names().collect::<Vec<_>>();
        assert_eq!(names.len(), 1);
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let directory = std::env::temp_dir().join(format!("vna-partial-batch-{nonce}"));
        std::fs::create_dir(&directory).unwrap();
        runtime.request(Request::ExportDerivation { directory: directory.clone(), prepared });
        wait(&|view| view.status.starts_with("已导出 1 "));
        let csv_path = directory.join(format!("{}.csv", names[0]));
        let json_path = directory.join(format!("{}.json", names[0]));
        assert!(csv_path.is_file());
        let metadata: serde_json::Value = serde_json::from_slice(&std::fs::read(&json_path).unwrap()).unwrap();
        assert!(metadata["validation"]["issues"].as_array().unwrap().iter().any(|issue|
            issue["code"] == "no_frequency_overlap" && issue["severity"] == "error"));
        assert_eq!(metadata["validation"]["effective_frequency_min_hz"], 10.);
        assert_eq!(metadata["validation"]["effective_frequency_max_hz"], 30.);
        assert_eq!(metadata["validation"]["valid_points"], 6);
        assert_eq!(metadata["validation"]["discarded_points"], 4);
        assert_eq!(metadata["exported_curves"].as_array().unwrap().len(), 1);
        std::fs::remove_file(csv_path).unwrap();
        std::fs::remove_file(json_path).unwrap();
        std::fs::remove_dir(directory).unwrap();

        let report = Arc::new(LoadReport {
            total: 3, finished: true, refreshing: false, skipped: vec!["待处理.vna".into()],
            stopped_on_error: false,
            outcomes: vec![
                LoadOutcome { path: "样本.vna".into(), result: Ok(()) },
                LoadOutcome { path: "损坏.mat".into(), result: Err("格式无效".into()) },
            ],
        });
        done.load_report = Some(report.clone());
        let output = paint(&done, vec![]);
        position(&output, "完成");
        position(&output, "失败");
        let details = position(&output, "加载详情");
        paint(&done, vec![egui::Event::PointerMoved(details), pointer(details, true)]);
        paint(&done, vec![pointer(details, false)]);
        paint(&done, vec![]);
        let copy = position(&paint(&done, vec![]), "复制详情");
        paint(&done, vec![egui::Event::PointerMoved(copy), pointer(copy, true)]);
        let copied = paint(&done, vec![pointer(copy, false)]);
        assert_eq!(copied.platform_output.copied_text, report.detail_text());
    }

    #[test]
    fn workspace_fits_both_vi_analysis_window_sizes() {
        for (width, height) in [(754., 538.), (1138., 706.)] {
            let context = egui::Context::default();
            theme::install_cjk_fonts(&context);
            theme::apply_theme(&context, false);
            context.set_embed_viewports(false);
            let mut workspace = WorkspaceViewState::default();
            let mut mimo = MimoViewState::default();
            let mut snapshot = Snapshot::default();
            Arc::make_mut(&mut snapshot.workspace).curves.extend([
                WorkspaceCurve {
                    id: 1, name: "顶部到基底长名称传递率曲线".repeat(8), trace: TraceKind::Frf,
                    unit: "V/V".into(), data: CurveData::Complex {
                        x: vec![10., 15., 20.],
                        y: [1., 1.6, 2.].map(|gain| Some(num_complex::Complex64::from(gain))).to_vec(),
                    },
                    provenance: Default::default(), nonpositive_clipped: false,
                },
                WorkspaceCurve {
                    id: 2, name: "基底响应长名称频谱曲线".repeat(8), trace: TraceKind::Psd,
                    unit: "V²/Hz".into(), data: CurveData::real(RealCurve { x: vec![10., 20.], y: vec![3., 4.] }),
                    provenance: Default::default(), nonpositive_clipped: false,
                },
            ]);
            snapshot.last_derivation_ids = vec![2];
            workspace.right_id = Some(1);
            workspace.left_target = Some(Curve(2));
            workspace.selected_ids.insert(2);
            let runtime = Runtime::start(vna_ui::Product::Analysis);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            let palette = Palette::of(false);
            let mut frame_number = 0;
            let mut paint = |events| {
                frame_number += 1;
                let mut actual = egui::Rect::NOTHING;
                let output = context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        actual = egui::ScrollArea::vertical().show(ui, |ui| {
                            render_workspace_page(ui, &mut workspace, &snapshot, &runtime, palette,
                                &mut None, &mut mimo, MimoDisplay { quantity: vna_core::ground::Quantity::Original, highpass: None }, |_, _| {});
                            ui.min_rect()
                        }).inner;
                    });
                    workspace.render_detached(ctx, palette, &mut None);
                });
                assert!(actual.right() <= screen.right(), "{width} DIP, frame {frame_number}: {actual:?}");
                if frame_number == 4 {
                    let transfer = workspace.transfer_plot.workspace_transform().unwrap().frame();
                    let conversion = workspace.conversion_plot.workspace_transform().unwrap().frame();
                    assert!((transfer.height() - conversion.height()).abs() <= 1.5,
                        "{width} DIP: {transfer:?} vs {conversion:?}");
                }
                output
            };
            let locations = |output: &egui::FullOutput, label| {
                output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
                    _ => None,
                }).collect::<Vec<_>>()
            };
            for _ in 0..3 {
                paint(vec![]);
            }
            let output = paint(vec![]);
            for label in ["加载文件", "加载文件夹", "管理数据"] {
                assert_eq!(locations(&output, label).len(), 1, "{label} at {width} DIP");
            }
            for label in ["打开工作区", "导入曲线", "保存工作区"] {
                assert!(locations(&output, label).is_empty(), "{label} at {width} DIP");
            }
            let compact = width < 800.0;
            for label in if compact { &["..."][..] } else { &["图窗", "插值", "导出数据"][..] } {
                assert_eq!(locations(&output, label).len(), 2, "{label} at {width} DIP");
            }
            for label in ["参数", "曲线编辑", "工作区运算", "时域与滤波"] {
                assert_eq!(locations(&output, label).len(), 1, "{label} at {width} DIP");
            }
            assert_eq!(locations(&output, "批量待换算目标").len(), 1);
            let accordion = locations(&output, "VC参考线")[0];
            let settings_card = output.shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(card) if card.fill == palette.card_bg && card.rect.contains(accordion)
                    && card.rect.height() > 96. => Some(card.rect),
                _ => None,
            }).expect("parameter card");
            let header_center = locations(&output, "参数")[0];
            assert!((settings_card.center().x - header_center.x).abs() <= 1.5,
                "parameter card {settings_card:?} does not fill its header at {header_center:?}");
            let visible_unit_checkbox = |output: &egui::FullOutput| {
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == "单位未知时按无量纲继续" => {
                        let center = text.pos + text.galley.size() / 2.;
                        shape.clip_rect.contains(center).then_some(center)
                    }
                    _ => None,
                })
            };
            let unit_checkbox = visible_unit_checkbox(&output).unwrap_or_else(|| {
                paint(vec![egui::Event::PointerMoved(accordion)]);
                paint(vec![egui::Event::Scroll(egui::vec2(0., -360.))]);
                (0..12).find_map(|_| visible_unit_checkbox(&paint(vec![])))
                    .unwrap_or_else(|| panic!("unit confirmation is unreachable at {width} DIP"))
            });
            let unit_click = |pressed| egui::Event::PointerButton {
                pos: unit_checkbox, pressed, button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            };
            paint(vec![egui::Event::PointerMoved(unit_checkbox), unit_click(true)]);
            paint(vec![unit_click(false)]);
            for label in ["投送上图", "投送图窗 3", "曲线 dB 编辑", "批量使用选中曲线"] {
                assert!(locations(&output, label).is_empty(), "{label}");
            }
            for label in ["曲线编辑", "编辑当前传递率"] {
                let pos = *locations(&paint(vec![]), label).first()
                    .unwrap_or_else(|| panic!("{label} unavailable at {width} DIP"));
                let pointer = |pressed| egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                };
                paint(vec![egui::Event::PointerMoved(pos), pointer(true)]);
                paint(vec![pointer(false)]);
            }
            let editor = paint(vec![]);
            assert!(!locations(&editor, "Hz").is_empty() && !locations(&editor, "dB").is_empty());
            assert!(locations(&editor, "应用 dB 包络").is_empty());
            assert!(locations(&editor, "重新采样控制点").is_empty());
            assert_eq!(locations(&editor, if compact { "..." } else { "图窗" }).len(), 2);
            let points = |output: &egui::FullOutput| output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Circle(circle) if circle.radius == 4.5 && circle.stroke.width == 1.4 => Some(circle.center),
                _ => None,
            }).collect::<Vec<_>>();
            let centers = points(&editor);
            assert!(centers.len() >= 2);
            let start = centers[centers.len() / 2];
            let end = start + egui::vec2(0., 8.);
            let point_button = |pos, pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            paint(vec![egui::Event::PointerMoved(start), point_button(start, true)]);
            paint(vec![egui::Event::PointerMoved(end)]);
            let updated = points(&paint(vec![]));
            assert!(updated.iter().any(|center| center.distance(end) < 1.),
                "{width} DIP: moving {start:?} to {end:?}, points {centers:?} -> {updated:?}");
            paint(vec![point_button(end, false)]);
            let pos = locations(&editor, "参数")[0];
            let pointer = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            paint(vec![egui::Event::PointerMoved(pos), pointer(true)]);
            paint(vec![pointer(false)]);
            for (label, row, resulting_title) in [
                ("图窗", 0, "传递率曲线"),
                ("图窗", 1, "换算图窗"),
                ("插值", 0, "曲线插值"),
            ] {
                let pointer = |pos, pressed| egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                };
                let pos = if compact {
                    let menu = locations(&paint(vec![]), "...")[row];
                    paint(vec![egui::Event::PointerMoved(menu), pointer(menu, true)]);
                    paint(vec![pointer(menu, false)]);
                    let open = paint(vec![]);
                    assert_eq!(locations(&open, "导出数据").len(), 1);
                    locations(&open, label)[0]
                } else {
                    locations(&paint(vec![]), label)[row]
                };
                paint(vec![egui::Event::PointerMoved(pos), pointer(pos, true)]);
                paint(vec![pointer(pos, false)]);
                let output = paint(vec![]);
                if label == "图窗" {
                    assert!(output.viewport_output.values().any(|window| window.builder.title.as_deref() == Some(resulting_title)));
                } else {
                    assert!(!locations(&output, resulting_title).is_empty());
                }
            }
            drop(paint);
            assert!(!workspace.derivation_options(1).unwrap().allow_dimensionless);
        }
    }

    #[test]
    fn curve_toolbar_undo_redo_restores_both_curve_identity_and_cleared_points() {
        use std::time::{Duration, Instant};

        let runtime = Runtime::start(vna_ui::Product::Analysis);
        runtime.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
            WorkspaceCurve {
                id: 0, name: "传递率".into(), trace: TraceKind::Frf, unit: "V/V".into(),
                data: CurveData::Complex {
                    x: vec![10., 15., 20.], y: [1., 2., 3.].map(|v| Some(v.into())).to_vec(),
                },
                provenance: Default::default(), nonpositive_clipped: false,
            },
            WorkspaceCurve {
                id: 0, name: "PSD".into(), trace: TraceKind::Psd, unit: "V²/Hz".into(),
                data: CurveData::real(RealCurve { x: vec![10., 15., 20.], y: vec![1., 2., 3.] }),
                provenance: Default::default(), nonpositive_clipped: false,
            },
        ])));
        let wait = |id, expected_points| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let snapshot = runtime.snapshot();
                assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
                if !snapshot.busy && snapshot.workspace.curves.iter().any(|curve| {
                    curve.id == id && active_profile(curve).map(|points| points.len()) == expected_points
                }) {
                    break snapshot;
                }
                assert!(Instant::now() < deadline, "{}", snapshot.status);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let original = wait(2, None);
        let transfer_points = curves::sample_editor_db_points(&db_values(&original.workspace.curves[0].data), false)
            .unwrap().x.len();
        let psd_points = curves::sample_editor_db_points(&db_values(&original.workspace.curves[1].data), true)
            .unwrap().x.len();
        let mut state = WorkspaceViewState {
            edit_curve_id: Some(1), right_id: Some(1), conversion_selection: Some(vec![2]), ..Default::default()
        };
        let context = egui::Context::default();
        theme::install_cjk_fonts(&context);
        let mut paint = |events| context.run(egui::RawInput { events, ..Default::default() }, |ctx| {
            let snapshot = runtime.snapshot();
            egui::CentralPanel::default().show(ctx, |ui| {
                render_ws_db_editor(ui, &mut state, &snapshot, &runtime, &mut None);
            });
        });
        let mut click = |label: &str| {
            let output = paint(vec![]);
            let position = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label =>
                    Some(text.pos + text.galley.size() / 2.),
                _ => None,
            }).unwrap_or_else(|| panic!("Missing control: {label}"));
            let pointer = |pressed| egui::Event::PointerButton {
                pos: position, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            paint(vec![egui::Event::PointerMoved(position), pointer(true)]);
            paint(vec![pointer(false)]);
        };
        click("加点");
        wait(1, Some(transfer_points + 1));
        click("编辑当前PSD");
        click("加点");
        wait(2, Some(psd_points + 1));
        click("清除PSD编辑");
        wait(2, None);
        click("撤销");
        wait(2, Some(psd_points + 1));
        click("撤销");
        wait(2, None);
        click("撤销");
        wait(1, None);
        click("重做");
        wait(1, Some(transfer_points + 1));
        click("重做");
        wait(2, Some(psd_points + 1));
        click("重做");
        wait(2, None);
    }

    #[test]
    fn visible_psd_time_mode_synthesizes_on_the_worker_and_keeps_source_plot_on_failure() {
        use std::time::{Duration, Instant};

        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let mut snapshot = Snapshot::default();
        let mut workspace = WorkspaceViewState::default();
        let curve = |id, name: &str, values: Vec<f64>| WorkspaceCurve {
            id, name: name.into(), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
            data: CurveData::real(RealCurve { x: vec![10., 20., 30.], y: values }),
            provenance: Default::default(), nonpositive_clipped: false,
        };
        Arc::make_mut(&mut snapshot.workspace).curves = vec![
            curve(1, "实测", vec![1., 2., 3.]),
            curve(2, "无有效频段", vec![0., 0., 1.]),
        ];

        for (id, success) in [(2, false), (1, true)] {
            workspace.derive_result = PsdResult::Psd;
            workspace.visible_time = None;
            workspace.conversion_selection = Some(vec![id]);
            workspace.conversion_plot.install_workspace_preview(&snapshot.workspace, &[id], TraceKind::Psd);
            workspace.change_conversion_mode(PsdResult::ApproximateTime, &snapshot, &runtime, false);
            assert!(matches!(workspace.visible_time, Some(VisibleTime::Pending(_))));
            let deadline = Instant::now() + Duration::from_secs(4);
            while matches!(workspace.visible_time, Some(VisibleTime::Pending(_))) || runtime.snapshot().busy {
                workspace.poll_visible_time(false);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            if !success {
                assert!(matches!(workspace.visible_time, Some(VisibleTime::Unchanged)));
                assert_eq!(workspace.conversion_plot.trace, TraceKind::Psd);
                continue;
            }
            let Some(VisibleTime::Display(preview)) = &workspace.visible_time else {
                panic!("valid visible PSD did not produce a time preview");
            };
            let id = preview.visible[0];
            assert_eq!(preview.time_psd[&id].spectrum.x, [10., 20., 30.]);
            assert_eq!(preview.time_psd[&id].spectrum.y, [1., 2., 3.]);
            let context = egui::Context::default();
            let mut mimo = MimoViewState::default();
            let _ = context.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_workspace_page(ui, &mut workspace, &snapshot, &runtime, Palette::of(false), &mut None, &mut mimo,
                        MimoDisplay { quantity: vna_core::ground::Quantity::Original, highpass: None }, |_, _| {});
                });
            });
            assert_eq!(workspace.conversion_plot.trace, TraceKind::Time);
            let series = crate::plot::collect_series(&snapshot, &workspace.conversion_plot, PlotSlot::Upper, &[], false);
            assert_eq!(series.0[0].label, "实测 | PSD合成");
            assert_eq!(series.0[0].x.len(), 32);
            assert_eq!(series.0[0].x[1], 1. / 80.);
            assert!((series.0[0].y.iter().map(|p| p * p).sum::<f64>() / 32. - 40.).abs() < 1e-10);
            let reference = [-21.324015629269773, -4.9279000934124255, 12.865714442679938];
            for (sample, expected) in series.0[0].y.iter().zip(reference) {
                assert!((sample - expected).abs() < 1e-10, "{sample} vs {expected}");
            }
            assert_eq!(snapshot.workspace.curves.len(), 2);
        }
    }

    #[test]
    fn recalculated_transfer_keeps_recipe_options_and_fresh_export_state() {
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("vna-recalculate-{}-{nonce}.csv", std::process::id()));
        let mut text = String::from("time_s,Base[m/s^2],Top[m/s^2]\n");
        for index in 0..512 {
            let value = (index as f64 * 0.17).sin();
            text.push_str(&format!("{},{value},{}\n", index as f64 / 1024., 2. * value));
        }
        std::fs::write(&path, text).unwrap();
        let runtime = Runtime::start_three_plot_analysis();
        let request = |runtime: &Runtime, command| {
            let revision = runtime.snapshot().revision;
            runtime.request(command);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let snapshot = runtime.snapshot();
                if snapshot.revision > revision && !snapshot.busy {
                    assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
                    return snapshot;
                }
                assert!(Instant::now() < deadline, "{}", snapshot.status);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let initial = request(&runtime, Request::Load { path: path.clone() });
        std::fs::remove_file(&path).unwrap();
        let source = initial.workspace_transfer_choices()[0].0;
        let (ready, received) = mpsc::channel();
        let selected = request(&runtime, Request::Workspace(WorkspaceRequest::SelectDerivationSource { source, ready }));
        let (_, id) = received.try_recv().unwrap();
        let mut analysis = selected.datasets[0].options.clone();
        analysis.time_window_seconds = Some([Some(0.125), Some(0.375)]);
        let target = DerivationTarget::Dataset { dataset: selected.datasets[0].id, channel: 0 };
        let mut state = WorkspaceViewState {
            left_target: Some(target), right_id: Some(id), dataset_transfer: Some((source, id)),
            analysis_options: Some(analysis.clone()), op_name: "{name}".into(), derive_result: PsdResult::ApproximateTime,
            op_unit: vna_core::units::density("m/s^2"),
            recipe_options: Some((id, DeriveDir::BaseToTop, DerivationOptions {
                output_quantity: Some(curves::OutputQuantity {
                    source_unit: "m/s^2".into(), quantity: vna_core::ground::Quantity::Acceleration,
                }),
                ..Default::default()
            })),
            ..Default::default()
        };
        let batch = state.derivation_draft(&selected.workspace.curves, state.derive_result).unwrap();
        let result = request(&runtime, Request::Workspace(WorkspaceRequest::RunBatchWithSettings {
            batch, settings: BatchSettings { analysis, transfer: Some(source) },
        }));
        let current_transfer = result.fresh_derivation().unwrap().transfer;
        assert_ne!(current_transfer, id);
        state.sync_derivation(&result);
        assert_eq!(state.right_id, Some(current_transfer));
        assert!(state.freshness_matches(&result));

        let find = |snapshot: &Snapshot, id| {
            snapshot.workspace.curves.iter().find(|curve| curve.id == id).unwrap().clone()
        };
        let original = find(&result, result.last_derivation_ids[0]);
        assert_eq!(original.trace, TraceKind::Time);
        assert_ne!(original.provenance.metadata.get("synthetic"), Some(&true.into()));
        let recipe = state.derivation_recipe(&result, result.fresh_derivation().unwrap().clone()).unwrap();
        let recipe_path = path.with_extension("json");
        recipe.save(&recipe_path).unwrap();

        let replay = Runtime::start_three_plot_analysis();
        let mut different_transfer = find(&result, current_transfer);
        different_transfer.data = CurveData::Complex {
            x: vec![1., 512.], y: vec![Some(num_complex::Complex64::from(0.01)); 2],
        };
        request(&replay, Request::Workspace(WorkspaceRequest::AddCurves(vec![different_transfer])));
        let restored = request(&replay, Request::Workspace(WorkspaceRequest::OpenRecipe { path: recipe_path.clone() }));
        assert!(restored.datasets.is_empty());
        assert_eq!(restored.workspace.curves.len(), 3);
        let mut replay_state = WorkspaceViewState::default();
        replay_state.restore_recipe(restored.restored_derivation_recipe.as_ref().unwrap(), &restored).unwrap();
        assert_ne!(replay_state.right_id, Some(1));
        let restored_again = request(&replay, Request::Workspace(WorkspaceRequest::OpenRecipe { path: recipe_path.clone() }));
        assert_eq!(restored_again.workspace.curves.len(), restored.workspace.curves.len());
        std::fs::remove_file(recipe_path).unwrap();
        let replay_batch = replay_state.derivation_draft(&restored.workspace.curves, replay_state.derive_result).unwrap();
        let computed = request(&replay, Request::Workspace(WorkspaceRequest::RunBatch(replay_batch)));
        let actual = find(&computed, computed.last_derivation_ids[0]);
        assert_eq!(actual.trace, original.trace);
        assert_eq!(actual.unit, original.unit);
        assert_eq!(actual.data, original.data);
    }

    #[test]
    fn conversion_selector_replots_and_exports_the_selected_result_mode() {
        use std::time::{Duration, Instant};
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let wait = |ready: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let snapshot = runtime.snapshot();
                assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
                if !snapshot.busy && ready(&snapshot) { return snapshot; }
                assert!(Instant::now() < deadline, "{}", snapshot.status);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let curve = |name: &str, trace, unit: &str, y| WorkspaceCurve {
            id: 0, name: name.into(), trace, unit: unit.into(),
            data: CurveData::real(RealCurve { x: vec![10., 20., 30.], y }),
            provenance: Default::default(), nonpositive_clipped: false,
        };
        runtime.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
            WorkspaceCurve {
                data: CurveData::Complex { x: vec![10., 20., 30.], y: vec![Some(num_complex::Complex64::from(2.)); 3] },
                ..curve("传递率样本", TraceKind::Frf, "V/V", vec![2.; 3])
            },
            curve("输入 PSD", TraceKind::Psd, "V^2/Hz", vec![1.; 3]),
        ])));
        wait(&|view| view.workspace.curves.len() == 2);
        runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::DeriveBatch(BatchDerivation {
            targets: vec![2], transfer: 1, name_template: "换算结果".into(), output_unit: "V^2/Hz".into(),
            trace: TraceKind::Psd, result: PsdResult::Psd,
            options: DerivationOptions { automatic_coherence: true, ..Default::default() }, coherence_id: None,
        }))));
        let initial = wait(&|view| view.last_derivation_ids.len() == 1);
        let result_id = initial.last_derivation_ids[0];
        let context = egui::Context::default();
        theme::install_cjk_fonts(&context);
        theme::apply_theme(&context, false);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1138., 706.));
        let mut workspace = WorkspaceViewState {
            left_target: Some(Curve(2)), right_id: Some(1), op_name: "换算结果".into(), op_unit: "V^2/Hz".into(),
            ..Default::default()
        };
        let mut mimo = MimoViewState::default();
        let mut paint = |events| {
            let snapshot = runtime.snapshot();
            context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_workspace_page(ui, &mut workspace, &snapshot, &runtime, Palette::of(false), &mut None, &mut mimo,
                        MimoDisplay { quantity: vna_core::ground::Quantity::Original, highpass: None }, |_, _| {});
                });
            })
        };
        let positions = |output: &egui::FullOutput, label| {
            output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let export_colors = |output: &egui::FullOutput| {
            output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "导出数据" => Some(text.fallback_color),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        paint(vec![]);
        let options = paint(vec![]);
        for label in ["传递率系数", "数据系数", "频率下限", "频率上限", "反推下限"] {
            assert!(!positions(&options, label).is_empty(), "{label}");
        }
        assert!(positions(&options, "结果名称 / 单位:").is_empty());
        assert!(positions(&options, "曲线 A / 目标:").is_empty());
        let reference = positions(&options, "VC C")[0];
        paint(vec![egui::Event::PointerMoved(reference), pointer(reference, true)]);
        paint(vec![pointer(reference, false)]);
        let overlay = positions(&paint(vec![]), "绘制待换算数据")[0];
        paint(vec![egui::Event::PointerMoved(overlay), pointer(overlay, true)]);
        paint(vec![pointer(overlay, false)]);
        paint(vec![]);
        wait(&|view| view.workspace_result_plot.as_ref()
            .is_some_and(|plot| plot.matches(&initial.workspace, &[result_id], WorkspaceDisplayOptions {
                mode: PsdResult::Psd, show_sources: true, display: None,
            })));
        let output = paint(vec![]);
        let heading = positions(&output, "换算图窗")[0];
        let selector = positions(&output, "PSD").into_iter()
            .find(|point| point.x > heading.x && (point.y - heading.y).abs() < 10.).unwrap();
        paint(vec![egui::Event::PointerMoved(selector), pointer(selector, true)]);
        paint(vec![pointer(selector, false)]);
        let choice = positions(&paint(vec![]), "CumPSD")[0];
        paint(vec![egui::Event::PointerMoved(choice), pointer(choice, true)]);
        paint(vec![pointer(choice, false)]);
        paint(vec![]);
        let ready = wait(&|view| view.workspace_result_plot.as_ref()
            .is_some_and(|plot| plot.matches(&initial.workspace, &[result_id], WorkspaceDisplayOptions {
                mode: PsdResult::Cumulative, show_sources: true, display: None,
            })));
        let ready_frame = paint(vec![]);
        let ready_exports = export_colors(&ready_frame);
        assert_eq!(ready_exports.len(), 2);
        let coherence = positions(&ready_frame, "相干修正")[0];
        paint(vec![egui::Event::PointerMoved(coherence), pointer(coherence, true)]);
        paint(vec![pointer(coherence, false)]);
        let stale_frame = paint(vec![]);
        let stale_exports = export_colors(&stale_frame);
        assert_eq!(stale_exports.len(), 2);
        assert_eq!(ready_exports[0], stale_exports[0], "the transfer export stays active");
        assert_ne!(ready_exports[1], stale_exports[1], "only the derived export becomes stale");
        paint(vec![egui::Event::PointerMoved(coherence), pointer(coherence, true)]);
        paint(vec![pointer(coherence, false)]);
        paint(vec![]);
        assert_eq!(workspace.conversion_plot.trace, TraceKind::Cumulative);
        assert!(workspace.freshness_matches(&ready));
        workspace.coherence_enabled = false;
        assert!(!workspace.freshness_matches(&ready));
        workspace.coherence_enabled = true;
        workspace.derive_input_factor = 2.;
        assert!(!workspace.freshness_matches(&ready));
        let mut status = None;
        workspace.start_export(&ready, &runtime, &mut status);
        assert_eq!(status.as_deref(), Some("结果待更新，完成计算后才能批量导出"));
        assert!(workspace.export_ready.is_none());
        workspace.derive_input_factor = 1.;
        workspace.derive_fmin = "auto".into();
        assert!(!workspace.freshness_matches(&ready));
        assert!(workspace.derivation_draft(&ready.workspace.curves, PsdResult::Psd).is_none());
        workspace.derive_fmin = "0".into();
        workspace.derive_fmax = "1.25e5".into();
        let draft = workspace.derivation_draft(&ready.workspace.curves, PsdResult::Psd).unwrap();
        assert!(draft.options.automatic_coherence);
        assert_eq!(draft.options.frequency_min_hz, Some(0.));
        assert_eq!(draft.options.frequency_max_hz, Some(125_000.));
        assert_eq!(workspace.conversion_plot.trace, TraceKind::Cumulative);
        assert_eq!(runtime.snapshot().last_derivation_ids, vec![result_id]);
        workspace.derive_fmin.clear();
        workspace.derive_fmax.clear();
        assert_eq!(workspace.conversion_plot.log_axes(), [true, false]);
        assert_eq!(workspace.transfer_plot.trace, TraceKind::Frf);
        let series = crate::plot::collect_series(&ready, &workspace.conversion_plot, PlotSlot::Upper, &[], false);
        assert!(series.0.iter().any(|curve| curve.is_reference && curve.label == "VC C"));
        assert!(series.0.iter().any(|curve| curve.label.starts_with("待换算: 输入 PSD")
            && matches!(curve.stroke, crate::plot::StrokeKind::Dashed)));
        let mut csv = Vec::new();
        workspace.conversion_plot.write_csv(&ready, PlotSlot::Upper, &[], false, &mut csv).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_slice());
        let header = reader.headers().unwrap();
        assert_eq!(header.len(), 4);
        assert!(header[0].contains("Frequency (Hz)"));
        assert!(header[2].starts_with("待换算: 输入 PSD"));
        assert!(header.iter().all(|label| !label.contains("VC C")));
        let last = reader.records().last().unwrap().unwrap();
        assert_eq!(last[0].parse::<f64>().unwrap(), 30.);
        assert!((last[1].parse::<f64>().unwrap() - 3. * 80_f64.sqrt()).abs() < 1e-12);
        assert!((last[3].parse::<f64>().unwrap() - 3. * 20_f64.sqrt()).abs() < 1e-12);
        let mut csv = Vec::new();
        workspace.transfer_plot.write_csv(&ready, PlotSlot::Upper, &[], false, &mut csv).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_slice());
        let first = reader.records().next().unwrap().unwrap();
        assert!((first[1].parse::<f64>().unwrap() - 20. * 2_f64.log10()).abs() < 1e-12);

        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let directory = std::env::temp_dir().join(format!("vna-derived-export-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        for command in ["取消", "导出"] {
            workspace.start_export(&runtime.snapshot(), &runtime, &mut status);
            let prepared = workspace.export_ready.take().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            let snapshot = wait(&|_| true);
            workspace.export_confirmation = Some((directory.clone(), prepared));
            let mut render = |events| {
                context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                    workspace.render_export(ctx, &snapshot, &runtime, &mut status);
                })
            };
            render(vec![]);
            let output = render(vec![]);
            assert_eq!(positions(&output, "换算结果_cumpsd.csv").len(), 1);
            let pos = positions(&output, command)[0];
            render(vec![egui::Event::PointerMoved(pos), pointer(pos, true)]);
            render(vec![pointer(pos, false)]);
            assert!(workspace.export_confirmation.is_none());
            if command == "取消" {
                assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
            }
        }
        wait(&|view| view.status == "已导出 1 条结果及 JSON 处理元数据");
        let csv_path = directory.join("换算结果_cumpsd.csv");
        let csv = std::fs::read_to_string(&csv_path).unwrap();
        assert!(csv.contains("# plot_kind=cumulative\n"));
        assert!(!csv.contains("待换算"));
        assert!(csv_path.with_extension("json").is_file());
        std::fs::remove_file(csv_path.with_extension("json")).unwrap();
        std::fs::remove_file(csv_path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn mimo_configuration_opens_from_the_workspace_transfer_selector() {
        let mut snapshot = Snapshot::default();
        Arc::make_mut(&mut snapshot.workspace).curves.push(WorkspaceCurve {
            id: 1, name: "传递率样本".into(), trace: TraceKind::Frf, unit: "V/V".into(),
            data: CurveData::real(RealCurve { x: vec![10., 20.], y: vec![1., 1.] }),
            provenance: Default::default(), nonpositive_clipped: false,
        });
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let palette = Palette::of(false);
        let mut workspace = WorkspaceViewState::default();
        let mut mimo = MimoViewState::default();
        let context = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let mut paint = |events| context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    render_workspace_page(ui, &mut workspace, &snapshot, &runtime, palette, &mut None, &mut mimo,
                        MimoDisplay { quantity: vna_core::ground::Quantity::Original, highpass: None }, |_, _| {});
                });
            });
            crate::mimo_view::render_dialog(ctx, &mut mimo, &snapshot, &runtime, palette, MimoDatasetPsd {
                scale: 1., from_time: false, block_size: 128, filter: Default::default(), time_window_seconds: None,
            });
        });
        let position = |output: &egui::FullOutput, label| output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
            _ => None,
        });
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let initial = paint(vec![]);
        assert!(position(&initial, "换算图窗").is_some());
        assert!(position(&initial, "三轴耦合…").is_none());
        let selector = position(&initial, "#1 传递率样本").expect("default workspace transfer");
        paint(vec![egui::Event::PointerMoved(selector), pointer(selector, true)]);
        paint(vec![pointer(selector, false)]);
        let menu = paint(vec![]);
        let option = position(&menu, "三轴耦合…").expect("MIMO command in transfer selector");
        paint(vec![egui::Event::PointerMoved(option), pointer(option, true)]);
        paint(vec![pointer(option, false)]);
        let dialog = paint(vec![]);
        assert!(position(&dialog, "三轴耦合计算").is_some());
        assert!(position(&dialog, "计算并绘图").is_some());
        assert!(position(&dialog, "3×3 传递率矩阵 H").is_some());
        assert!(position(&dialog, "输入Z").is_some() && position(&dialog, "响应Z").is_some());
        assert!(position(&dialog, "换算图窗").is_some());
    }

    #[test]
    fn vc_reference_menu_and_batch_list_share_selection_without_changing_workspace() {
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let context = egui::Context::default();
        let mut workspace = WorkspaceViewState::default();
        let mut mimo = MimoViewState::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let mut render = |events, modifiers| {
            context.run(egui::RawInput { screen_rect: Some(screen), events, modifiers, ..Default::default() }, |ctx| {
                let snapshot = runtime.snapshot();
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_workspace_page(ui, &mut workspace, &snapshot, &runtime, Palette::of(false), &mut None,
                        &mut mimo, MimoDisplay { quantity: vna_core::ground::Quantity::Original, highpass: None }, |_, _| {});
                });
            })
        };
        let positions = |output: &egui::FullOutput, label| {
            output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let click = |render: &mut dyn FnMut(Vec<egui::Event>, egui::Modifiers) -> egui::FullOutput, pos, modifiers| {
            let button = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers,
            };
            render(vec![egui::Event::PointerMoved(pos), button(true)], modifiers);
            render(vec![button(false)], modifiers);
        };
        let initial = render(vec![], egui::Modifiers::NONE);
        assert!(positions(&initial, "+ VC PSD").is_empty());
        let selector = *positions(&initial, "VC参考线 | VC A").last().expect("input selector");
        click(&mut render, selector, egui::Modifiers::NONE);
        let menu = render(vec![], egui::Modifiers::NONE);
        assert!(!positions(&menu, "VC参考线 | VC F").is_empty());
        let vc_c = *positions(&menu, "VC参考线 | VC C").last().unwrap();
        click(&mut render, vc_c, egui::Modifiers::NONE);
        let batch = render(vec![], egui::Modifiers::NONE);
        let vc_b = positions(&batch, "VC参考线 | VC B")[0];
        click(&mut render, vc_b, egui::Modifiers::COMMAND);
        let batch = render(vec![], egui::Modifiers::NONE);
        let vc_a = positions(&batch, "VC参考线 | VC A")[0];
        click(&mut render, vc_a, egui::Modifiers::SHIFT);
        let batch = render(vec![], egui::Modifiers::NONE);
        let selector = *positions(&batch, "VC参考线 | VC C").iter()
            .min_by(|left, right| left.y.total_cmp(&right.y)).unwrap();
        click(&mut render, selector, egui::Modifiers::NONE);
        let menu = render(vec![], egui::Modifiers::NONE);
        assert!(!positions(&menu, "VC参考线 | VC F").is_empty());
        let same_target = *positions(&menu, "VC参考线 | VC C").last().unwrap();
        click(&mut render, same_target, egui::Modifiers::NONE);
        assert_eq!(workspace.left_target, Some(Vc(vc::Level::C)));
        assert_eq!(workspace.batch_targets.selected(), [Vc(vc::Level::C), Vc(vc::Level::B), Vc(vc::Level::A)]);
        let snapshot = runtime.snapshot();
        assert!(snapshot.workspace.curves.is_empty());
        assert!(!snapshot.workspace_can_undo);
    }
}

pub struct WorkspaceViewState {
    pub selected_ids: BTreeSet<u64>,
    curve_table_selection: TargetSelection<u64>,
    data_manager: Option<crate::analysis_data_manager::DataManager>,
    slot_picker: Option<SlotPicker<SlotChoice>>,
    transfer_pending: Option<PendingTransfer>,
    dataset_transfer: Option<(DerivationSource, u64)>,
    observed_transfer_choices: Vec<SlotChoice>,
    implicit_manual_transfer: bool,
    analysis_options: Option<AnalysisOptions>,
    pending_batch: Option<BatchDerivation<DerivationTarget>>,
    pub right_tab: WsRightTab,
    pub add_channel: usize,
    pub add_trace: TraceKind,
    add_dataset: Option<u64>,
    add_archive: Option<u64>,
    add_use_archive: bool,
    pub op_name: String,
    pub op_unit: String,
    left_target: Option<DerivationTarget>,
    pub right_id: Option<u64>,
    pub coh_id: Option<u64>,
    coherence_enabled: bool,
    pub derive_dir: DeriveDir,
    pub derive_result: PsdResult,
    pub derive_trace: TraceKind,
    batch_targets: TargetSelection<DerivationTarget>,
    target_generation: u64,
    pub derive_floor: f64,
    pub derive_input_factor: f64,
    pub derive_transfer_factor: f64,
    allow_dimensionless: bool,
    derive_fmin: String,
    derive_fmax: String,
    operation: OperationView,
    hold_results: bool,
    manual_transfer_pending: Option<u64>,
    // Graphical dB control point editor
    edit_curve_id: Option<u64>,
    draft: CurveDraft,
    edit_history: CurveEditHistory,
    pending_edit: Option<PendingCurveEdit>,
    cleared_editor: Option<u64>,
    editor_generation: u64,
    committed_points: Option<Vec<[f64; 2]>>,
    original_editor_curve: RealCurve,
    editor_workspace: std::sync::Weak<vna_core::workspace::Document>,
    recipe: Option<Arc<DerivationRecipe>>,
    recipe_options: Option<(u64, DeriveDir, DerivationOptions)>,
    transfer_plot: PlotPanelState,
    conversion_plot: PlotPanelState,
    show_source_inputs: bool,
    conversion_selection: Option<Vec<u64>>,
    visible_time: Option<VisibleTime>,
    observed_derivation: Vec<u64>,
    preview_request: Option<(std::sync::Weak<vna_core::workspace::Document>, Vec<u64>, WorkspaceDisplayOptions)>,
    export_template: String,
    export_ready: Option<mpsc::Receiver<Prepared>>,
    export_confirmation: Option<(std::path::PathBuf, Prepared)>,
    load_details: Option<Arc<LoadReport>>,
    toolbox_width: Option<f32>,
}

enum VisibleTime {
    Pending(mpsc::Receiver<Option<WorkspacePreview>>),
    Display(WorkspacePreview),
    Unchanged,
}

enum CurveEdit {
    Change(ProfileChange),
    Restore(HistoryStep),
}

struct PendingCurveEdit {
    done: mpsc::Receiver<()>,
    edit: CurveEdit,
    curve: u64,
    cleared: bool,
}

#[derive(Default)]
struct CurveDraft {
    points: ControlPoints,
    selected: Option<usize>,
    before: Option<ControlPoints>,
    gesture_start: Option<ControlPoints>,
}

impl CurveDraft {
    fn checkpoint(&mut self) {
        self.finish_gesture();
        if self.before.is_none() {
            self.before = Some(self.points.clone());
        }
    }

    fn replace(&mut self, points: ControlPoints) {
        if self.points != points {
            self.checkpoint();
            self.points = points;
            self.selected = None;
        }
    }

    fn begin_gesture(&mut self) {
        if self.gesture_start.is_none() {
            self.gesture_start = Some(self.points.clone());
        }
    }

    fn finish_gesture(&mut self) {
        if let Some(previous) = self.gesture_start.take().filter(|previous| previous != &self.points) {
            self.before.get_or_insert(previous);
        }
    }
}

impl Default for WorkspaceViewState {
    fn default() -> Self {
        Self {
            selected_ids: BTreeSet::new(),
            curve_table_selection: TargetSelection::default(),
            data_manager: None,
            slot_picker: None,
            transfer_pending: None,
            dataset_transfer: None,
            observed_transfer_choices: Vec::new(),
            implicit_manual_transfer: false,
            analysis_options: None,
            pending_batch: None,
            right_tab: WsRightTab::Parameters,
            add_channel: 0,
            add_trace: TraceKind::Psd,
            add_dataset: None,
            add_archive: None,
            add_use_archive: false,
            op_name: "派生曲线".into(),
            op_unit: "(m/s^2)^2/Hz".into(),
            left_target: None,
            right_id: None,
            coh_id: None,
            coherence_enabled: true,
            derive_dir: DeriveDir::BaseToTop,
            derive_result: PsdResult::Psd,
            derive_trace: TraceKind::Psd,
            batch_targets: Default::default(),
            target_generation: 0,
            derive_floor: DerivationOptions::default().regularization_floor,
            derive_input_factor: 1.0,
            derive_transfer_factor: 1.0,
            allow_dimensionless: true,
            derive_fmin: String::new(),
            derive_fmax: String::new(),
            operation: OperationView::default(),
            hold_results: false,
            manual_transfer_pending: None,
            edit_curve_id: None,
            draft: Default::default(),
            edit_history: Default::default(),
            pending_edit: None,
            cleared_editor: None,
            editor_generation: 0,
            committed_points: None,
            original_editor_curve: RealCurve { x: vec![], y: vec![] },
            editor_workspace: Default::default(),
            recipe: None,
            recipe_options: None,
            transfer_plot: PlotPanelState::new("ws-transfer", "传递率曲线", TraceKind::Frf),
            conversion_plot: PlotPanelState::new_workspace_result(),
            show_source_inputs: false,
            conversion_selection: None,
            visible_time: None,
            observed_derivation: Vec::new(),
            preview_request: None,
            export_template: "{name}_{mode}".into(),
            export_ready: None,
            export_confirmation: None,
            load_details: None,
            toolbox_width: None,
        }
    }
}

impl WorkspaceViewState {
    pub(crate) fn set_analysis_options(&mut self, options: &AnalysisOptions) {
        self.analysis_options = Some(options.clone());
    }

    pub(crate) fn project_controls(
        &self, snapshot: &Snapshot, analysis: &AnalysisOptions, show_page: bool,
    ) -> WorkspaceControls {
        let draft = self.derivation_draft(&snapshot.workspace.curves, self.derive_result)
            .filter(|draft| draft.targets.len() <= 128 && draft.options.validate().is_ok());
        WorkspaceControls {
            analysis: analysis.clone(), draft, export_template: self.export_template.clone(), show_page,
        }
    }

    pub(crate) fn restore_project_controls(&mut self, controls: &WorkspaceControls, snapshot: &Snapshot) {
        self.target_generation = snapshot.workspace_generation;
        self.set_analysis_options(&controls.analysis);
        self.export_template.clone_from(&controls.export_template);
        let Some(draft) = &controls.draft else { return };
        self.observed_derivation.clone_from(&snapshot.last_derivation_ids);
        let curve = snapshot.workspace.curves.iter()
            .find(|curve| curve.id == draft.transfer && curve.trace == TraceKind::Frf);
        self.right_id = curve.map(|curve| curve.id);
        self.dataset_transfer = curve.and_then(|curve| snapshot.source_for_transfer_curve(curve)
            .map(|source| (source, curve.id)));
        self.implicit_manual_transfer = draft.transfer == 0;
        self.left_target = draft.targets.first().copied();
        self.batch_targets.replace(draft.targets.clone());
        self.op_name.clone_from(&draft.name_template);
        self.op_unit.clone_from(&draft.output_unit);
        self.derive_trace = draft.trace;
        self.derive_result = draft.result;
        self.apply_derivation_options(draft.transfer, &draft.options, draft.coherence_id);
    }

    pub(crate) fn share_analysis_interaction(&mut self, mode: &AnalysisPlotMode) {
        self.transfer_plot.share_analysis_interaction(mode);
        self.conversion_plot.share_analysis_interaction(mode);
    }

    fn select_derivation_target(&mut self, target: DerivationTarget) {
        self.left_target = Some(target);
        self.batch_targets.replace(vec![target]);
    }

    fn click_derivation_target(&mut self, rows: &[DerivationTarget], index: usize, modifiers: egui::Modifiers) {
        if self.batch_targets.click(rows, index, modifiers.command, modifiers.shift) {
            self.sync_batch_target();
        }
    }

    fn sync_batch_target(&mut self) {
        if let Some(first) = self.batch_targets.selected().first() {
            self.left_target = Some(*first);
        }
    }

    fn current_transfer(&self, snapshot: &Snapshot) -> Option<SlotChoice> {
        let id = self.right_id?;
        let curve = snapshot.workspace.curves.iter()
            .find(|curve| curve.id == id && curve.trace == TraceKind::Frf)?;
        if let Some((source, _)) = self.dataset_transfer.filter(|(_, selected)| *selected == id) {
            Some(SlotChoice::Dataset(source))
        } else if curve.provenance.metadata.contains_key("manual_transfer_points") {
            Some(SlotChoice::ManualTransfer)
        } else {
            Some(SlotChoice::Transfer(id))
        }
    }

    fn choose_transfer(&mut self, choice: SlotChoice, snapshot: &Snapshot, runtime: &Runtime) {
        self.implicit_manual_transfer = choice == SlotChoice::ManualTransfer;
        match choice {
            SlotChoice::Transfer(id) => self.right_id = Some(id),
            SlotChoice::ManualTransfer => select_manual_transfer(self, snapshot, runtime),
            SlotChoice::Dataset(source) if self.current_transfer(snapshot) != Some(choice) => {
                let (ready, selection) = mpsc::channel();
                self.transfer_pending = Some(PendingTransfer::Preparing { source, selection });
                runtime.request(Request::Workspace(WorkspaceRequest::SelectDerivationSource { source, ready }));
            }
            _ => {}
        }
    }

    fn sync_transfer_choices(&mut self, options: &[SlotRow<SlotChoice>], snapshot: &Snapshot, runtime: &Runtime) {
        if snapshot.busy || self.transfer_pending.is_some() || self.manual_transfer_pending.is_some() {
            return;
        }
        let choices: Vec<_> = options.iter().map(|row| row.value).collect();
        let current = self.current_transfer(snapshot);
        if choices == self.observed_transfer_choices && (self.right_id.is_none() || current.is_some()) {
            return;
        }
        let preferred = preferred_transfer(current, &choices, SlotChoice::ManualTransfer);
        self.observed_transfer_choices = choices;
        if current == preferred {
            return;
        }
        if let Some(choice) = preferred {
            self.right_id = None;
            self.implicit_manual_transfer = choice == SlotChoice::ManualTransfer;
            if self.implicit_manual_transfer {
                self.right_id = manual_transfer(snapshot).map(|curve| curve.id);
            } else {
                self.choose_transfer(choice, snapshot, runtime);
            }
        }
    }

    fn render_batch_targets(&mut self, ui: &mut egui::Ui, candidates: &[(DerivationTarget, String)]) {
        const HEIGHT: f32 = 92.;
        let ids: Vec<_> = candidates.iter().map(|row| row.0).collect();
        let row_height = ui.spacing().interact_size.y.max(ui.text_style_height(&egui::TextStyle::Body));
        let stride = row_height + ui.spacing().item_spacing.y;
        let page = ((HEIGHT / stride).floor() as usize).saturating_sub(1).max(1);
        let focus = ui.make_persistent_id("workspace_batch_list");
        let focused = ui.memory(|memory| memory.has_focus(focus))
            && self.slot_picker.is_none() && self.data_manager.is_none()
            && self.load_details.is_none() && self.export_confirmation.is_none();
        let mut scroll_to = None;
        if focused {
            ui.memory_mut(|memory| memory.set_focus_lock_filter(focus, egui::EventFilter {
                horizontal_arrows: true,
                vertical_arrows: true,
                ..Default::default()
            }));
            self.batch_targets.focus(&ids);
            let before = self.batch_targets.current_index(&ids);
            for (key, modifiers) in take_table_keys(ui) {
                if self.batch_targets.key(&ids, key, page, modifiers.command, modifiers.shift) {
                    self.sync_batch_target();
                }
            }
            scroll_to = self.batch_targets.current_index(&ids).filter(|index| Some(*index) != before);
        }
        ui.set_min_height(68.);
        egui::ScrollArea::vertical().id_source("ws_batch_targets").max_height(HEIGHT)
            .auto_shrink([false, false]).show_rows(ui, row_height, candidates.len(), |ui, visible| {
                ui.interact(ui.clip_rect(), focus, egui::Sense::focusable_noninteractive());
                let width = (ui.available_width() - 2. * ui.spacing().button_padding.x - 2.).max(0.);
                if let Some(index) = scroll_to {
                    let mut row = ui.max_rect();
                    row.min.y += (index as f32 - visible.start as f32) * stride;
                    row.max.y = row.min.y + row_height;
                    if row.min.y < ui.clip_rect().min.y || row.max.y > ui.clip_rect().max.y {
                        ui.scroll_to_rect(row, Some(egui::Align::Center));
                    }
                }
                for index in visible {
                    let (target, label) = &candidates[index];
                    let checked = self.batch_targets.selected().contains(target);
                    let sense = egui::Sense { focusable: false, ..egui::Sense::click() };
                    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, row_height), sense);
                    let visuals = ui.style().interact_selectable(&response, checked);
                    if checked || response.hovered() {
                        ui.painter().rect(rect, visuals.rounding, visuals.weak_bg_fill, visuals.bg_stroke);
                    } else if index % 2 != 0 {
                        ui.painter().rect_filled(rect, 0.0, ui.visuals().faint_bg_color);
                    }
                    if index + 1 < candidates.len() {
                        ui.painter().hline(
                            rect.x_range(),
                            rect.bottom() + ui.spacing().item_spacing.y * 0.5,
                            egui::Stroke::new(0.75, ui.visuals().widgets.noninteractive.bg_stroke.color),
                        );
                    }
                    let padding = ui.spacing().button_padding.x;
                    let text = single_line(ui, label, (width - 2. * padding).max(0.), egui::TextStyle::Body);
                    let offset = egui::vec2(padding, -0.5 * text.size().y);
                    ui.painter().galley(rect.left_center() + offset, text, visuals.text_color());
                    let response = response.on_hover_text(label);
                    if focused && self.batch_targets.current_index(&ids) == Some(index) {
                        ui.painter().rect_stroke(response.rect.shrink(1.), 0., ui.visuals().selection.stroke);
                    }
                    if response.is_pointer_button_down_on() || response.clicked() {
                        ui.memory_mut(|memory| {
                            if !memory.has_focus(focus) {
                                memory.request_focus(focus);
                            }
                        });
                    }
                    if response.clicked() {
                        self.click_derivation_target(&ids, index, ui.input(|input| input.modifiers));
                    }
                }
            });
    }

    fn render_derivation_targets(&mut self, ui: &mut egui::Ui, rows: &[(DerivationTarget, String)]) {
        for (target, label) in rows {
            if ui.selectable_label(self.left_target == Some(*target), label).clicked() {
                if self.left_target != Some(*target) {
                    self.select_derivation_target(*target);
                }
                ui.close_menu();
            }
        }
    }

    fn derivation_rows(
        &self, curves: &[WorkspaceCurve], sources: &[InputChoice], has_phase: bool,
    ) -> Vec<(DerivationTarget, String)> {
        let use_sources = self.derive_trace == TraceKind::Psd || has_phase;
        let source_labels: BTreeSet<_> = sources.iter().map(|choice| choice.label.as_str()).collect();
        let mut rows: Vec<_> = sources.iter().filter(|_| use_sources).map(|choice| {
            (DerivationTarget::Dataset {
                dataset: choice.source.dataset, channel: choice.source.channel,
            }, choice.label.clone())
        }).collect();
        let mut workspace_rows: Vec<_> = curves.iter()
            .filter(|curve| (curve.vc_reference_level().is_none() || curve.provenance.metadata.contains_key("recipe_embedded"))
                && self.accepts_derivation_target(curve, has_phase)
                && !(curve.provenance.metadata.contains_key("workspace_dataset_input")
                    && source_labels.contains(curve.name.as_str())))
            .map(|curve| (DerivationTarget::Curve(curve.id), format!("#{} {}", curve.id, curve.name)))
            .collect();
        if rows.is_empty() {
            rows.append(&mut workspace_rows);
        }
        if self.derive_trace == TraceKind::Psd {
            rows.extend(vc::LEVELS.map(|level| (DerivationTarget::Vc(level), format!("VC参考线 | {}", level.name()))));
        }
        rows.append(&mut workspace_rows);
        rows
    }

    fn left_curve_id(&self, curves: &[WorkspaceCurve]) -> Option<u64> {
        self.left_target?.resolve_for_trace(curves, self.derive_trace)
    }

    fn freshness_matches(&self, snapshot: &Snapshot) -> bool {
        let Some(batch) = snapshot.fresh_derivation() else { return false };
        if let Some(settings) = snapshot.fresh_derivation_settings() {
            if Some(&settings.analysis) != self.analysis_options.as_ref() {
                return false;
            }
        }
        let curves = &snapshot.workspace.curves;
        let Some(draft) = self.derivation_draft(curves, batch.result) else { return false };
        let targets_match = match snapshot.fresh_derivation_targets() {
            Some(selected) => selected == draft.targets,
            None => draft.targets.iter()
                .map(|target| target.resolve_for_trace(curves, draft.trace))
                .eq(batch.targets.iter().copied().map(Some)),
        };
        targets_match && batch.transfer == draft.transfer
            && batch.output_unit == draft.output_unit && batch.trace == draft.trace
            && batch.options == draft.options && batch.coherence_id == draft.coherence_id
            && batch.name_template == draft.name_template
    }

    fn submit_pending_batch(&mut self, runtime: &Runtime) {
        let Some(batch) = self.pending_batch.take() else { return };
        let request = if let Some(analysis) = &self.analysis_options {
            let transfer = self.dataset_transfer
                .and_then(|(source, id)| (id == batch.transfer).then_some(source));
            WorkspaceRequest::RunBatchWithSettings {
                batch,
                settings: BatchSettings { analysis: analysis.clone(), transfer },
            }
        } else {
            WorkspaceRequest::RunBatch(batch)
        };
        runtime.request(Request::Workspace(request));
    }

    fn start_export(&mut self, snapshot: &Snapshot, runtime: &Runtime, status: &mut Option<String>) {
        if !self.freshness_matches(snapshot) {
            *status = Some("结果待更新，完成计算后才能批量导出".into());
            return;
        }
        let (ready, receiver) = mpsc::channel();
        self.export_ready = Some(receiver);
        *status = None;
        runtime.request(Request::PrepareDerivationExport {
            expected: snapshot.workspace.clone(), mode: self.derive_result,
            template: self.export_template.clone(),
            interpolation: self.conversion_plot.interpolation_defaults(), ready,
        });
    }

    fn render_export(
        &mut self, ctx: &egui::Context, snapshot: &Snapshot, runtime: &Runtime, status: &mut Option<String>,
    ) {
        let is_current = |state: &Self, prepared: &Prepared| {
            state.freshness_matches(snapshot) && prepared.matches(
                &snapshot.workspace, state.derive_result, &state.export_template,
                state.conversion_plot.interpolation_defaults(),
            )
        };
        if !snapshot.busy {
            if let Some(receiver) = self.export_ready.take() {
                match receiver.try_recv() {
                    Ok(prepared) if is_current(self, &prepared) => {
                        if let Some(directory) = dialogs::pick_folder("导出全部换算结果") {
                            self.export_confirmation = Some((directory, prepared));
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => self.export_ready = Some(receiver),
                    _ => {}
                }
            }
        }
        let Some((_, prepared)) = &self.export_confirmation else { return };
        if !is_current(self, prepared) {
            self.export_confirmation = None;
            *status = Some("换算结果或导出设置已变化，请重新发起导出".into());
            return;
        }
        let names = prepared.names();
        let count = names.len();
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        theme::dialog_window(ctx, "确认批量导出").open(&mut open).resizable(false).show(ctx, |ui| {
            ui.label(format!("将导出 {count} 条曲线及同名 JSON 元数据"));
            for name in names.take(5) {
                ui.label(format!("{name}.csv"));
            }
            if count > 5 {
                ui.label(format!("… 共 {count} 条"));
            }
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                cancel = ui.button("取消").clicked();
                let p = Palette::of(ui.visuals().dark_mode);
                confirm = ui.add_enabled(!snapshot.busy, theme::primary_action("导出", p)).clicked();
            });
        });
        if confirm {
            if let Some((directory, prepared)) = self.export_confirmation.take() {
                runtime.request(Request::ExportDerivation { directory, prepared });
            }
        } else if !open || cancel {
            self.export_confirmation = None;
        }
    }

    fn render_batch_controls(
        &mut self, ui: &mut egui::Ui, snapshot: &Snapshot, runtime: &Runtime, p: Palette,
        status: &mut Option<String>,
    ) {
        let curves = &snapshot.workspace.curves;
        let batch = self.derivation_draft(curves, self.derive_result)
            .filter(|_| self.transfer_pending.is_none() && self.manual_transfer_pending.is_none());
        let idle = !snapshot.busy && self.export_ready.is_none() && self.export_confirmation.is_none();
        let load_report = snapshot.load_report.as_ref().filter(|report| {
            report.finished && (!report.outcomes.is_empty() || !report.skipped.is_empty())
        });
        let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.;
        let size = egui::vec2(width, 24.);
        let button = egui::Button::new;
        ui.horizontal(|ui| {
            if theme::centered_button(ui, size, idle && batch.is_some(), button("全部计算")).clicked() {
                if let Some(batch) = batch.clone() {
                    *status = None;
                    self.pending_batch = Some(batch);
                }
            }
            if theme::centered_button(ui, size, idle && self.freshness_matches(snapshot), button("全部导出")).clicked() {
                self.start_export(snapshot, runtime, status);
            }
        });
        ui.horizontal(|ui| {
            let can_cancel = snapshot.derivation_report.as_ref().is_some_and(|report| report.can_cancel());
            if theme::centered_button(ui, size, can_cancel, button("取消任务").fill(p.danger))
                .on_hover_text("在当前目标完成后取消剩余任务").clicked()
            {
                *status = None;
                runtime.request(Request::CancelDerivationBatch);
            }
            if theme::centered_button(ui, size, load_report.is_some(), button("加载详情")).clicked() {
                self.load_details = load_report.cloned();
            }
        });
        ui.horizontal(|ui| {
            if theme::centered_button(ui, size, idle, button("保存配方")).clicked() {
                if let Some(mut batch) = snapshot.fresh_derivation().cloned().filter(|_| self.freshness_matches(snapshot)) {
                    batch.targets.retain(|id| *id != 0);
                    if batch.trace == TraceKind::Psd {
                        batch.result = self.derive_result;
                    }
                    self.save_derivation_recipe(snapshot, batch, status);
                } else {
                    *status = Some("请先完成一次有效计算，再保存处理配方".into());
                }
            }
            if theme::centered_button(ui, size, idle, button("加载配方")).clicked() {
                if let Some(path) = dialogs::open_file("加载处理配方", &[("JSON", "*.json")]) {
                    runtime.request(Request::Workspace(WorkspaceRequest::OpenRecipe { path }));
                }
            }
        });
        render_batch_status(ui, snapshot.derivation_report.as_deref());
        if !snapshot.busy && !snapshot.last_derivation_ids.is_empty() && !self.freshness_matches(snapshot) {
            ui.label(egui::RichText::new("结果待更新").color(p.accent));
        }
        ui.horizontal(|ui| {
            theme::gray_cell_label(ui, "输出命名", p);
            ui.add(egui::TextEdit::singleline(&mut self.export_template).desired_width(ui.available_width()))
                .on_hover_text("批量导出命名模板，可使用 {name} 和 {mode}");
        });
    }

    fn render_load_details(&mut self, ctx: &egui::Context) {
        let Some(report) = &self.load_details else { return };
        let details = report.detail_text();
        let size = ctx.screen_rect().size();
        let mut open = true;
        let mut close = false;
        theme::dialog_window(ctx, "数据加载报告")
            .open(&mut open)
            .default_size(egui::vec2((size.x - 28.).clamp(0., 680.), (size.y - 44.).clamp(0., 360.)))
            .show(ctx, |ui| {
                ui.label(report.detail_summary());
                egui::ScrollArea::vertical().max_height(260.).show(ui, |ui| {
                    ui.add(egui::TextEdit::multiline(&mut details.as_str()).desired_width(f32::INFINITY));
                });
                ui.horizontal(|ui| {
                    if ui.button("复制详情").clicked() {
                        ui.output_mut(|output| output.copied_text = details.clone());
                    }
                    close = ui.button("关闭").clicked();
                });
            });
        if !open || close || ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.load_details = None;
        }
    }

    fn sync_derivation(&mut self, snapshot: &Snapshot) {
        if self.observed_derivation == snapshot.last_derivation_ids {
            return;
        }
        self.observed_derivation.clone_from(&snapshot.last_derivation_ids);
        if let (Some(batch), Some(settings), Some((source, id))) = (
            snapshot.fresh_derivation(), snapshot.fresh_derivation_settings(), self.dataset_transfer,
        ) {
            if self.right_id == Some(id) && settings.transfer == Some(source) {
                self.right_id = Some(batch.transfer);
                self.dataset_transfer = Some((source, batch.transfer));
                if let Some((recipe_transfer, _, _)) = &mut self.recipe_options {
                    if *recipe_transfer == id {
                        *recipe_transfer = batch.transfer;
                    }
                }
            }
        }
        if self.implicit_manual_transfer && self.right_id.is_none() {
            self.right_id = manual_transfer(snapshot).map(|curve| curve.id);
        }
        self.conversion_selection = None;
        self.visible_time = None;
        if let Some(curve) = snapshot.last_derivation_ids.first()
            .and_then(|id| snapshot.workspace.curves.iter().find(|curve| curve.id == *id))
        {
            self.derive_result = curve.derivation_view_mode().unwrap_or_else(|| {
                result_modes().into_iter().find(|(mode, _)| mode.trace() == curve.trace)
                    .map_or(PsdResult::Psd, |(mode, _)| mode)
            });
        }
    }

    fn request_visible_time(&mut self, runtime: &Runtime, dark: bool) {
        let curves = self.conversion_plot.visible_workspace_psd(dark);
        self.visible_time = Some(if curves.is_empty() {
            VisibleTime::Unchanged
        } else {
            let (ready, result) = mpsc::channel();
            runtime.request(Request::PreviewVisiblePsdTime { curves, ready });
            VisibleTime::Pending(result)
        });
    }

    fn change_conversion_mode(
        &mut self, mode: PsdResult, snapshot: &Snapshot, runtime: &Runtime, dark: bool,
    ) {
        if mode == self.derive_result { return; }
        let calculated = snapshot.last_derivation_ids.iter().any(|id| {
            snapshot.derivation_psd.contains_key(id) || snapshot.workspace.curves.iter().any(|curve| {
                curve.id == *id && curve.provenance.metadata.contains_key("derivation")
            })
        });
        self.derive_result = mode;
        self.preview_request = None;
        if mode == PsdResult::ApproximateTime && !calculated && self.conversion_plot.has_workspace_psd() {
            self.request_visible_time(runtime, dark);
        } else if calculated || self.visible_time.is_none() {
            self.visible_time = None;
            let _ = self.conversion_plot.before_workspace_power_replot(false, dark);
        }
    }

    fn poll_visible_time(&mut self, dark: bool) {
        let Some(VisibleTime::Pending(result)) = &self.visible_time else { return; };
        match result.try_recv() {
            Ok(Some(preview)) => {
                let _ = self.conversion_plot.before_workspace_power_replot(false, dark);
                self.visible_time = Some(VisibleTime::Display(preview));
            }
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                self.visible_time = Some(VisibleTime::Unchanged);
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn request_conversion_preview(
        &mut self, snapshot: &Snapshot, runtime: &Runtime, ids: &[u64], options: WorkspaceDisplayOptions,
    ) {
        let source = Arc::downgrade(&snapshot.workspace);
        let pending = self.preview_request.as_ref().is_some_and(|(previous, targets, requested)| {
            previous.ptr_eq(&source) && targets == ids && *requested == options
        });
        if !snapshot.busy && !pending {
            self.preview_request = Some((source, ids.to_vec(), options));
            runtime.request(Request::PreviewWorkspaceResult {
                expected: snapshot.workspace.clone(),
                ids: ids.to_vec(),
                options,
            });
        }
    }

    pub(crate) fn render_detached(&mut self, ctx: &egui::Context, p: Palette, status: &mut Option<String>) {
        self.transfer_plot.render_detached(ctx, PlotSlot::Upper, p, status);
        self.conversion_plot.render_detached(ctx, PlotSlot::Upper, p, status);
    }

    fn sync_control_points(&mut self, curve: &WorkspaceCurve, document: &Arc<vna_core::workspace::Document>) -> vna_core::Result<()> {
        let changed_curve = self.edit_curve_id != Some(curve.id);
        let same_document = self.editor_workspace.ptr_eq(&Arc::downgrade(document));
        if !changed_curve && same_document {
            return Ok(());
        }
        let committed = curve.db_control_points().map(point_pairs);
        let original = curve.db_profile_source()?;
        let basis = original.as_ref().unwrap_or(&curve.data);
        let source = db_values(basis);
        let changed_source = !same_point_source(&self.original_editor_curve, &source);
        if changed_curve || committed != self.committed_points || changed_source {
            let points = match &committed {
                Some(points) => points.clone(),
                None if self.cleared_editor == Some(curve.id) => Vec::new(),
                None => point_pairs(curves::sample_editor_db_points(&source, is_power(curve.trace))?),
            };
            self.draft = CurveDraft { points, ..Default::default() };
        }
        self.original_editor_curve = source;
        self.committed_points = committed;
        self.edit_curve_id = Some(curve.id);
        self.editor_workspace = Arc::downgrade(document);
        Ok(())
    }

    fn reset_curve_editor(&mut self) {
        self.edit_curve_id = None;
        self.draft = CurveDraft::default();
        self.cleared_editor = None;
        self.edit_history = CurveEditHistory::default();
        self.pending_edit = None;
    }

    fn poll_curve_edit(&mut self, snapshot: &Snapshot) {
        if self.editor_generation != snapshot.workspace_generation {
            self.reset_curve_editor();
            self.editor_generation = snapshot.workspace_generation;
        }
        let Some(pending) = self.pending_edit.as_ref() else { return };
        if snapshot.busy {
            return;
        }
        let accepted = match pending.done.try_recv() {
            Ok(()) => true,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => false,
        };
        let Some(pending) = self.pending_edit.take() else { return };
        self.draft = CurveDraft::default();
        self.editor_workspace = Default::default();
        self.committed_points = None;
        self.original_editor_curve = RealCurve { x: vec![], y: vec![] };
        if !accepted {
            return;
        }
        self.cleared_editor = pending.cleared.then_some(pending.curve);
        match pending.edit {
            CurveEdit::Change(change) => self.edit_history.record(change),
            CurveEdit::Restore(step) => self.edit_history.advance(step),
        }
        if let Some(curve) = snapshot.workspace.curves.iter().find(|curve| curve.id == pending.curve) {
            self.edit_curve_id = Some(curve.id);
            self.sync_recipe_psd_profile(curve);
            match curve.trace {
                TraceKind::Frf => self.right_id = Some(curve.id),
                TraceKind::Psd => {
                    self.derive_result = PsdResult::Psd;
                    let visible = self.conversion_selection.as_deref().unwrap_or(&snapshot.last_derivation_ids);
                    if !visible.contains(&curve.id) {
                        self.conversion_selection = Some(vec![curve.id]);
                    }
                }
                _ => {}
            }
        }
    }

    fn sync_recipe_psd_profile(&mut self, curve: &WorkspaceCurve) {
        if let (Some((_, _, options)), Some(label)) = (self.recipe_options.as_mut(), curve.result_psd_profile_label()) {
            if options.result_psd_profile.as_ref().map_or(true, |profile| profile.label == label) {
                options.result_psd_profile = curve.result_psd_control_points().map(|control| {
                    curves::ResultPsdProfile { label: label.to_owned(), control }
                });
            }
        }
    }

    fn submit_curve_edit(&mut self, runtime: &Runtime, snapshot: &Snapshot, edit: CurveEdit) -> vna_core::Result<()> {
        let (id, points, show_samples) = match &edit {
            CurveEdit::Change(change) => (change.curve, &change.after, false),
            CurveEdit::Restore(step) => {
                let Some(change) = self.edit_history.next(*step) else { return Ok(()) };
                let points = match step { HistoryStep::Undo => &change.before, HistoryStep::Redo => &change.after };
                let show = matches!(step, HistoryStep::Undo) && change.show_sample_after_undo;
                (change.curve, points, show)
            }
        };
        let control = points.as_deref().map(point_curve);
        if let Some(control) = &control {
            vna_formats::curve_points::validate(control)?;
        }
        let (committed, done) = mpsc::channel();
        self.pending_edit = Some(PendingCurveEdit {
            done, edit, curve: id, cleared: control.is_none() && !show_samples,
        });
        runtime.request(Request::Workspace(WorkspaceRequest::EditDbProfile {
            id, control, expected: snapshot.workspace.clone(), committed,
        }));
        Ok(())
    }

    fn restore_recipe(&mut self, recipe: &DerivationRecipe, snapshot: &Snapshot) -> vna_core::Result<()> {
        let transfer = recipe.transfer.resolve(&snapshot.workspace, TraceKind::Frf)?;
        let targets = recipe.resolve_targets(&snapshot.workspace)?;
        let coherence = recipe.coherence.as_ref().map(|reference| reference.resolve(&snapshot.workspace, TraceKind::Coherence)).transpose()?;
        self.right_id = Some(transfer);
        self.dataset_transfer = snapshot.workspace.curves.iter().find(|curve| curve.id == transfer)
            .and_then(|curve| snapshot.source_for_transfer_curve(curve))
            .map(|source| (source, transfer));
        let targets: Vec<_> = targets.into_iter().filter_map(|id| snapshot.workspace.curves.iter()
            .find(|curve| curve.id == id).map(|curve| {
                if curve.provenance.metadata.contains_key("recipe_embedded") {
                    DerivationTarget::Curve(id)
                } else {
                    DerivationTarget::from_curve(curve)
                }
            })).collect();
        self.left_target = targets.first().copied();
        self.batch_targets.replace(if recipe.batch {
            targets
        } else {
            self.left_target.into_iter().collect()
        });
        self.op_name.clone_from(&recipe.name_template);
        self.export_template = recipe.export_name_template.clone().unwrap_or_else(|| "{name}_{mode}".into());
        self.op_unit.clone_from(&recipe.output_unit);
        self.derive_trace = recipe.trace;
        self.derive_result = recipe.result;
        self.apply_derivation_options(transfer, &recipe.options, coherence);
        self.conversion_plot.restore_interpolation_defaults(recipe.interpolation);
        self.transfer_plot.restore_interpolation_defaults(recipe.interpolation);
        self.right_tab = WsRightTab::Parameters;
        Ok(())
    }

    fn apply_derivation_options(&mut self, transfer: u64, options: &DerivationOptions, coherence: Option<u64>) {
        self.coh_id = coherence;
        self.coherence_enabled = options.automatic_coherence || coherence.is_some();
        self.derive_dir = options.direction;
        self.derive_floor = options.regularization_floor;
        self.derive_input_factor = options.input_factor;
        self.derive_transfer_factor = options.transfer_factor;
        self.allow_dimensionless = options.allow_dimensionless;
        let frequency_text = |value: Option<f64>| value.map_or_else(String::new, |value| value.to_string());
        self.derive_fmin = frequency_text(options.frequency_min_hz);
        self.derive_fmax = frequency_text(options.frequency_max_hz);
        self.recipe_options = Some((transfer, self.derive_dir, options.clone()));
    }

    fn derivation_options(&self, transfer: u64) -> Result<DerivationOptions, FrequencyError> {
        let [lower, upper] = frequency_limits(&self.derive_fmin, &self.derive_fmax)?;
        let mut options = self.recipe_options.as_ref()
            .filter(|(id, direction, _)| *id == transfer && *direction == self.derive_dir)
            .map_or_else(DerivationOptions::default, |(_, _, options)| options.clone());
        options.result_psd_profile = self.recipe_options.as_ref()
            .and_then(|(_, _, options)| options.result_psd_profile.clone());
        options.direction = self.derive_dir;
        options.regularization_floor = self.derive_floor;
        options.input_factor = self.derive_input_factor;
        options.transfer_factor = self.derive_transfer_factor;
        options.allow_dimensionless = self.allow_dimensionless;
        options.automatic_coherence = self.coherence_enabled && self.coh_id.is_none()
            && self.derive_trace == TraceKind::Psd;
        options.frequency_min_hz = lower;
        options.frequency_max_hz = upper;
        Ok(options)
    }

    fn accepts_derivation_target(&self, curve: &WorkspaceCurve, transfer_has_phase: bool) -> bool {
        self.accepts_target_in_mode(curve, transfer_has_phase, self.derive_result)
    }

    fn accepts_target_in_mode(&self, curve: &WorkspaceCurve, transfer_has_phase: bool, mode: PsdResult) -> bool {
        match curve.trace {
            TraceKind::Psd => self.derive_trace == TraceKind::Psd,
            TraceKind::Time => transfer_has_phase
                && (self.derive_trace == TraceKind::Time || mode == PsdResult::ApproximateTime),
            _ => false,
        }
    }

    fn derivation_targets(&self, curves: &[WorkspaceCurve], transfer_has_phase: bool) -> Vec<DerivationTarget> {
        self.targets_in_mode(curves, transfer_has_phase, self.derive_result)
    }

    fn targets_in_mode(&self, curves: &[WorkspaceCurve], transfer_has_phase: bool, mode: PsdResult) -> Vec<DerivationTarget> {
        let selected = self.batch_targets.selected();
        let targets = if selected.is_empty() { self.left_target.as_slice() } else { selected };
        targets.iter().copied().filter(|target| match target {
            DerivationTarget::Vc(_) => self.derive_trace == TraceKind::Psd,
            DerivationTarget::Curve(id) => curves.iter().any(|curve| {
                curve.id == *id && self.accepts_target_in_mode(curve, transfer_has_phase, mode)
            }),
            DerivationTarget::Dataset { .. } => self.derive_trace == TraceKind::Psd || transfer_has_phase,
        }).collect()
    }

    fn derivation_draft(&self, curves: &[WorkspaceCurve], mode: PsdResult) -> Option<BatchDerivation<DerivationTarget>> {
        let transfer = curves.iter().find(|curve| Some(curve.id) == self.right_id && curve.trace == TraceKind::Frf);
        let id = transfer.map(|curve| curve.id)
            .or_else(|| (self.right_id.is_none() && self.implicit_manual_transfer).then_some(0))?;
        let targets = self.targets_in_mode(curves, transfer.is_some_and(WorkspaceCurve::has_transfer_phase), mode);
        if targets.is_empty() {
            return None;
        }
        Some(BatchDerivation {
            targets, transfer: id, name_template: self.op_name.clone(),
            output_unit: self.op_unit.clone(), trace: self.derive_trace,
            result: if self.derive_trace == TraceKind::Time { PsdResult::Psd } else { mode },
            options: self.derivation_options(id).ok()?,
            coherence_id: self.coh_id.filter(|_| self.coherence_enabled && self.derive_trace == TraceKind::Psd),
        })
    }

    fn derivation_recipe(&self, snapshot: &Snapshot, batch: BatchDerivation) -> vna_core::Result<DerivationRecipe> {
        let curve = |id| snapshot.workspace.curves.iter().find(|curve| curve.id == id)
            .ok_or_else(|| vna_core::Error::Invalid("所选曲线已更改".into()));
        let transfer = curve(batch.transfer)?;
        let measured = transfer.has_transfer_phase();
        Ok(DerivationRecipe {
            format: "pythonvna-native-derivation".into(), version: 1,
            trace: batch.trace, result: batch.result, transfer: snapshot.recipe_curve_reference(transfer, false)?,
            targets: batch.targets.iter().map(|&id| snapshot.recipe_curve_reference(curve(id)?, measured))
                .collect::<vna_core::Result<_>>()?,
            coherence: batch.coherence_id.map(|id| snapshot.recipe_curve_reference(curve(id)?, false)).transpose()?,
            options: batch.options, output_unit: batch.output_unit, name_template: batch.name_template,
            export_name_template: Some(self.export_template.clone()), batch: batch.targets.len() > 1,
            interpolation: self.conversion_plot.interpolation_defaults(),
        })
    }

    fn save_derivation_recipe(&self, snapshot: &Snapshot, batch: BatchDerivation, status: &mut Option<String>) {
        if let Some(path) = dialogs::save_file("保存派生配方", "derivation.json", "json", &[("JSON", "*.json")]) {
            *status = Some(match self.derivation_recipe(snapshot, batch).and_then(|recipe| recipe.save(&path)) {
                Ok(()) => format!("已保存 {}", path.display()),
                Err(error) => error.to_string(),
            });
        }
    }
}

const CURVE_FILTERS: &[(&str, &str)] = &[
    ("CSV 曲线 (*.csv)", "*.csv"),
    ("Excel 曲线 (*.xlsx)", "*.xlsx"),
];

pub(crate) fn render_workspace_file_menu(ui: &mut egui::Ui, snapshot: &Snapshot, runtime: &Runtime) {
    ui.add_enabled_ui(!snapshot.busy, |ui| {
        ui.menu_button("曲线工作区", |ui| {
            if ui.button("打开工作区…").clicked() {
                if let Some(path) = dialogs::open_file("打开曲线工作区", dialogs::WORKSPACE_FILTERS) {
                    runtime.request(Request::Workspace(WorkspaceRequest::Open { path }));
                }
                ui.close_menu();
            }
            if ui.button("导入曲线…").clicked() {
                if let Some(path) = dialogs::open_file("导入曲线", CURVE_FILTERS) {
                    runtime.request(Request::Workspace(WorkspaceRequest::ImportCurve { path }));
                }
                ui.close_menu();
            }
            if ui.button("保存工作区…").clicked() {
                if let Some(path) = dialogs::save_file("保存曲线工作区", "workspace.vnaworkspace",
                    "vnaworkspace", dialogs::WORKSPACE_FILTERS) {
                    runtime.request(Request::Workspace(WorkspaceRequest::Save { path }));
                }
                ui.close_menu();
            }
            ui.separator();
            for (label, available, command) in [
                ("撤销工作区操作", snapshot.workspace_can_undo, WsCommand::Undo),
                ("重做工作区操作", snapshot.workspace_can_redo, WsCommand::Redo),
            ] {
                if ui.add_enabled(available, egui::Button::new(label)).clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Execute(command)));
                    ui.close_menu();
                }
            }
        });
    });
}

fn single_line(ui: &egui::Ui, text: &str, width: f32, style: egui::TextStyle) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), style.resolve(ui.style()), ui.visuals().text_color(), width.max(0.));
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.fonts(|fonts| fonts.layout_job(job))
}

fn take_table_keys(ui: &egui::Ui) -> Vec<(TargetKey, egui::Modifiers)> {
    ui.input_mut(|input| {
        let mut events = Vec::new();
        input.events.retain(|event| {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = event else {
                return true;
            };
            if modifiers.alt {
                return true;
            }
            let key = match key {
                egui::Key::ArrowUp => TargetKey::Up,
                egui::Key::ArrowDown => TargetKey::Down,
                egui::Key::Home => TargetKey::Home,
                egui::Key::End => TargetKey::End,
                egui::Key::PageUp => TargetKey::PageUp,
                egui::Key::PageDown => TargetKey::PageDown,
                egui::Key::Space => TargetKey::Space,
                egui::Key::A if modifiers.command && !modifiers.shift => TargetKey::All,
                _ => return true,
            };
            events.push((key, *modifiers));
            false
        });
        events
    })
}

fn render_workspace_curve_table(
    ui: &mut egui::Ui, state: &mut WorkspaceViewState, curves: &[WorkspaceCurve],
    snapshot: &Snapshot, runtime: &Runtime, p: Palette,
) {
    const BODY_HEIGHT: f32 = 152.;
    const ROW_HEIGHT: f32 = 22.;
    let ids: Vec<_> = curves.iter().map(|curve| curve.id).collect();
    state.selected_ids.retain(|id| ids.contains(id));
    let mut selection = std::mem::take(&mut state.curve_table_selection);
    selection.retain(&ids);
    if selection.selected().len() != state.selected_ids.len()
        || selection.selected().iter().any(|id| !state.selected_ids.contains(id))
    {
        selection.replace(state.selected_ids.iter().copied().collect());
    }
    let focus = ui.make_persistent_id("workspace_curve_table");
    let focused = ui.memory(|memory| memory.has_focus(focus))
        && state.slot_picker.is_none() && state.data_manager.is_none()
        && state.load_details.is_none() && state.export_confirmation.is_none() && !snapshot.busy;
    let mut scroll_to = None;
    if focused {
        ui.memory_mut(|memory| memory.set_focus_lock_filter(focus, egui::EventFilter {
            horizontal_arrows: true, vertical_arrows: true, ..Default::default()
        }));
        selection.focus(&ids);
        let before = selection.current_index(&ids);
        for (key, modifiers) in take_table_keys(ui) {
            // Qt's table keeps the current row for plain Home/End.
            if matches!(key, TargetKey::Home | TargetKey::End) && !modifiers.command {
                continue;
            }
            selection.key(&ids, key, (BODY_HEIGHT / ROW_HEIGHT) as usize - 1,
                modifiers.command, modifiers.shift);
        }
        scroll_to = selection.current_index(&ids).filter(|index| Some(*index) != before);
    }
    let width = ui.available_width();
    let columns = [width * 0.46, width * 0.21, width * 0.33];
    let (header, _) = ui.allocate_exact_size(egui::vec2(width, 24.), egui::Sense::hover());
    ui.painter().rect(header, 2., p.cell_bg, egui::Stroke::new(0.8, p.border));
    let mut left = header.left();
    for (col_idx, (label, col_w)) in ["名称", "类型", "来源"].into_iter().zip(columns).enumerate() {
        if col_idx > 0 {
            ui.painter().vline(left, header.y_range(), egui::Stroke::new(0.8, p.border));
        }
        ui.painter().text(egui::pos2(left + col_w / 2., header.center().y),
            egui::Align2::CENTER_CENTER, label, egui::TextStyle::Body.resolve(ui.style()), p.text);
        left += col_w;
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.;
        egui::ScrollArea::vertical().id_source("ws_curve_list").max_height(BODY_HEIGHT).animated(false)
            .auto_shrink([false, false]).show_rows(ui, ROW_HEIGHT, curves.len(), |ui, visible| {
                ui.interact(ui.clip_rect(), focus, egui::Sense::focusable_noninteractive());
                if let Some(index) = scroll_to {
                    let top = ui.max_rect().top() + (index as f32 - visible.start as f32) * ROW_HEIGHT;
                    let row = egui::Rect::from_min_size(egui::pos2(ui.max_rect().left(), top),
                        egui::vec2(width, ROW_HEIGHT));
                    if row.top() < ui.clip_rect().top() || row.bottom() > ui.clip_rect().bottom() {
                        ui.scroll_to_rect(row, Some(egui::Align::Center));
                    }
                }
                for index in visible {
                    let curve = &curves[index];
                    let selected = selection.selected().contains(&curve.id);
                    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, ROW_HEIGHT),
                        egui::Sense { focusable: false, ..egui::Sense::click() });
                    if selected || response.hovered() {
                        ui.painter().rect_filled(rect, 0., p.accent_soft);
                    } else if index % 2 != 0 {
                        ui.painter().rect_filled(rect, 0., p.panel_bg);
                    }
                    ui.painter().hline(rect.x_range(), rect.bottom(), egui::Stroke::new(0.75, p.subtle_border));
                    if focused && selection.current_id() == Some(&curve.id) {
                        ui.painter().rect_stroke(rect.shrink(1.), 0., ui.visuals().selection.stroke);
                    }
                    let trace = format!("{:?}", curve.trace);
                    let source = curve.provenance.source_files.first()
                        .and_then(|path| std::path::Path::new(path).file_name())
                        .and_then(|name| name.to_str())
                        .unwrap_or(&curve.provenance.description);
                    let mut left = rect.left();
                    for (col_idx, (value, col_w)) in [curve.name.as_str(), &trace, source].into_iter().zip(columns).enumerate() {
                        if col_idx > 0 {
                            ui.painter().vline(left, rect.y_range(), egui::Stroke::new(0.75, p.subtle_border));
                        }
                        let text = single_line(ui, value, col_w - 12., egui::TextStyle::Body);
                        ui.painter().galley(egui::pos2(left + 5., rect.center().y - text.size().y / 2.),
                            text, p.text);
                        left += col_w;
                    }
                    if response.is_pointer_button_down_on()
                        && !ui.memory(|memory| memory.has_focus(focus))
                    {
                        ui.memory_mut(|memory| memory.request_focus(focus));
                    }
                    if response.clicked() {
                        let modifiers = ui.input(|input| input.modifiers);
                        selection.click(&ids, index, modifiers.command, modifiers.shift);
                    }
                    response.on_hover_text(format!("{}\n{} · {} 点\n{}", curve.name, trace,
                        curve.data.axis().len(), source)).context_menu(|ui| {
                            let ids = if selection.selected().contains(&curve.id) {
                                selection.selected().to_vec()
                            } else { vec![curve.id] };
                            workspace_curve_menu(ui, curve.id, &ids, selection.selected().contains(&curve.id),
                                snapshot, runtime);
                        });
                }
            });
    });
    for id in selection.selected().iter().filter(|id| !state.selected_ids.contains(id)) {
        let Some(curve) = curves.iter().find(|curve| curve.id == *id) else { continue; };
        if state.left_target.is_none() {
            state.left_target = Some(DerivationTarget::from_curve(curve));
        } else if state.right_id.is_none() && state.left_curve_id(curves) != Some(curve.id) {
            state.right_id = Some(curve.id);
        }
    }
    state.selected_ids = selection.selected().iter().copied().collect();
    state.curve_table_selection = selection;
}

fn workspace_curve_menu(
    ui: &mut egui::Ui, curve: u64, ids: &[u64], selected: bool, snapshot: &Snapshot, runtime: &Runtime,
) {
    for (label, slot) in [("投送上图", PlotSlot::Upper), ("投送下图", PlotSlot::Lower), ("投送图窗 3", PlotSlot::Third)] {
        if ui.add_enabled(!snapshot.busy, egui::Button::new(label)).clicked() {
            runtime.request(Request::Workspace(WorkspaceRequest::Plot { ids: ids.to_vec(), slot }));
            ui.close_menu();
        }
    }
    let can_clear = PlotSlot::ALL.into_iter().any(|slot| !snapshot.plot_curves(slot).is_empty());
    if ui.add_enabled(!snapshot.busy && can_clear, egui::Button::new("清除投送")).clicked() {
        for slot in PlotSlot::ALL {
            runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot }));
        }
        ui.close_menu();
    }
    ui.add_enabled_ui(!snapshot.busy, |ui| {
        ui.menu_button("导出单条", |ui| {
            for (label, extension, name, filter) in [
                ("CSV", "csv", "curve.csv", CURVE_FILTERS[0]),
                ("Excel", "xlsx", "curve.xlsx", CURVE_FILTERS[1]),
            ] {
                if ui.button(label).clicked() {
                    if let Some(path) = dialogs::save_file("导出单条曲线", name, extension, &[filter]) {
                        runtime.request(Request::Workspace(WorkspaceRequest::ExportCurve { id: curve, path }));
                    }
                    ui.close_menu();
                }
            }
            if selected && ui.button("导出选中曲线").clicked() {
                if let Some(directory) = dialogs::pick_folder("选择曲线导出目录") {
                    runtime.request(Request::Workspace(WorkspaceRequest::ExportCurves {
                        ids: ids.to_vec(), directory,
                    }));
                }
                ui.close_menu();
            }
        });
    });
}

fn render_batch_status(ui: &mut egui::Ui, report: Option<&BatchReport>) {
    let status_size = ui.fonts(|fonts|
        fonts.layout_no_wrap("计算中".into(), egui::TextStyle::Small.resolve(ui.style()), ui.visuals().text_color())
            .size());
    let side = ((ui.available_width() - status_size.x - ui.spacing().item_spacing.x * 2. - 12.) / 2.).max(1.);
    let widths = [side, status_size.x, side];
    let row = |ui: &mut egui::Ui, cells: [&str; 3]| {
        ui.horizontal(|ui| {
            for (text, width) in cells.into_iter().zip(widths) {
                ui.allocate_ui(egui::vec2(width, status_size.y), |ui| {
                    ui.label(single_line(ui, text, width, egui::TextStyle::Small)).on_hover_text(text);
                });
            }
        });
    };
    row(ui, ["目标", "状态", "说明"]);
    ui.separator();
    if let Some(report) = report {
        egui::ScrollArea::vertical().id_source("ws_batch_status_rows").max_height(100.).show(ui, |ui| {
            for item in &report.rows {
                row(ui, [&item.label, item.status.label(), item.status.detail()]);
            }
        });
    }
}

#[derive(Default)]
pub(crate) struct BatchProgress {
    started: Option<Instant>,
}

impl BatchProgress {
    pub(crate) fn visible_report<'a>(
        &mut self, report: Option<&'a BatchReport>, now: Instant,
    ) -> Option<&'a BatchReport> {
        let Some(report) = report.filter(|report| !report.finished && report.rows.len() > 1) else {
            self.started = None;
            return None;
        };
        let started = *self.started.get_or_insert(now);
        (now.saturating_duration_since(started) >= Duration::from_millis(250)).then_some(report)
    }
}

pub(crate) fn batch_progress_dialog(ctx: &egui::Context, report: &BatchReport, p: Palette) -> bool {
    let processed = report.rows.iter().filter(|row| {
        matches!(row.status, BatchStep::Complete | BatchStep::Warning(_) | BatchStep::Failed(_))
    }).count();
    let total = report.rows.len();
    let label = if report.cancel_requested {
        "将在当前目标完成后取消剩余任务".into()
    } else if processed == total {
        "正在汇总换算结果…".into()
    } else if let Some(index) = report.rows.iter().position(|row| row.status == BatchStep::Running) {
        format!("正在计算 {}/{total}", index + 1)
    } else {
        "正在准备批量换算…".into()
    };
    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("batch_derivation_progress"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (backdrop, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
            ui.painter().rect_filled(backdrop, 0., theme::DIALOG_BACKDROP);
            let width = (screen.width() - 24.).clamp(0., 360.);
            let rect = egui::Rect::from_center_size(screen.center(), egui::vec2(width, 120.));
            ui.allocate_ui_at_rect(rect, |ui| {
                theme::dialog_frame(ui.style()).inner_margin(egui::Margin::same(14.)).show(ui, |ui| {
                    ui.set_width((width - 28.).max(0.));
                    ui.label(egui::RichText::new("正在批量换算…").color(p.text).strong());
                    ui.label(label);
                    ui.add(egui::ProgressBar::new(processed as f32 / total as f32)
                        .text(format!("{processed}/{total}")));
                    let cancel = ui.add_enabled(report.can_cancel(), egui::Button::new("取消"));
                    cancel.clicked() || (report.can_cancel() && ui.input_mut(|input|
                        input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)))
                }).inner
            }).inner
        }).inner
}

pub(crate) fn curve_combo(ui: &egui::Ui, id: &'static str, label: &str, width: f32) -> egui::ComboBox {
    let spacing = ui.spacing();
    let text_width = width - spacing.button_padding.x * 2. - spacing.icon_spacing - spacing.icon_width;
    egui::ComboBox::from_id_source(id)
        .width(width)
        .selected_text(single_line(ui, label, text_width, egui::TextStyle::Button))
}

fn render_dataset_curve_picker(ui: &mut egui::Ui, state: &mut WorkspaceViewState, snapshot: &Snapshot, runtime: &Runtime) {
    if snapshot.datasets.is_empty() { return; }
    if state.add_dataset.is_some_and(|id| !snapshot.datasets.iter().any(|entry| entry.id == id)) {
        state.add_dataset = None;
    }
    let label = |id: u64| snapshot.datasets.iter().find(|entry| entry.id == id)
        .map(|entry| format!("#{} {}", entry.id, entry.dataset.title));
    ui.add_enabled_ui(!snapshot.busy, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(ui.spacing().interact_size.y.max(
                ui.text_style_height(&egui::TextStyle::Button) + 2. * ui.spacing().button_padding.y,
            ));
            ui.label("数据源");
            let selected = state.add_dataset.and_then(label).unwrap_or_else(|| "当前数据源".into());
            let width = ui.available_width().min(148.);
            curve_combo(ui, "ws_add_dataset", &selected, width)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut state.add_dataset, None, "当前数据源");
                    for entry in &snapshot.datasets {
                        ui.selectable_value(&mut state.add_dataset, Some(entry.id), format!("#{} {}", entry.id, entry.dataset.title))
                            .on_hover_text(entry.source.display().to_string());
                    }
                }).response.on_hover_text(selected);
        });
        let target = state.add_dataset.or(snapshot.active_dataset);
        let entry = snapshot.datasets.iter().find(|entry| Some(entry.id) == target)
            .unwrap_or(&snapshot.datasets[0]);
        let archives: Vec<_> = snapshot.workspace.curves.iter().filter(|curve| entry.owns_archive_curve(curve)).collect();
        if entry.analysis.is_some() && !archives.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut state.add_use_archive, false, "分析重算");
                ui.selectable_value(&mut state.add_use_archive, true, "存档谱");
            });
        }
        ui.horizontal_wrapped(|ui| {
            let source = if !archives.is_empty() && (entry.analysis.is_none() || state.add_use_archive) {
                let selected = archives.iter().find(|curve| Some(curve.id) == state.add_archive).copied().unwrap_or(archives[0]);
                state.add_archive = Some(selected.id);
                curve_combo(ui, "ws_add_archive", &selected.name, 150.).show_ui(ui, |ui| {
                    for curve in &archives {
                        ui.selectable_value(&mut state.add_archive, Some(curve.id), &curve.name);
                    }
                }).response.on_hover_text(&selected.name);
                state.add_archive.map(|id| DatasetCurveSource::Archived { id })
            } else if let Some(analysis) = entry.analysis.as_ref().filter(|analysis| !analysis.channels.is_empty()) {
                state.add_channel = state.add_channel.min(analysis.channels.len() - 1);
                let ch_name = entry.channel_label(&analysis.channels[state.add_channel].name);
                curve_combo(ui, "ws_add_ch", &ch_name, 78.).show_ui(ui, |ui| {
                    for (index, channel) in analysis.channels.iter().enumerate() {
                        ui.selectable_value(&mut state.add_channel, index, entry.channel_label(&channel.name));
                    }
                }).response.on_hover_text(ch_name);
                let trace_label = crate::plot::ALL_TRACES.iter().find(|(trace, _)| *trace == state.add_trace)
                    .map_or("", |&(_, label)| label);
                curve_combo(ui, "ws_add_tr", trace_label, 74.).show_ui(ui, |ui| {
                    for &(trace, label) in crate::plot::ALL_TRACES.iter().filter(|(trace, _)| *trace != TraceKind::Xy) {
                        ui.selectable_value(&mut state.add_trace, trace, label);
                    }
                }).response.on_hover_text(trace_label);
                Some(DatasetCurveSource::Analyzed { channel: state.add_channel, trace: state.add_trace })
            } else {
                ui.label("该数据源没有可加入的曲线");
                None
            };
            if let Some(source) = source {
                if ui.small_button("加入工作区").clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::AddDatasetCurve { dataset: entry.id, source }));
                }
            }
        });
    });
    ui.separator();
}

fn result_modes() -> [(PsdResult, &'static str); 4] {
    [
        (PsdResult::Psd, "PSD"),
        (PsdResult::Cumulative, "CumPSD"),
        (PsdResult::Foundation, "地基振动"),
        (PsdResult::ApproximateTime, "近似时域"),
    ]
}

pub fn render_workspace_page(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
    mimo: &mut MimoViewState,
    display: MimoDisplay,
    mut render_time_filter: impl FnMut(&mut egui::Ui, &mut WorkspaceViewState),
) {
    if state.target_generation != snapshot.workspace_generation {
        state.target_generation = snapshot.workspace_generation;
        state.left_target = None;
        state.right_id = None;
        state.batch_targets = Default::default();
        state.operation.reset_sources();
        state.manual_transfer_pending = None;
        state.slot_picker = None;
        state.transfer_pending = None;
        state.dataset_transfer = None;
        state.observed_transfer_choices.clear();
        state.implicit_manual_transfer = false;
        state.pending_batch = None;
        state.visible_time = None;
        state.conversion_plot.clear_curves();
    }
    if state.operation.poll_commit(snapshot) {
        let keep = state.hold_results && !mimo.has_workspace_result(snapshot);
        if let Err(error) = state.conversion_plot.before_workspace_power_replot(keep, p.dark) {
            *status_toast = Some(format!("运算结果已保存，{error}"));
        }
        mimo.hide_workspace_result();
    }
    state.sync_derivation(snapshot);
    state.poll_visible_time(p.dark);
    state.poll_curve_edit(snapshot);
    if let Some(PendingTransfer::Preparing { source, selection }) = &state.transfer_pending {
        match selection.try_recv() {
            Ok((revision, id)) => state.transfer_pending = Some(PendingTransfer::Committed { source: *source, revision, id }),
            Err(mpsc::TryRecvError::Disconnected) => state.transfer_pending = None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
    if let Some(PendingTransfer::Committed { source, revision, id }) = state.transfer_pending {
        if snapshot.revision >= revision {
            if snapshot.workspace.curves.iter().any(|curve| curve.id == id && curve.trace == TraceKind::Frf) {
                state.right_id = Some(id);
                state.dataset_transfer = Some((source, id));
            }
            state.transfer_pending = None;
        }
    }
    if let Some(id) = state.manual_transfer_pending {
        if snapshot.workspace.curves.iter().any(|curve| curve.id == id
            && curve.provenance.metadata.contains_key("manual_transfer_points")) {
            state.right_id = Some(id);
            state.manual_transfer_pending = None;
        } else if snapshot.error.is_some() {
            state.manual_transfer_pending = None;
        }
    }
    if let Some(recipe) = &snapshot.restored_derivation_recipe {
        if !state.recipe.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, recipe)) {
            if let Err(error) = state.restore_recipe(recipe, snapshot) {
                *status_toast = Some(error.to_string());
            }
            state.recipe = Some(recipe.clone());
        }
    } else {
        state.recipe = None;
    }
    let curves = &snapshot.workspace.curves;
    let sources = snapshot.workspace_input_choices(state.derive_trace);
    let available: Vec<_> = curves.iter().map(|curve| DerivationTarget::Curve(curve.id))
        .chain(sources.iter().map(|choice| DerivationTarget::Dataset {
            dataset: choice.source.dataset, channel: choice.source.channel,
        }))
        .chain(vc::LEVELS.map(DerivationTarget::Vc)).collect();
    state.batch_targets.retain(&available);
    let had_target = state.left_target.is_some();
    if state.left_target.is_some_and(|target| !available.contains(&target)) {
        state.left_target = None;
    }
    if state.left_target.is_none() {
        let has_phase = curves.iter().any(|curve| Some(curve.id) == state.right_id && curve.has_transfer_phase());
        if let Some(first) = state.batch_targets.selected().first().copied() {
            state.left_target = Some(first);
        } else if !had_target && !sources.is_empty() && state.derive_trace == TraceKind::Psd {
            state.select_derivation_target(DerivationTarget::Vc(vc::Level::A));
        } else if let Some((target, _)) = state.derivation_rows(curves, &sources, has_phase).first() {
            state.select_derivation_target(*target);
        }
    }
    let curve_label = |id: Option<u64>| -> String {
        id.and_then(|id| curves.iter().find(|c| c.id == id))
            .map_or("(未选择)".into(), |c| format!("#{} {}", c.id, c.name))
    };
    let transfer_sources = snapshot.workspace_transfer_choices();
    let archived: BTreeSet<_> = transfer_sources.iter().filter_map(|(source, _)| {
        match source { DerivationSource::StoredTransfer { id, .. } => Some(*id), _ => None }
    }).collect();
    let source_labels: BTreeSet<_> = transfer_sources.iter().map(|(_, label)| label.as_str()).collect();
    let mut transfer_options: Vec<_> = transfer_sources.iter()
        .map(|(source, label)| SlotRow {
            kind: "传递率", label: label.clone(), value: SlotChoice::Dataset(*source),
        })
        .chain(curves.iter().filter(|curve| curve.trace == TraceKind::Frf
            && !archived.contains(&curve.id)
            && !(curve.provenance.metadata.contains_key("workspace_dataset_transfer")
                && (source_labels.contains(curve.name.as_str())
                    || state.dataset_transfer.is_some_and(|(_, id)| id == curve.id)))
            && !curve.provenance.metadata.contains_key("manual_transfer_points"))
        .map(|curve| SlotRow {
            kind: "传递率", label: curve_label(Some(curve.id)), value: SlotChoice::Transfer(curve.id),
        })).collect();
    transfer_options.push(SlotRow {
        kind: "传递率", label: MANUAL_TRANSFER_NAME.into(), value: SlotChoice::ManualTransfer,
    });
    state.sync_transfer_choices(&transfer_options, snapshot, runtime);
    let transfer_label = |state: &WorkspaceViewState| {
        let choice = match &state.transfer_pending {
            Some(PendingTransfer::Preparing { source, .. } | PendingTransfer::Committed { source, .. }) => {
                Some(SlotChoice::Dataset(*source))
            }
            None => state.current_transfer(snapshot),
        };
        choice.and_then(|choice| transfer_options.iter().find(|row| row.value == choice))
            .map_or_else(|| {
                if state.right_id.is_none() && transfer_options.len() == 1 {
                    MANUAL_TRANSFER_NAME.into()
                } else {
                    curve_label(state.right_id)
                }
            }, |row| row.label.clone())
    };
    let target_label = |target: Option<DerivationTarget>| -> String {
        match target {
            Some(DerivationTarget::Vc(level)) => format!("VC参考线 | {}", level.name()),
            Some(DerivationTarget::Curve(id)) => curve_label(Some(id)),
            Some(DerivationTarget::Dataset { dataset, channel }) => sources.iter()
                .find(|choice| choice.source.dataset == dataset && choice.source.channel == channel)
                .map_or_else(|| curve_label(None), |choice| choice.label.clone()),
            None => curve_label(None),
        }
    };

    let render_left_panel = |ui: &mut egui::Ui, state: &mut WorkspaceViewState, mimo: &mut MimoViewState,
                             status: &mut Option<String>| {
        // 1. 数据 (matches py_vi_p1.png)
        theme::group_label_above(ui, "1. 数据", p);
        theme::group_box_frame(p).show(ui, |ui| {
            ui.add_enabled_ui(!snapshot.busy, |ui| {
                ui.columns(2, |cols| {
                    if cols[0].add_sized([cols[0].available_width(), 24.], egui::Button::new(
                        egui::RichText::new("加载文件").color(egui::Color32::WHITE).strong()).fill(p.accent)).clicked()
                    {
                        let mut paths = dialogs::open_files("打开振动/频谱数据文件", dialogs::DATA_FILTERS, true);
                        match paths.len() {
                            0 => {}
                            1 => runtime.request(Request::Load { path: paths.remove(0) }),
                            _ => runtime.request(Request::LoadMany { paths }),
                        }
                    }
                    if cols[1].add_sized([cols[1].available_width(), 24.], egui::Button::new("加载文件夹")).clicked() {
                        if let Some(path) = dialogs::pick_folder("选择数据、连续记录或 DASP 目录") {
                            runtime.request(Request::Load { path });
                        }
                    }
                });
            });
            if ui.add_sized([ui.available_width(), 24.], egui::Button::new("管理数据")).clicked() {
                state.data_manager = Some(Default::default());
            }
        });

        ui.add_space(5.0);

        // 2. 当前选择 (matches py_vi_p1.png)
        theme::group_label_above(ui, "2. 当前选择", p);
        theme::group_box_frame(p).show(ui, |ui| {
            let field_width = (ui.available_width() - 88.).clamp(78., 142.);
            egui::Grid::new("ws_slot_select").spacing([6.0, 4.0]).show(ui, |ui| {
                theme::gray_cell_label(ui, "传递率曲线", p);
                let transfer_curve = curves.iter().find(|c| Some(c.id) == state.right_id && c.trace == TraceKind::Frf);
                let transfer = transfer_label(state);
                if slot_button(ui, &transfer, field_width) {
                    state.slot_picker = Some(SlotPicker::new(transfer_options.clone()));
                }
                ui.end_row();
                theme::gray_cell_label(ui, "待换算数据", p);
                let has_phase = transfer_curve.is_some_and(WorkspaceCurve::has_transfer_phase);
                let rows = state.derivation_rows(curves, &sources, has_phase);
                let target = target_label(state.left_target.filter(|target| rows.iter().any(|row| row.0 == *target)));
                if slot_button(ui, &target, field_width) {
                    let options = rows.into_iter().map(|(target, label)| SlotRow {
                        kind: "待换算", label, value: SlotChoice::Target(target),
                    }).collect();
                    state.slot_picker = Some(SlotPicker::new(options));
                }
                ui.end_row();
            });
            ui.add_space(3.0);
            ui.label("批量待换算目标").on_hover_text("按 Ctrl 或 Shift 选择多个待换算目标");
            let has_phase = curves.iter().find(|curve| Some(curve.id) == state.right_id)
                .is_some_and(WorkspaceCurve::has_transfer_phase);
            let candidates = state.derivation_rows(curves, &sources, has_phase);
            theme::white_list_frame(p).show(ui, |ui| {
                state.render_batch_targets(ui, &candidates);
            });
        });

        ui.add_space(5.0);

        // 3. 工作区曲线 (matches py_vi_p1.png)
        theme::group_label_above(ui, &format!("3. 工作区曲线 ({})", curves.len()), p);
        theme::group_box_frame(p).show(ui, |ui| {
            render_dataset_curve_picker(ui, state, snapshot, runtime);
            theme::white_list_frame(p).show(ui, |ui| {
                render_workspace_curve_table(ui, state, curves, snapshot, runtime, p);
            });
            ui.add_space(4.0);
            let has_sel = !state.selected_ids.is_empty();
            ui.columns(2, |cols| {
                let size = egui::vec2(cols[0].available_width(), 24.);
                if theme::centered_button(&mut cols[0], size, has_sel, egui::Button::new("绘制选中")).clicked() {
                    state.visible_time = None;
                    state.conversion_selection = Some(state.selected_ids.iter().copied().collect());
                    if matches!(state.derive_result, PsdResult::Cumulative | PsdResult::Foundation) {
                        state.derive_result = PsdResult::Psd;
                    }
                    mimo.hide_workspace_result();
                }
                if theme::centered_button(&mut cols[1], size, has_sel && !snapshot.busy, egui::Button::new("删除选中")).clicked() {
                    let ids: Vec<_> = state.selected_ids.iter().copied().collect();
                    state.selected_ids.clear();
                    runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Delete { ids })));
                }
            });
        });

        ui.add_space(5.0);

        // 4. 批量与配方 (matches py_vi_p1.png)
        theme::group_label_above(ui, "4. 批量与配方", p);
        theme::group_box_frame(p).show(ui, |ui| {
            state.render_batch_controls(ui, snapshot, runtime, p, status);
        });
    };

    let render_workflow_card = |ui: &mut egui::Ui, state: &mut WorkspaceViewState, mimo: &mut MimoViewState| {
        theme::group_label_above(ui, "处理流程", p);
        theme::group_box_frame(p).show(ui, |ui| {
            let width = ui.available_width();
            ui.set_width(width);
            let transfer = curves.iter().find(|c| Some(c.id) == state.right_id && c.trace == TraceKind::Frf);
            let has_phase = transfer.is_some_and(WorkspaceCurve::has_transfer_phase);
            let targets = state.derivation_targets(curves, has_phase);
            ui.horizontal_wrapped(|ui| {
                theme::gray_cell_label(ui, "传递率", p);
                let label = transfer_label(state);
                let transfer_width = if width >= 620. { width - 350. }
                    else { (ui.available_width() - 8.).clamp(80., 240.) };
                curve_combo(ui, "wf_transfer_combo", &label, transfer_width)
                    .show_ui(ui, |ui| {
                        let current = state.current_transfer(snapshot);
                        let enabled = !snapshot.busy && state.transfer_pending.is_none() && state.manual_transfer_pending.is_none();
                        for option in &transfer_options {
                            if ui.add_enabled(enabled, egui::SelectableLabel::new(
                                current == Some(option.value), &option.label,
                            )).clicked() {
                                state.choose_transfer(option.value, snapshot, runtime);
                                ui.close_menu();
                            }
                        }
                        ui.separator();
                        if ui.add_enabled(!snapshot.busy, egui::Button::new("三轴耦合…")).clicked() {
                            mimo.open_configuration(state.derive_dir, state.derive_floor);
                            ui.close_menu();
                        }
                    }).response.on_hover_text(label);
                if width < 620. { ui.end_row(); }
                theme::gray_cell_label(ui, "方向", p);
                curve_combo(ui, "wf_dir", match state.derive_dir {
                        DeriveDir::BaseToTop => "地基 -> 顶部",
                        DeriveDir::TopToBase => "顶部 -> 地基",
                    }, 115.)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut state.derive_dir, DeriveDir::BaseToTop, "地基 -> 顶部");
                        ui.selectable_value(&mut state.derive_dir, DeriveDir::TopToBase, "顶部 -> 地基");
                    });
                let batch = state.derivation_draft(curves, state.derive_result);
                let can_derive = batch.is_some() && state.transfer_pending.is_none()
                    && state.manual_transfer_pending.is_none();
                let can_synthesize = frequency_limits(&state.derive_fmin, &state.derive_fmax).is_ok()
                    && state.derive_result == PsdResult::ApproximateTime
                    && state.conversion_plot.has_workspace_psd()
                    && !matches!(state.visible_time, Some(VisibleTime::Pending(_)));
                let can_run = !snapshot.busy && (can_derive || can_synthesize);
                if ui.add_enabled(can_run, egui::Button::new(egui::RichText::new("计算 / 更新结果").color(egui::Color32::WHITE).strong()).fill(p.accent)).clicked() {
                    if can_derive {
                        if let Some(batch) = batch {
                            state.pending_batch = Some(batch);
                        }
                    } else {
                        state.request_visible_time(runtime, p.dark);
                    }
                }
            });
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                theme::gray_cell_label(ui, "待换算数据", p);
                let label = if targets.len() > 1 {
                        format!("批量 {} 条目标", targets.len())
                    } else {
                        target_label(targets.first().copied())
                    };
                let width = (ui.available_width() - 12.).max(80.);
                let rows = state.derivation_rows(curves, &sources, has_phase);
                curve_combo(ui, "wf_target_combo", &label, width)
                    .show_ui(ui, |ui| state.render_derivation_targets(ui, &rows))
                    .response.on_hover_text(label);
            });
            ui.add_space(2.0);
            let dir_txt = match state.derive_dir {
                DeriveDir::BaseToTop => "地基 -> 顶部",
                DeriveDir::TopToBase => "顶部 -> 地基",
            };
            let summary = format!(
                    "传递率：{}  |  {}  |  目标：{}",
                    transfer_label(state),
                    dir_txt,
                    target_label(targets.first().copied()),
                );
            ui.label(single_line(ui, &summary, width, egui::TextStyle::Small))
                .on_hover_text(summary);
            let verification = if !state.freshness_matches(snapshot) {
                let failure = snapshot.derivation_report.as_ref().filter(|report| report.finished)
                    .and_then(|report| report.rows.iter().find_map(|row| match &row.status {
                        BatchStep::Failed(detail) => Some(detail.as_str()),
                        _ => None,
                    }));
                if let Some(failure) = failure {
                    format!("换算失败：{failure}")
                } else if !snapshot.last_derivation_ids.is_empty() {
                    "结果待更新：当前参数已变化，旧结果不可导出".into()
                } else {
                    verification_summary(snapshot)
                }
            } else {
                verification_summary(snapshot)
            };
            ui.label(single_line(ui, &verification, width, egui::TextStyle::Small))
                .on_hover_text(verification);
        });
    };

    let render_center_plots = |ui: &mut egui::Ui, state: &mut WorkspaceViewState, mimo: &mut MimoViewState,
                               height: f32, status_toast: &mut Option<String>| {
        let compact = ui.available_width() < 160.0;
        let compact_toolbar = |ui: &mut egui::Ui| {
            if compact {
                let spacing = ui.spacing_mut();
                spacing.item_spacing = egui::vec2(2.0, 2.0);
                spacing.button_padding = egui::vec2(1.0, 2.0);
                spacing.interact_size = egui::vec2(0.0, 18.0);
            }
        };
        let start = ui.next_widget_position().y;
        let row_gap = ui.spacing().item_spacing.y;
        let compact_mode_height = ui.text_style_height(&egui::TextStyle::Button)
            .max(ui.spacing().icon_width).ceil() + 4.0;
        let between_plots = if compact {
            compact_mode_height + row_gap
        } else {
            6.0
        };
        let first_bottom = start + (height - between_plots - row_gap) * 0.5;
        let bottom = start + height;
        let transfer_ids = state.right_id.as_slice();
        let has_curves = |ids: &[u64]| ids.iter().any(|id| curves.iter().any(|curve| curve.id == *id));
        state.transfer_plot.install_workspace_preview(&snapshot.workspace, transfer_ids, TraceKind::Frf);
        let fresh = state.freshness_matches(snapshot);
        let transfer_action = ui.horizontal_wrapped(|ui| {
            compact_toolbar(ui);
            ui.label(egui::RichText::new("传递率曲线").strong().color(p.text));
            workspace_plot_buttons(ui, has_curves(transfer_ids), state.transfer_plot.workspace_can_interpolate(), true, compact)
        }).inner;
        if let Some(action) = transfer_action {
            state.transfer_plot.apply_workspace_plot_action(action, p.dark, status_toast);
        }
        let height = (first_bottom - ui.next_widget_position().y).max(66.0);
        state.transfer_plot.render_workspace_plot(ui, p, height, status_toast, true);
        if state.right_tab == WsRightTab::DbEditor && state.right_id == state.edit_curve_id {
            if let Some(transform) = state.transfer_plot.workspace_transform() {
                render_editor_points(ui, transform, false, &state.original_editor_curve.x, &mut state.draft,
                    !snapshot.busy && state.pending_edit.is_none(), p);
            }
        }

        if !compact {
            ui.add_space(6.0);
        }

        if mimo.show_workspace_result(ui, snapshot, runtime, p, display, bottom, state.transfer_pending.is_none()) {
            return;
        }
        let selected = state.conversion_selection.as_deref().unwrap_or(&snapshot.last_derivation_ids);
        let mode = state.derive_result;
        let options = WorkspaceDisplayOptions::with_display(mode, state.show_source_inputs, display);
        let direct = selected.iter().all(|id| curves.iter().find(|curve| curve.id == *id)
            .is_some_and(|curve| curve.trace == mode.trace()
                && !(mode == PsdResult::Psd && curve.result_psd_control_points().is_some())
                && !(mode == PsdResult::ApproximateTime
                    && (curve.provenance.metadata.contains_key("derivation") || snapshot.derivation_psd.contains_key(id))
                    && curve.provenance.metadata.get("synthetic").and_then(serde_json::Value::as_bool) == Some(true))));
        let needs_preview = !selected.is_empty() && (!direct || options.show_sources || options.display.is_some());
        let projected = snapshot.workspace_result_plot.as_deref().filter(|plot| plot.matches(&snapshot.workspace, selected, options));
        let shown = match &state.visible_time {
            Some(VisibleTime::Display(plot)) => Some(plot),
            _ => projected.filter(|_| needs_preview),
        };
        let (document, preview_ids, source_ids, time_psd) = if let Some(plot) = shown {
            (&plot.document, plot.visible.as_slice(), plot.sources.as_slice(), Some(&plot.time_psd))
        } else if direct && options.display.is_none() {
            (&snapshot.workspace, selected, &[][..], None)
        } else {
            (&snapshot.workspace, &[][..], &[][..], None)
        };
        let frozen = matches!(state.visible_time, Some(VisibleTime::Pending(_) | VisibleTime::Unchanged));
        if !frozen {
            state.conversion_plot.install_workspace_preview(document, preview_ids, mode.trace());
            state.conversion_plot.set_workspace_overlays(source_ids, display, time_psd);
        }
        let plot_has_data = if frozen { state.conversion_plot.has_workspace_psd() } else { !preview_ids.is_empty() };
        let editing_visible = state.edit_curve_id.is_some_and(|id| preview_ids.contains(&id));
        let can_change_mode = !snapshot.busy && !matches!(state.visible_time, Some(VisibleTime::Pending(_)));
        let res_label = result_modes().into_iter().find(|(candidate, _)| *candidate == mode).unwrap().1;
        let render_mode = |ui: &mut egui::Ui, state: &mut WorkspaceViewState| {
            ui.add_enabled_ui(can_change_mode, |ui| {
                curve_combo(ui, "ws_result_plot_mode", res_label, if compact { 78.0 } else { 94.0 })
                    .show_ui(ui, |ui| {
                        for (candidate, name) in result_modes() {
                            if ui.selectable_label(mode == candidate, name).clicked() {
                                state.change_conversion_mode(candidate, snapshot, runtime, p.dark);
                            }
                        }
                    });
            });
        };
        let conversion_action = ui.horizontal_wrapped(|ui| {
            compact_toolbar(ui);
            ui.label(egui::RichText::new("换算图窗").strong().color(p.text));
            if !compact {
                render_mode(ui, state);
            }
            workspace_plot_buttons(ui, plot_has_data && mode == state.derive_result,
                state.conversion_plot.workspace_can_interpolate(), fresh || state.conversion_selection.is_some(), compact)
        }).inner;
        if compact {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), compact_mode_height),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    compact_toolbar(ui);
                    ui.set_min_height(compact_mode_height);
                    render_mode(ui, state);
                },
            );
        }
        if let Some(action) = conversion_action {
            state.conversion_plot.apply_workspace_plot_action(action, p.dark, status_toast);
        }
        let height = (bottom - ui.next_widget_position().y).max(66.0);
        state.conversion_plot.render_workspace_plot(ui, p, height, status_toast, true);
        if mode == PsdResult::Psd && state.visible_time.is_none() && state.right_tab == WsRightTab::DbEditor
            && editing_visible
        {
            if let Some(transform) = state.conversion_plot.workspace_transform() {
                render_editor_points(ui, transform, true, &state.original_editor_curve.x, &mut state.draft,
                    !snapshot.busy && state.pending_edit.is_none(), p);
            }
        }
        if needs_preview && state.visible_time.is_none() && mode == state.derive_result {
            if let Some(plot) = projected {
                if let Some(issue) = &plot.issue {
                    ui.add(egui::Label::new(issue).truncate(true)).on_hover_text(issue);
                } else if plot.visible.is_empty() {
                    ui.label("所选曲线没有此模式的数据");
                }
            } else {
                let ids = state.conversion_selection.as_deref().unwrap_or(&snapshot.last_derivation_ids).to_vec();
                state.request_conversion_preview(snapshot, runtime, &ids, options);
            }
        }
    };

    let mut render_right_accordion = |ui: &mut egui::Ui, state: &mut WorkspaceViewState,
                                      mimo: &mut MimoViewState, status_toast: &mut Option<String>| {
        let panel_height = (ui.available_height() - 151.).clamp(96., 380.);
        for (tab, label) in [
            (WsRightTab::Parameters, "参数"),
            (WsRightTab::DbEditor, "曲线编辑"),
            (WsRightTab::Operations, "工作区运算"),
            (WsRightTab::TimeFilter, "时域与滤波"),
        ] {
            let active = state.right_tab == tab;
            let bar = egui::Button::new(
                egui::RichText::new(label)
                    .strong()
                    .color(if active { p.accent } else { p.text }),
            )
            .fill(if active { p.card_bg } else { p.cell_bg })
            .stroke(egui::Stroke::new(1.0, p.border));
            let response = ui.add_sized([ui.available_width(), 24.], bar);
            if tab == WsRightTab::Parameters {
                response.context_menu(|ui| render_recipe_parameters(ui, state, snapshot));
            }
            if response.clicked() {
                state.right_tab = tab;
            }
            if active {
                theme::group_box_frame(p).show(ui, |ui| {
                    egui::ScrollArea::vertical().id_source(("ws_acc_scroll", label)).max_height(panel_height)
                        .auto_shrink([false, true]).show(ui, |ui| {
                        match tab {
                            WsRightTab::Parameters => render_ws_parameters(ui, state, p),
                            WsRightTab::DbEditor => render_ws_db_editor(ui, state, snapshot, runtime, status_toast),
                            WsRightTab::Operations => {
                                let plot = (state.derive_result == PsdResult::Psd && !mimo.has_workspace_result(snapshot))
                                    .then_some(&mut state.conversion_plot);
                                state.operation.render(ui, snapshot, runtime, p, plot, display, status_toast);
                            }
                            WsRightTab::TimeFilter => {
                                render_time_filter(ui, state);
                                ui.horizontal_wrapped(|ui| {
                                    let hold = if state.hold_results { "保持:开" } else { "保持:关" };
                                    if ui.selectable_label(state.hold_results, hold).clicked() {
                                        state.hold_results = !state.hold_results;
                                    }
                                    if ui.button("清空图像").clicked() {
                                        if state.visible_time.is_some() {
                                            state.visible_time = Some(VisibleTime::Unchanged);
                                        }
                                        state.transfer_plot.clear_curves();
                                        state.conversion_plot.clear_curves();
                                        mimo.hide_workspace_result();
                                    }
                                });
                            }
                        }
                    });
                });
            }
            ui.add_space(3.0);
        }
    };

    let total_w = ui.available_width();
    if total_w >= 680.0 {
        let gap = ui.spacing().item_spacing.x;
        let left_w = 326.0;
        let right_area_w = total_w - left_w - gap;
        let col_h = ui.available_height();
        ui.horizontal_top(|ui| {
            // Left column: 1.数据 / 2.当前选择 / 3.工作区曲线 / 4.批量与配方
            ui.allocate_ui_with_layout(egui::vec2(left_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                egui::ScrollArea::vertical().id_source("ws_left_scroll").show(ui, |ui| {
                    render_left_panel(ui, state, mimo, status_toast);
                });
            });
            // Right area: full-width top 处理流程 card + bottom (2 stacked plots | QToolBox accordion)
            ui.allocate_ui_with_layout(egui::vec2(right_area_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                render_workflow_card(ui, state, mimo);
                ui.add_space(6.0);
                let rem_h = ui.available_height().max(230.0);
                // Keep the Qt tool panes readable at 960 px and leave space for the narrow plots.
                let max_toolbox_w = (right_area_w - gap - 100.0).min(370.0);
                let min_toolbox_w = 200.0_f32.min(max_toolbox_w);
                let toolbox_w = state.toolbox_width.unwrap_or(300.0)
                    .clamp(min_toolbox_w, max_toolbox_w);
                let plots_w = right_area_w - toolbox_w - gap;
                let divider = egui::Rect::from_min_size(
                    ui.next_widget_position() + egui::vec2(plots_w, 0.),
                    egui::vec2(gap, rem_h),
                );
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.;
                    ui.allocate_ui_with_layout(egui::vec2(plots_w, rem_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        egui::ScrollArea::vertical().id_source("ws_center_plots_scroll").show(ui, |ui| {
                            render_center_plots(ui, state, mimo, rem_h, status_toast);
                        });
                    });
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(egui::vec2(toolbox_w, rem_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        render_right_accordion(ui, state, mimo, status_toast);
                    });
                });
                let drag = ui.interact(divider, egui::Id::new("workspace_plot_splitter"), egui::Sense::drag())
                    .on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal);
                let delta = crate::trace_view::splitter_delta(ui, &drag).x;
                if delta != 0. {
                    state.toolbox_width = Some((toolbox_w - delta).clamp(min_toolbox_w, max_toolbox_w));
                }
                ui.painter().vline(divider.center().x, divider.y_range(),
                    egui::Stroke::new(1., if drag.hovered() || drag.dragged() { p.accent } else { p.border }));
            });
        });
    } else {
        render_workflow_card(ui, state, mimo);
        ui.add_space(6.0);
        render_center_plots(ui, state, mimo, 420.0, status_toast);
        ui.add_space(6.0);
        render_right_accordion(ui, state, mimo, status_toast);
        ui.add_space(6.0);
        render_left_panel(ui, state, mimo, status_toast);
    }
    state.submit_pending_batch(runtime);
    state.render_export(ui.ctx(), snapshot, runtime, status_toast);
    state.render_load_details(ui.ctx());
    if state.data_manager.as_mut().is_some_and(|dialog| !dialog.show(ui.ctx(), snapshot, runtime)) {
        state.data_manager = None;
    }
    if let Some(picker) = &mut state.slot_picker {
        let selected = match picker.show(ui.ctx()) {
            SlotOutcome::Pending => return,
            SlotOutcome::Cancelled => None,
            SlotOutcome::Selected(choice) => Some(choice),
        };
        state.slot_picker = None;
        match selected {
            Some(SlotChoice::Target(target)) if state.left_target != Some(target) && available.contains(&target) => {
                state.select_derivation_target(target);
            }
            Some(choice) if !snapshot.busy && state.transfer_pending.is_none()
                && state.manual_transfer_pending.is_none() && transfer_options.iter().any(|row| row.value == choice) => {
                state.choose_transfer(choice, snapshot, runtime);
            }
            _ => {}
        }
    }
}

fn slot_button(ui: &mut egui::Ui, value: &str, width: f32) -> bool {
    let label = single_line(ui, value, (width - 48.).max(32.), egui::TextStyle::Body);
    ui.label(label).on_hover_text(value);
    ui.button("选择").clicked()
}

fn render_ws_parameters(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    p: Palette,
) {
    let frequency_error = frequency_limits(&state.derive_fmin, &state.derive_fmax).err();
    let row_height = ui.spacing().interact_size.y;
    let label_width = 76.;
    let field_width = (ui.available_width() - label_width - 6.).max(70.);
    let scalar = |ui: &mut egui::Ui, label, value: &mut f64, scalar: Scalar, step| {
        ui.add_sized([label_width, row_height], egui::Label::new(label));
        let decimals = scalar.decimals();
        ui.add_sized([field_width, row_height], egui::DragValue::from_get_set(|edited| {
            if let Some(edited) = edited {
                *value = scalar.committed(edited);
            }
            *value
        }).speed(step).fixed_decimals(decimals).custom_formatter(move |value, _| {
            if scalar.committed(value) == value {
                format!("{value:.decimals$}")
            } else {
                value.to_string()
            }
        }).custom_parser(|text| optional_number(text).ok().flatten()));
    };
    egui::Grid::new("ws_parameter_values").spacing([6.0, 5.0]).show(ui, |ui| {
        scalar(ui, "传递率系数", &mut state.derive_transfer_factor, Scalar::Factor, 0.1);
        ui.end_row();
        scalar(ui, "数据系数", &mut state.derive_input_factor, Scalar::Factor, 0.1);
        ui.end_row();
        for (label, value, upper) in [
            ("频率下限", &mut state.derive_fmin, false),
            ("频率上限", &mut state.derive_fmax, true),
        ] {
            ui.add_sized([label_width, row_height], egui::Label::new(label));
            let edit = egui::TextEdit::singleline(value).hint_text("auto").desired_width((field_width - 8.).max(1.));
            if let Some(error) = frequency_error.filter(|error| error.is_upper() == upper) {
                ui.add_sized([field_width, row_height], edit.text_color(p.danger)).on_hover_text(error.message());
            } else {
                ui.add_sized([field_width, row_height], edit);
            }
            ui.end_row();
        }
        scalar(ui, "反推下限", &mut state.derive_floor, Scalar::ReverseFloor, 1e-6);
        ui.end_row();
    });
    if let Some(error) = frequency_error {
        ui.colored_label(p.danger, error.message());
    }
    ui.label("VC参考线");
    ui.columns(3, |columns| {
        for (column, ui) in columns.iter_mut().enumerate() {
            for index in [column, column + 3] {
                ui.checkbox(&mut state.conversion_plot.show_vc[index], vc::LEVELS[index].name());
            }
        }
    });
    ui.checkbox(&mut state.show_source_inputs, "绘制待换算数据");
    ui.checkbox(&mut state.coherence_enabled, "相干修正")
        .on_hover_text("使用传递率对应的相干性修正 PSD：正向除以相干性，反向相乘；低相干频点按反推下限保护。");
    ui.checkbox(&mut state.allow_dimensionless, "单位未知时按无量纲继续")
        .on_hover_text("仅在确认单位处理由外部流程完成时使用；该覆盖会写入配方和导出元数据。");
}

fn render_recipe_parameters(ui: &mut egui::Ui, state: &mut WorkspaceViewState, snapshot: &Snapshot) {
    ui.label("原生配方选项");
    ui.add(egui::TextEdit::singleline(&mut state.op_name).hint_text("结果名称").desired_width(150.0));
    ui.add(egui::TextEdit::singleline(&mut state.op_unit).hint_text("结果单位").desired_width(150.0));
    ui.horizontal(|ui| {
        ui.radio_value(&mut state.derive_trace, TraceKind::Psd, "PSD");
        ui.radio_value(&mut state.derive_trace, TraceKind::Time, "有相位的时程");
    });
    let curves = &snapshot.workspace.curves;
    let coherence_label = |id| curves.iter().find(|c| Some(c.id) == id)
        .map_or("不使用", |curve| curve.name.as_str());
    egui::ComboBox::from_id_source("ws_coh")
        .selected_text(state.coh_id.map_or("自动匹配相干性", |id| coherence_label(Some(id))))
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut state.coh_id, None, "自动匹配相干性");
            for curve in curves.iter().filter(|c| c.trace == TraceKind::Coherence) {
                ui.selectable_value(&mut state.coh_id, Some(curve.id), &curve.name);
            }
        });
    if state.recipe_options.is_some() && ui.button("清除配方专用设置").clicked() {
        state.recipe_options = None;
        ui.close_menu();
    }
}

fn manual_transfer(snapshot: &Snapshot) -> Option<&WorkspaceCurve> {
    snapshot.workspace.curves.iter().find(|curve| {
        curve.trace == TraceKind::Frf && curve.provenance.metadata.contains_key("manual_transfer_points")
    })
}

fn select_manual_transfer(state: &mut WorkspaceViewState, snapshot: &Snapshot, runtime: &Runtime) {
    if let Some(curve) = manual_transfer(snapshot) {
        state.right_id = Some(curve.id);
    } else {
        runtime.request(Request::Workspace(WorkspaceRequest::Execute(manual_transfer_command())));
        state.manual_transfer_pending = Some(snapshot.workspace.next_id.max(1));
    }
}

fn point_pairs(points: RealCurve) -> Vec<[f64; 2]> {
    points.x.into_iter().zip(points.y).map(|(x, y)| [x, y]).collect()
}

fn point_curve(points: &[[f64; 2]]) -> RealCurve {
    let (x, y) = points.iter().map(|&[x, y]| (x, y)).unzip();
    RealCurve { x, y }
}

fn is_power(trace: TraceKind) -> bool {
    matches!(trace, TraceKind::Psd | TraceKind::Autospectrum)
}

fn db_values(data: &CurveData) -> RealCurve {
    let (x, y) = match data {
        CurveData::Real { x, y } => (x, y.iter().map(|v| v.unwrap_or(f64::NAN)).collect()),
        CurveData::Complex { x, y } => (x, y.iter().map(|v| v.map_or(f64::NAN, |v| v.norm())).collect()),
    };
    RealCurve { x: x.clone(), y }
}

fn same_point_source(left: &RealCurve, right: &RealCurve) -> bool {
    left.x == right.x && left.y.len() == right.y.len()
        && left.y.iter().zip(&right.y).all(|(a, b)| a == b || (a.is_nan() && b.is_nan()))
}

const POINT_SPACING: f64 = 1e-9;

fn insert_point(points: &mut Vec<[f64; 2]>, point: PlotPoint) -> Option<usize> {
    let frequency = 10.0_f64.powf(point.x);
    let index = points.partition_point(|&[freq, _]| freq < frequency);
    if !frequency.is_finite() || !point.y.is_finite() || points.len() >= vna_formats::curve_points::MAX_POINTS
        || index == 0 || index == points.len()
        || point.x - points[index - 1][0].log10() <= POINT_SPACING
        || points[index][0].log10() - point.x <= POINT_SPACING {
        return None;
    }
    points.insert(index, [frequency, point.y]);
    Some(index)
}

fn move_point(points: &mut [[f64; 2]], index: usize, position: PlotPoint) {
    if !position.x.is_finite() || !position.y.is_finite() { return; }
    if index > 0 && index + 1 < points.len() {
        let lower = points[index - 1][0].log10() + POINT_SPACING;
        let upper = points[index + 1][0].log10() - POINT_SPACING;
        if lower < upper {
            points[index][0] = 10.0_f64.powf(position.x.clamp(lower, upper));
        }
    }
    points[index][1] = position.y;
}

fn render_ws_db_editor(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    status_toast: &mut Option<String>,
) {
    state.poll_curve_edit(snapshot);
    let curve = |id| snapshot.workspace.curves.iter().find(|curve| curve.id == id);
    let transfer = state.right_id.and_then(curve).filter(|curve| curve.trace == TraceKind::Frf);
    let targets = state.conversion_selection.as_deref().unwrap_or(&snapshot.last_derivation_ids);
    let is_psd = |curve: &&WorkspaceCurve| state.derive_result == PsdResult::Psd && curve.trace == TraceKind::Psd;
    let psd = state.conversion_plot.active_workspace_curve(targets).and_then(curve).filter(is_psd);
    let mut current = state.edit_curve_id.and_then(curve).filter(|active| {
        Some(active.id) == transfer.map(|curve| curve.id)
            || (targets.contains(&active.id) && is_psd(active))
    });
    let can_edit = !snapshot.busy && state.pending_edit.is_none();
    ui.horizontal_wrapped(|ui| {
        for (label, target) in [("编辑当前传递率", transfer), ("编辑当前PSD", psd)] {
            if ui.add_enabled(target.is_some() && can_edit, egui::Button::new(label)).clicked() {
                current = target;
                if state.cleared_editor == current.map(|curve| curve.id) {
                    state.cleared_editor = None;
                    state.edit_curve_id = None;
                }
            }
        }
    });
    let step = ui.horizontal(|ui| {
        let mut clicked_step = None;
        for (step, label) in [(HistoryStep::Undo, "撤销"), (HistoryStep::Redo, "重做")] {
            let available = can_edit && state.edit_history.next(step).is_some_and(|entry| {
                curve(entry.curve).is_some_and(|target| {
                    let expected = match step { HistoryStep::Undo => &entry.after, HistoryStep::Redo => &entry.before };
                    active_profile(target) == *expected
                })
            });
            if ui.add_enabled(available, egui::Button::new(label)).clicked() {
                clicked_step = Some(step);
            }
        }
        clicked_step
    }).inner;
    if let Some(step) = step {
        if let Err(error) = state.submit_curve_edit(runtime, snapshot, CurveEdit::Restore(step)) {
            *status_toast = Some(error.to_string());
        }
        return;
    }
    let Some(current) = current else {
        return;
    };
    if let Err(error) = state.sync_control_points(current, &snapshot.workspace) {
        ui.label(error.to_string());
        return;
    }
    let draft = &mut state.draft;
    ui.label(if is_power(current.trace) { "PSD修正点" } else { "传递率点" });
    let reset_requested = ui.add_enabled_ui(can_edit, |ui| {
        render_control_point_table(ui, current.id, draft);
        render_control_point_actions(ui, current, draft, status_toast)
    }).inner;

    if !can_edit {
        return;
    }
    if !ui.input(|input| input.pointer.primary_down()) {
        draft.finish_gesture();
    }
    let change = if reset_requested {
        Some(ProfileChange {
            curve: current.id, before: active_profile(current), after: None, show_sample_after_undo: false,
        })
    } else if draft.gesture_start.is_none() {
        draft.before.take().filter(|before| before != &draft.points).map(|before| ProfileChange {
            curve: current.id,
            before: active_profile(current),
            after: Some(draft.points.clone()),
            show_sample_after_undo: !before.is_empty(),
        })
    } else { None };
    if let Some(change) = change {
        if let Err(error) = state.submit_curve_edit(runtime, snapshot, CurveEdit::Change(change)) {
            *status_toast = Some(error.to_string());
        }
    }
}

fn render_control_point_actions(
    ui: &mut egui::Ui, current: &WorkspaceCurve, draft: &mut CurveDraft, status_toast: &mut Option<String>,
) -> bool {
    let reset_requested = ui.horizontal_wrapped(|ui| {
        if ui.small_button("复制").clicked() {
            match vna_formats::curve_points::text(&point_curve(&draft.points)) {
                Ok(text) => {
                    ui.output_mut(|output| output.copied_text = text);
                    *status_toast = Some(format!("已复制 {} 个控制点", draft.points.len()));
                }
                Err(error) => *status_toast = Some(error.to_string()),
            }
        }
        if ui.small_button("粘贴").clicked() {
            let points = clipboard_win::get_clipboard_string().map_err(|error| {
                vna_core::Error::Invalid(format!("读取剪贴板失败：{error}"))
            }).and_then(|text| vna_formats::curve_points::parse(&text));
            match points {
                Ok(points) => draft.replace(point_pairs(points)),
                Err(error) => *status_toast = Some(error.to_string()),
            }
        }
        if ui.button("导入点表").clicked() {
            if let Some(path) = dialogs::open_file("导入控制点", &[("控制点表格", "*.csv;*.txt")]) {
                match vna_formats::curve_points::load(&path) {
                    Ok(points) => draft.replace(point_pairs(points)),
                    Err(error) => *status_toast = Some(error.to_string()),
                }
            }
        }
        if ui.button("导出点表").clicked() {
            if let Some(path) = dialogs::save_file("导出控制点 CSV", "control_points.csv", "csv", &[("CSV", "*.csv")]) {
                *status_toast = Some(match vna_formats::curve_points::save(&path, &point_curve(&draft.points)) {
                    Ok(()) => format!("已导出 {}", path.display()), Err(error) => error.to_string(),
                });
            }
        }
        let reset = if is_power(current.trace) { "清除PSD编辑" } else { "清除传递率编辑" };
        ui.add_enabled(current.can_reset_db_profile(), egui::Button::new(reset)).clicked()
    }).inner;
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(draft.points.len() >= 2, egui::Button::new("加点")).clicked() {
            let left = draft.points.len() - 2;
            let (a, b) = (draft.points[left], draft.points[left + 1]);
            let x = (a[0].log10() + b[0].log10()) * 0.5;
            let y = (a[1] + b[1]) * 0.5;
            let mut points = draft.points.clone();
            if let Some(index) = insert_point(&mut points, PlotPoint::new(x, y)) {
                draft.replace(points);
                draft.selected = Some(index);
            }
        }
        let deletable = draft.selected.filter(|&index| index < draft.points.len() && draft.points.len() > 2);
        let delete = ui.add_enabled(deletable.is_some(), egui::Button::new("删点"));
        if let Some(index) = deletable.filter(|_| delete.clicked()) {
            draft.checkpoint();
            draft.points.remove(index);
            draft.selected = None;
        }
    });
    reset_requested
}

fn active_profile(curve: &WorkspaceCurve) -> Option<ControlPoints> {
    curve.can_reset_db_profile().then(|| curve.db_control_points()).flatten().map(point_pairs)
}

fn render_control_point_table(ui: &mut egui::Ui, curve_id: u64, draft: &mut CurveDraft) {
    egui::ScrollArea::vertical().id_source(("db-point-table", curve_id)).max_height(150.0).show(ui, |ui| {
        egui::Grid::new("db_ctrl_pts_grid").striped(true).spacing([8.0, 4.0]).show(ui, |ui| {
            ui.strong("#");
            ui.strong("Hz");
            ui.strong("dB");
            ui.end_row();
            let total = draft.points.len();
            for i in 0..total {
                let [frequency, db] = draft.points[i];
                let mut new_frequency = frequency;
                if ui.selectable_label(draft.selected == Some(i), format!("{}", i + 1)).clicked() {
                    draft.selected = Some(i);
                }
                if ui.add(egui::DragValue::new(&mut new_frequency).speed(frequency * 0.005)).changed()
                    && new_frequency.is_finite() && new_frequency > 0.
                    && (i == 0 || new_frequency > draft.points[i - 1][0])
                    && (i + 1 == total || new_frequency < draft.points[i + 1][0]) {
                    draft.begin_gesture();
                    draft.points[i][0] = new_frequency;
                }
                let mut new_db = db;
                if ui.add(egui::DragValue::new(&mut new_db).speed(0.25)).changed() && new_db.is_finite() {
                    draft.begin_gesture();
                    draft.points[i][1] = new_db;
                }
                ui.end_row();
            }
        });
    });
}

fn render_editor_points(
    ui: &mut egui::Ui,
    transform: &egui_plot::PlotTransform,
    power: bool,
    frequencies: &[f64],
    draft: &mut CurveDraft,
    enabled: bool,
    p: Palette,
) {
    let clip = transform.frame().intersect(ui.clip_rect());
    if !clip.is_positive() || draft.points.len() < 2 {
        return;
    }
    let scale = if power { 10. } else { 1. };
    let to_screen = |frequency: f64, db: f64| {
        transform.position_from_point(&PlotPoint::new(frequency.log10(), db / scale))
    };
    let painter = ui.painter().with_clip_rect(clip);
    let profile_layer = painter.add(egui::Shape::Noop);
    for index in 0..draft.points.len() {
        let [frequency, db] = draft.points[index];
        let mut center = to_screen(frequency, db);
        let area = clip.intersect(egui::Rect::from_center_size(center, egui::Vec2::splat(14.)));
        if !area.is_positive() { continue; }
        let sense = if enabled { egui::Sense::click_and_drag() } else { egui::Sense::hover() };
        let response = ui.interact(area, ui.id().with(("ws-control-point", power, index)), sense)
            .on_hover_cursor(egui::CursorIcon::Grab);
        if response.clicked() || response.dragged_by(egui::PointerButton::Primary) {
            draft.selected = Some(index);
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            if let Some(pointer) = response.interact_pointer_pos() {
                let point = transform.value_from_position(clip.clamp(pointer));
                draft.begin_gesture();
                move_point(&mut draft.points, index, PlotPoint::new(point.x, point.y * scale));
                let [frequency, db] = draft.points[index];
                center = to_screen(frequency, db);
                ui.ctx().request_repaint();
            }
        }
        let border = if draft.selected == Some(index) { p.accent } else { p.danger };
        painter.circle(center, 4.5, p.control_bg, egui::Stroke::new(1.4, border));
    }
    let mut targets: Vec<_> = frequencies.iter().copied().chain(draft.points.iter().map(|point| point[0]))
        .filter(|frequency| frequency.is_finite() && *frequency > 0.).collect();
    targets.sort_unstable_by(f64::total_cmp);
    targets.dedup();
    if let Ok(profile) = curves::db_profile(&point_curve(&draft.points), &targets) {
        let path: Vec<_> = profile.x.iter().zip(&profile.y)
            .map(|(&frequency, &db)| to_screen(frequency, db)).collect();
        if path.len() >= 2 {
            painter.set(profile_layer, egui::Shape::line(path, egui::Stroke::new(1.5, p.accent)));
        }
    }
}

fn verification_summary(snapshot: &Snapshot) -> String {
    let summaries: Vec<_> = snapshot.last_derivation_ids.iter().take(3).filter_map(|id| {
        let curve = snapshot.workspace.curves.iter().find(|curve| curve.id == *id)?;
        let metrics: Vec<_> = verification::metrics(curve).iter().map(|metric| {
            let label = match metric.kind {
                MetricKind::PsdRms => "PSD RMS",
                MetricKind::TimeRms => "时域 RMS",
                MetricKind::SyntheticTimeRms => "统计近似时域 RMS",
                MetricKind::CumulativeThreeSigma => "累计 3σ",
                MetricKind::ThirdOctavePeak => "1/3倍频程峰值",
            };
            let value = vna_core::units::format_significant(metric.value, 5);
            format!("{label}={value} {}", metric.unit)
        }).collect();
        (!metrics.is_empty()).then(|| format!("{}: {}", curve.name, metrics.join(", ")))
    }).collect();
    if summaries.is_empty() {
        let status = if snapshot.last_derivation_ids.is_empty() { "等待计算" } else { "当前输出无可校核曲线" };
        format!("结果校核：{status}")
    } else {
        format!("结果校核：{}", summaries.join("；"))
    }
}
