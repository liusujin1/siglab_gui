use crate::{
    batch_targets,
    curve_edit_history::{ControlPoints, CurveEditHistory, HistoryStep, ProfileChange},
    dialogs,
    mimo_view::MimoViewState,
    plot::{format_eng, workspace_plot_buttons, PlotPanelState},
    theme::{self, Palette},
};
use egui_plot::PlotPoint;
use std::{collections::BTreeSet, sync::{mpsc, Arc}};
use vna_core::{
    curves::{self, DerivationOptions, Direction as DeriveDir},
    ground::RealCurve,
    traces::TraceKind,
    vc,
    workspace::{
        verification::{self, MetricKind},
        BatchDerivation, Command as WsCommand, CurveData, Provenance, PsdResult, WorkspaceCurve,
    },
};
use vna_ui::{
    mimo_display::MimoDisplay,
    runtime::{BatchReport, DatasetCurveSource, LoadReport, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest},
    workspace_display::Options as WorkspaceDisplayOptions,
    workspace_export::Prepared,
};
use vna_formats::workspace::{CurveReference, DerivationRecipe};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WsRightTab {
    Parameters,
    DbEditor,
    Operations,
    TimeFilter,
}

#[cfg(test)]
mod tests {
    use super::*;
    use vna_ui::runtime::MimoDatasetPsd;

    #[test]
    fn calculation_uses_only_compatible_workspace_targets() {
        let curves = [TraceKind::Time, TraceKind::Coherence, TraceKind::Frf, TraceKind::Psd]
            .into_iter().enumerate().map(|(index, trace)| WorkspaceCurve {
                id: index as u64 + 1, name: index.to_string(), trace, unit: "V".into(),
                data: CurveData::real(RealCurve { x: vec![1., 2.], y: vec![1., 1.] }),
                provenance: Default::default(), nonpositive_clipped: false,
            }).collect::<Vec<_>>();
        let mut state = WorkspaceViewState::default();
        state.batch_targets.replace(vec![1, 2, 3, 4]);
        assert_eq!(state.derivation_targets(&curves, true), [4]);
        state.derive_result = PsdResult::ApproximateTime;
        assert_eq!(state.derivation_targets(&curves, false), [4]);
        assert_eq!(state.derivation_targets(&curves, true), [1, 4]);
        state.derive_trace = TraceKind::Time;
        assert!(state.derivation_targets(&curves, false).is_empty());
        assert_eq!(state.derivation_targets(&curves, true), [1]);
        state.batch_targets.replace(Vec::new());
        state.left_id = Some(2);
        assert!(state.derivation_targets(&curves, true).is_empty());
    }

    #[test]
    fn batch_targets_keep_qt_order_and_do_not_act_on_workspace_selection() {
        let rows = [1, 2, 3, 4, 5];
        let mut state = WorkspaceViewState::default();
        state.selected_ids.insert(5);
        state.select_derivation_target(4);
        state.batch_targets.click(&rows, 0, true, false);
        assert_eq!(state.batch_targets.selected(), [4, 1]);
        state.batch_targets.click(&rows, 2, false, true);
        assert_eq!(state.batch_targets.selected(), [4, 1, 2, 3]);
        state.batch_targets.click(&rows, 1, false, true);
        assert_eq!(state.batch_targets.selected(), [4, 1, 2]);
        state.select_derivation_target(3);
        assert_eq!(state.batch_targets.selected(), [3]);
        assert_eq!(state.left_id, Some(3));
        assert_eq!(state.selected_ids, BTreeSet::from([5]));
    }

    #[test]
    fn batch_buttons_report_partial_success_and_copy_load_details() {
        use std::time::{Duration, Instant};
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
            psd("有效输入", "V^2/Hz"),
            psd("单位不匹配", "N^2/Hz"),
        ])));
        let ready = wait(&|view| view.workspace.curves.len() == 3);
        let context = egui::Context::default();
        theme::install_cjk_fonts(&context);
        theme::apply_theme(&context, false);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(754., 538.));
        let mut state = WorkspaceViewState {
            right_id: Some(1), op_unit: "V^2/Hz".into(), ..Default::default()
        };
        state.batch_targets.replace(vec![2, 3]);
        let mut paint = |snapshot: &Snapshot, events| {
            context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.allocate_ui(egui::vec2(228., 400.), |ui| {
                        state.render_batch_controls(ui, snapshot, &runtime, Palette::of(false), &mut None);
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
        assert_eq!(done.last_derivation_ids, [4]);
        assert!(done.fresh_derivation().is_some());

        let report = Arc::new(LoadReport {
            total: 3, finished: true, refreshing: false, skipped: vec!["待处理.vna".into()],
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
            workspace.left_id = Some(2);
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
                                &mut None, &mut mimo, MimoDisplay { quantity: vna_core::ground::Quantity::Original, highpass: None }, |_| {});
                            ui.min_rect()
                        }).inner;
                    });
                    workspace.render_detached(ctx, palette, &mut None);
                });
                assert!(actual.right() <= screen.right(), "{width} DIP, frame {frame_number}: {actual:?}");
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
            for label in ["图窗", "插值", "导出数据"] {
                assert_eq!(locations(&output, label).len(), 2, "{label} at {width} DIP");
            }
            for label in ["参数", "曲线编辑", "工作区运算", "时域与滤波"] {
                assert_eq!(locations(&output, label).len(), 1, "{label} at {width} DIP");
            }
            assert_eq!(locations(&output, "批量待换算目标").len(), 1);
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
            assert_eq!(locations(&editor, "图窗").len(), 2);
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
            assert!(points(&paint(vec![])).iter().any(|center| center.distance(end) < 1.));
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
                let pos = locations(&paint(vec![]), label)[row];
                let pointer = |pressed| egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                };
                paint(vec![egui::Event::PointerMoved(pos), pointer(true)]);
                paint(vec![pointer(false)]);
                let output = paint(vec![]);
                if label == "图窗" {
                    assert!(output.viewport_output.values().any(|window| window.builder.title.as_deref() == Some(resulting_title)));
                } else {
                    assert!(!locations(&output, resulting_title).is_empty());
                }
            }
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
            trace: TraceKind::Psd, result: PsdResult::Psd, options: Default::default(), coherence_id: None,
        }))));
        let initial = wait(&|view| view.last_derivation_ids.len() == 1);
        let result_id = initial.last_derivation_ids[0];
        let context = egui::Context::default();
        theme::install_cjk_fonts(&context);
        theme::apply_theme(&context, false);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1138., 706.));
        let mut workspace = WorkspaceViewState {
            left_id: Some(2), right_id: Some(1), op_name: "换算结果".into(), op_unit: "V^2/Hz".into(),
            ..Default::default()
        };
        let mut mimo = MimoViewState::default();
        let mut paint = |events| {
            let snapshot = runtime.snapshot();
            context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_workspace_page(ui, &mut workspace, &snapshot, &runtime, Palette::of(false), &mut None, &mut mimo,
                        MimoDisplay { quantity: vna_core::ground::Quantity::Original, highpass: None }, |_| {});
                });
            })
        };
        let positions = |output: &egui::FullOutput, label| {
            output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        paint(vec![]);
        let reference = positions(&paint(vec![]), "VC C")[0];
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
        paint(vec![]);
        assert_eq!(workspace.conversion_plot.trace, TraceKind::Cumulative);
        assert!(workspace.freshness_matches(&ready));
        workspace.derive_input_factor = 2.;
        assert!(!workspace.freshness_matches(&ready));
        let mut status = None;
        workspace.start_export(&ready, &runtime, &mut status);
        assert_eq!(status.as_deref(), Some("结果待更新，完成计算后才能批量导出"));
        assert!(workspace.export_ready.is_none());
        workspace.derive_input_factor = 1.;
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
                        MimoDisplay { quantity: vna_core::ground::Quantity::Original, highpass: None }, |_| {});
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
        let selector = position(&initial, "(未选择)").expect("workspace transfer selector");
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
}

pub struct WorkspaceViewState {
    pub selected_ids: BTreeSet<u64>,
    pub right_tab: WsRightTab,
    pub add_channel: usize,
    pub add_trace: TraceKind,
    add_dataset: Option<u64>,
    add_archive: Option<u64>,
    add_use_archive: bool,
    pub op_name: String,
    pub op_unit: String,
    pub left_id: Option<u64>,
    pub right_id: Option<u64>,
    pub coh_id: Option<u64>,
    pub derive_dir: DeriveDir,
    pub derive_result: PsdResult,
    pub derive_trace: TraceKind,
    batch_targets: batch_targets::Selection,
    target_generation: u64,
    pub derive_floor: f64,
    pub derive_input_factor: f64,
    pub derive_transfer_factor: f64,
    pub derive_fmin: f64,
    pub derive_fmax: f64,
    pub split_hz: f64,
    pub blend_hz: f64,
    pub interp_step: f64,
    pub synth_rate: f64,
    pub synth_count: usize,
    pub synth_seed: u64,
    pub rename_text: String,
    // Graphical dB control point editor
    edit_curve_id: Option<u64>,
    draft: CurveDraft,
    edit_history: CurveEditHistory,
    pending_edit: Option<PendingCurveEdit>,
    cleared_editor: Option<u64>,
    editor_generation: u64,
    committed_points: Option<Vec<[f64; 2]>>,
    original_editor_curve: RealCurve,
    editor_frequencies: Vec<f64>,
    editor_workspace: std::sync::Weak<vna_core::workspace::Document>,
    manual_text: String,
    recipe: Option<Arc<DerivationRecipe>>,
    recipe_options: Option<(u64, DeriveDir, DerivationOptions)>,
    transfer_plot: PlotPanelState,
    conversion_plot: PlotPanelState,
    show_source_inputs: bool,
    conversion_selection: Option<Vec<u64>>,
    observed_derivation: Vec<u64>,
    preview_request: Option<(std::sync::Weak<vna_core::workspace::Document>, Vec<u64>, WorkspaceDisplayOptions)>,
    export_template: String,
    export_ready: Option<mpsc::Receiver<Prepared>>,
    export_confirmation: Option<(std::path::PathBuf, Prepared)>,
    load_details: Option<Arc<LoadReport>>,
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
            right_tab: WsRightTab::Parameters,
            add_channel: 0,
            add_trace: TraceKind::Psd,
            add_dataset: None,
            add_archive: None,
            add_use_archive: false,
            op_name: "派生曲线".into(),
            op_unit: "(m/s^2)^2/Hz".into(),
            left_id: None,
            right_id: None,
            coh_id: None,
            derive_dir: DeriveDir::BaseToTop,
            derive_result: PsdResult::Psd,
            derive_trace: TraceKind::Psd,
            batch_targets: Default::default(),
            target_generation: 0,
            derive_floor: DerivationOptions::default().regularization_floor,
            derive_input_factor: 1.0,
            derive_transfer_factor: 1.0,
            derive_fmin: 0.0,
            derive_fmax: 0.0,
            split_hz: 50.0,
            blend_hz: 0.0,
            interp_step: 1.0,
            synth_rate: 1024.0,
            synth_count: 4096,
            synth_seed: 42,
            rename_text: String::new(),
            edit_curve_id: None,
            draft: Default::default(),
            edit_history: Default::default(),
            pending_edit: None,
            cleared_editor: None,
            editor_generation: 0,
            committed_points: None,
            original_editor_curve: RealCurve { x: vec![], y: vec![] },
            editor_frequencies: Vec::new(),
            editor_workspace: Default::default(),
            manual_text: String::new(),
            recipe: None,
            recipe_options: None,
            transfer_plot: PlotPanelState::new("ws-transfer", "传递率曲线", TraceKind::Frf),
            conversion_plot: PlotPanelState::new("ws-conversion", "换算图窗", TraceKind::Psd),
            show_source_inputs: false,
            conversion_selection: None,
            observed_derivation: Vec::new(),
            preview_request: None,
            export_template: "{name}_{mode}".into(),
            export_ready: None,
            export_confirmation: None,
            load_details: None,
        }
    }
}

impl WorkspaceViewState {
    fn select_derivation_target(&mut self, id: u64) {
        self.left_id = Some(id);
        self.batch_targets.replace(vec![id]);
    }

    fn freshness_matches(&self, snapshot: &Snapshot) -> bool {
        let Some(batch) = snapshot.fresh_derivation() else { return false };
        self.derivation_for(&snapshot.workspace.curves, batch.result).is_some_and(|draft| {
            batch.targets == draft.targets && batch.transfer == draft.transfer
                && batch.output_unit == draft.output_unit && batch.trace == draft.trace
                && batch.options == draft.options && batch.coherence_id == draft.coherence_id
                && batch.name_template == draft.name_template
        })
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
            template: self.export_template.clone(), ready,
        });
    }

    fn render_export(
        &mut self, ctx: &egui::Context, snapshot: &Snapshot, runtime: &Runtime, status: &mut Option<String>,
    ) {
        let is_current = |state: &Self, prepared: &Prepared| {
            state.freshness_matches(snapshot) && prepared.matches(
                &snapshot.workspace, state.derive_result, &state.export_template,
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
        egui::Window::new("确认批量导出").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.label(format!("将导出 {count} 条曲线及同名 JSON 元数据"));
            for name in names.take(5) {
                ui.label(format!("{name}.csv"));
            }
            if count > 5 {
                ui.label(format!("… 共 {count} 条"));
            }
            ui.horizontal(|ui| {
                confirm = ui.add_enabled(!snapshot.busy, egui::Button::new("导出")).clicked();
                cancel = ui.button("取消").clicked();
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
        let batch = self.derivation_for(curves, self.derive_result);
        let idle = !snapshot.busy && self.export_ready.is_none() && self.export_confirmation.is_none();
        let load_report = snapshot.load_report.as_ref().filter(|report| {
            report.finished && (!report.outcomes.is_empty() || !report.skipped.is_empty())
        });
        let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.;
        let button = |label| egui::Button::new(label).min_size(egui::vec2(width, 24.));
        ui.horizontal(|ui| {
            if ui.add_enabled(idle && batch.is_some(), button("全部计算")).clicked() {
                if let Some(batch) = batch.clone() {
                    *status = None;
                    runtime.request(Request::Workspace(WorkspaceRequest::RunBatch(batch)));
                }
            }
            if ui.add_enabled(idle && self.freshness_matches(snapshot), button("全部导出")).clicked() {
                self.start_export(snapshot, runtime, status);
            }
        });
        ui.horizontal(|ui| {
            let can_cancel = snapshot.derivation_report.as_ref().is_some_and(|report| report.can_cancel());
            if ui.add_enabled(can_cancel, button("取消任务").fill(p.danger))
                .on_hover_text("在当前目标完成后取消剩余任务").clicked()
            {
                *status = None;
                runtime.request(Request::CancelDerivationBatch);
            }
            if ui.add_enabled(load_report.is_some(), button("加载详情")).clicked() {
                self.load_details = load_report.cloned();
            }
        });
        ui.horizontal(|ui| {
            if ui.add_enabled(idle, button("保存配方")).clicked() {
                if let Some(batch) = batch.filter(|_| self.freshness_matches(snapshot)) {
                    self.save_derivation_recipe(curves, batch, status);
                } else {
                    *status = Some("请先完成一次有效计算，再保存处理配方".into());
                }
            }
            if ui.add_enabled(idle, button("加载配方")).clicked() {
                if let Some(path) = dialogs::open_file("加载处理配方", &[("JSON", "*.json")]) {
                    runtime.request(Request::Workspace(WorkspaceRequest::OpenRecipe { path }));
                }
            }
        });
        render_batch_status(ui, snapshot.derivation_report.as_deref());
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
        egui::Window::new("数据加载报告")
            .open(&mut open)
            .collapsible(false)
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
        self.conversion_selection = None;
        if let Some(curve) = snapshot.last_derivation_ids.first()
            .and_then(|id| snapshot.workspace.curves.iter().find(|curve| curve.id == *id))
        {
            self.derive_result = curve.derivation_view_mode().unwrap_or_else(|| {
                result_modes().into_iter().find(|(mode, _)| mode.trace() == curve.trace)
                    .map_or(PsdResult::Psd, |(mode, _)| mode)
            });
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
        self.editor_frequencies = source.x.iter().step_by((source.x.len() / 1600).max(1)).copied().collect();
        self.original_editor_curve = source;
        self.committed_points = committed;
        self.edit_curve_id = Some(curve.id);
        self.editor_workspace = Arc::downgrade(document);
        Ok(())
    }

    fn reset_curve_editor(&mut self) {
        self.edit_curve_id = None;
        self.draft = CurveDraft::default();
        self.editor_frequencies.clear();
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
        self.left_id = targets.first().copied();
        self.batch_targets.replace(if recipe.batch {
            targets
        } else {
            self.left_id.into_iter().collect()
        });
        self.coh_id = coherence;
        self.op_name.clone_from(&recipe.name_template);
        self.export_template = recipe.export_name_template.clone().unwrap_or_else(|| "{name}_{mode}".into());
        self.op_unit.clone_from(&recipe.output_unit);
        self.derive_trace = recipe.trace;
        self.derive_result = recipe.result;
        self.derive_dir = recipe.options.direction;
        self.derive_floor = recipe.options.regularization_floor;
        self.derive_input_factor = recipe.options.input_factor;
        self.derive_transfer_factor = recipe.options.transfer_factor;
        self.derive_fmin = recipe.options.frequency_min_hz.unwrap_or(0.);
        self.derive_fmax = recipe.options.frequency_max_hz.unwrap_or(0.);
        self.recipe_options = Some((transfer, self.derive_dir, recipe.options.clone()));
        self.right_tab = WsRightTab::Parameters;
        Ok(())
    }

    fn derivation_options(&self, transfer: u64) -> DerivationOptions {
        let mut options = self.recipe_options.as_ref()
            .filter(|(id, direction, _)| *id == transfer && *direction == self.derive_dir)
            .map_or_else(DerivationOptions::default, |(_, _, options)| options.clone());
        options.direction = self.derive_dir;
        options.regularization_floor = self.derive_floor;
        options.input_factor = self.derive_input_factor;
        options.transfer_factor = self.derive_transfer_factor;
        options.frequency_min_hz = (self.derive_fmin > 0.).then_some(self.derive_fmin);
        options.frequency_max_hz = (self.derive_fmax > 0.).then_some(self.derive_fmax);
        options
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

    fn derivation_targets(&self, curves: &[WorkspaceCurve], transfer_has_phase: bool) -> Vec<u64> {
        self.targets_in_mode(curves, transfer_has_phase, self.derive_result)
    }

    fn targets_in_mode(&self, curves: &[WorkspaceCurve], transfer_has_phase: bool, mode: PsdResult) -> Vec<u64> {
        let selected = self.batch_targets.selected();
        let targets = if selected.is_empty() { self.left_id.as_slice() } else { selected };
        targets.iter().copied().filter(|id| curves.iter().any(|curve| {
            curve.id == *id && self.accepts_target_in_mode(curve, transfer_has_phase, mode)
        })).collect()
    }

    fn derivation_for(&self, curves: &[WorkspaceCurve], mode: PsdResult) -> Option<BatchDerivation> {
        let transfer = curves.iter().find(|curve| Some(curve.id) == self.right_id && curve.trace == TraceKind::Frf)?;
        let targets = self.targets_in_mode(curves, transfer.has_transfer_phase(), mode);
        if targets.is_empty() {
            return None;
        }
        Some(BatchDerivation {
            targets, transfer: transfer.id, name_template: self.op_name.clone(),
            output_unit: self.op_unit.clone(), trace: self.derive_trace,
            result: if self.derive_trace == TraceKind::Time { PsdResult::Psd } else { mode },
            options: self.derivation_options(transfer.id),
            coherence_id: self.coh_id.filter(|_| self.derive_trace == TraceKind::Psd),
        })
    }

    fn save_derivation_recipe(&self, curves: &[WorkspaceCurve], batch: BatchDerivation, status: &mut Option<String>) {
        let reference = |id| curves.iter().find(|curve| curve.id == id)
            .map(CurveReference::from_curve).ok_or_else(|| vna_core::Error::Invalid("所选曲线已更改".into()));
        let recipe = (|| -> vna_core::Result<_> {
            Ok(DerivationRecipe {
                format: "pythonvna-native-derivation".into(), version: 1,
                trace: batch.trace, result: batch.result, transfer: reference(batch.transfer)?,
                targets: batch.targets.iter().map(|&id| reference(id)).collect::<vna_core::Result<_>>()?,
                coherence: batch.coherence_id.map(reference).transpose()?,
                options: batch.options, output_unit: batch.output_unit, name_template: batch.name_template,
                export_name_template: Some(self.export_template.clone()), batch: batch.targets.len() > 1,
            })
        })();
        if let Some(path) = dialogs::save_file("保存派生配方", "derivation.json", "json", &[("JSON", "*.json")]) {
            *status = Some(match recipe.and_then(|recipe| recipe.save(&path)) {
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

fn single_line(ui: &egui::Ui, text: &str, width: f32, style: egui::TextStyle) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), style.resolve(ui.style()), ui.visuals().text_color(), width.max(0.));
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.fonts(|fonts| fonts.layout_job(job))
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

fn curve_combo(ui: &egui::Ui, id: &'static str, label: &str, width: f32) -> egui::ComboBox {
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
        ui.horizontal_wrapped(|ui| {
            ui.label("数据源");
            let selected = state.add_dataset.and_then(label).unwrap_or_else(|| "当前数据源".into());
            curve_combo(ui, "ws_add_dataset", &selected, 148.)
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
    mut render_time_filter: impl FnMut(&mut egui::Ui),
) {
    state.sync_derivation(snapshot);
    state.poll_curve_edit(snapshot);
    if state.target_generation != snapshot.workspace_generation {
        state.target_generation = snapshot.workspace_generation;
        state.left_id = None;
        state.right_id = None;
        state.batch_targets = Default::default();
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
    let available_ids: Vec<_> = curves.iter().map(|curve| curve.id).collect();
    state.batch_targets.retain(&available_ids);
    let curve_label = |id: Option<u64>| -> String {
        id.and_then(|id| curves.iter().find(|c| c.id == id))
            .map_or("(未选择)".into(), |c| format!("#{} {}", c.id, c.name))
    };

    let render_left_panel = |ui: &mut egui::Ui, state: &mut WorkspaceViewState, mimo: &mut MimoViewState,
                             status: &mut Option<String>| {
        // 1. 数据 (matches py_vi_p1.png)
        theme::group_label_above(ui, "1. 数据", p);
        theme::group_box_frame(p).show(ui, |ui| {
            ui.columns(2, |cols| {
                if cols[0].add_sized([cols[0].available_width(), 24.0],
                    egui::Button::new(egui::RichText::new("打开工作区").color(egui::Color32::WHITE).strong()).fill(p.accent)).clicked()
                {
                    if let Some(path) = dialogs::open_file("打开曲线工作区", dialogs::WORKSPACE_FILTERS) {
                        runtime.request(Request::Workspace(WorkspaceRequest::Open { path }));
                    }
                }
                if cols[1].add_sized([cols[1].available_width(), 24.0], egui::Button::new("导入曲线")).clicked() {
                    if let Some(path) = dialogs::open_file("导入曲线", CURVE_FILTERS) {
                        runtime.request(Request::Workspace(WorkspaceRequest::ImportCurve { path }));
                    }
                }
            });
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("保存工作区").clicked() {
                    if let Some(path) = dialogs::save_file("保存曲线工作区", "workspace.vnaworkspace", "vnaworkspace", dialogs::WORKSPACE_FILTERS) {
                        runtime.request(Request::Workspace(WorkspaceRequest::Save { path }));
                    }
                }
                ui.add_enabled_ui(snapshot.workspace_can_undo, |ui| {
                    if ui.small_button("撤销").clicked() {
                        runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Undo)));
                    }
                });
                ui.add_enabled_ui(snapshot.workspace_can_redo, |ui| {
                    if ui.small_button("重做").clicked() {
                        runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Redo)));
                    }
                });
                ui.menu_button("+ VC PSD", |ui| {
                    for level in vc::LEVELS {
                        if ui.button(level.name()).clicked() {
                            let psd = level.acceleration_psd();
                            let curve = WorkspaceCurve {
                                id: 0,
                                name: format!("{} 加速度 PSD", level.name()),
                                trace: TraceKind::Psd,
                                unit: "(m/s^2)^2/Hz".into(),
                                data: CurveData::real(psd),
                                provenance: Provenance {
                                    description: format!("{} 标准参考加速度 PSD", level.name()),
                                    ..Default::default()
                                },
                                nonpositive_clipped: false,
                            };
                            runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Add { curve })));
                            ui.close_menu();
                        }
                    }
                });
            });
        });

        ui.add_space(5.0);

        // 2. 当前选择 (matches py_vi_p1.png)
        theme::group_label_above(ui, "2. 当前选择", p);
        theme::group_box_frame(p).show(ui, |ui| {
            let field_width = (ui.available_width() - 88.).clamp(78., 142.);
            egui::Grid::new("ws_slot_select").spacing([6.0, 4.0]).show(ui, |ui| {
                theme::gray_cell_label(ui, "传递率曲线", p);
                let transfer_curve = curves.iter().find(|c| Some(c.id) == state.right_id && c.trace == TraceKind::Frf);
                let transfer = curve_label(transfer_curve.map(|c| c.id));
                curve_combo(ui, "ws_slot_right", &transfer, field_width)
                    .show_ui(ui, |ui| {
                        for c in curves.iter().filter(|c| c.trace == TraceKind::Frf) {
                            ui.selectable_value(&mut state.right_id, Some(c.id), format!("#{} {}", c.id, c.name));
                        }
                    }).response.on_hover_text(transfer);
                ui.end_row();
                theme::gray_cell_label(ui, "待换算数据", p);
                let has_phase = transfer_curve.is_some_and(WorkspaceCurve::has_transfer_phase);
                let target = curve_label(state.left_id.filter(|id| curves.iter()
                    .any(|c| c.id == *id && state.accepts_derivation_target(c, has_phase))));
                curve_combo(ui, "ws_slot_left", &target, field_width)
                    .show_ui(ui, |ui| {
                        for c in curves {
                            if state.accepts_derivation_target(c, has_phase)
                                && ui.selectable_label(state.left_id == Some(c.id), format!("#{} {}", c.id, c.name)).clicked()
                            {
                                state.select_derivation_target(c.id);
                                ui.close_menu();
                            }
                        }
                    }).response.on_hover_text(target);
                ui.end_row();
            });
            ui.add_space(3.0);
            ui.label("批量待换算目标").on_hover_text("按 Ctrl 或 Shift 选择多个待换算目标");
            let has_phase = curves.iter().find(|curve| Some(curve.id) == state.right_id)
                .is_some_and(WorkspaceCurve::has_transfer_phase);
            let candidates: Vec<_> = curves.iter()
                .filter(|curve| state.accepts_derivation_target(curve, has_phase)).collect();
            let ids: Vec<_> = candidates.iter().map(|curve| curve.id).collect();
            theme::white_list_frame(p).show(ui, |ui| {
                egui::ScrollArea::vertical().id_source("ws_batch_targets").max_height(92.)
                    .auto_shrink([false, false]).show(ui, |ui| {
                        ui.set_min_height(68.);
                        let width = (ui.available_width() - 2. * ui.spacing().button_padding.x - 2.).max(0.);
                        for (index, curve) in candidates.iter().enumerate() {
                            let checked = state.batch_targets.selected().contains(&curve.id);
                            let response = ui.add(egui::SelectableLabel::new(checked,
                                single_line(ui, &curve.name, width, egui::TextStyle::Body)))
                                .on_hover_text(&curve.name);
                            if response.clicked() {
                                let modifiers = ui.input(|input| input.modifiers);
                                state.batch_targets.click(&ids, index, modifiers.command, modifiers.shift);
                                if let Some(first) = state.batch_targets.selected().first() {
                                    state.left_id = Some(*first);
                                }
                            }
                        }
                    });
            });
        });

        ui.add_space(5.0);

        // 3. 工作区曲线 (matches py_vi_p1.png)
        theme::group_label_above(ui, &format!("3. 工作区曲线 ({})", curves.len()), p);
        theme::group_box_frame(p).show(ui, |ui| {
            render_dataset_curve_picker(ui, state, snapshot, runtime);
            theme::white_list_frame(p).show(ui, |ui| {
                egui::ScrollArea::vertical().id_source("ws_curve_list").max_height(175.0).auto_shrink([false, false]).show(ui, |ui| {
                    if curves.is_empty() {
                        ui.label(egui::RichText::new("工作区为空，可从分析加入或打开文件。").size(11.0).color(p.muted_text));
                    } else {
                        let name_width = (ui.available_width() - 121.).max(36.);
                        egui::Grid::new("ws_table").striped(true).spacing([5.0, 4.0]).show(ui, |ui| {
                            ui.strong("选");
                            ui.strong("名称");
                            ui.strong("类型");
                            ui.strong("点数");
                            ui.end_row();
                            for c in curves {
                                let mut checked = state.selected_ids.contains(&c.id);
                                if ui.checkbox(&mut checked, "").changed() {
                                    if checked {
                                        state.selected_ids.insert(c.id);
                                        if state.left_id.is_none() {
                                            state.left_id = Some(c.id);
                                        } else if state.right_id.is_none() && state.left_id != Some(c.id) {
                                            state.right_id = Some(c.id);
                                        }
                                    } else {
                                        state.selected_ids.remove(&c.id);
                                    }
                                }
                                let name = format!("#{} {}", c.id, c.name);
                                ui.add(egui::Label::new(single_line(ui, &name, name_width, egui::TextStyle::Body))
                                    .sense(egui::Sense::click()))
                                    .on_hover_text(name)
                                    .context_menu(|ui| {
                                        for (label, slot) in [
                                            ("投送上图", PlotSlot::Upper),
                                            ("投送下图", PlotSlot::Lower),
                                            ("投送图窗 3", PlotSlot::Third),
                                        ] {
                                            if ui.add_enabled(!snapshot.busy, egui::Button::new(label)).clicked() {
                                                let ids = if checked { state.selected_ids.iter().copied().collect() }
                                                    else { vec![c.id] };
                                                runtime.request(Request::Workspace(WorkspaceRequest::Plot { ids, slot }));
                                                ui.close_menu();
                                            }
                                        }
                                        if ui.add_enabled(
                                            !snapshot.busy && PlotSlot::ALL.into_iter().any(|slot| !snapshot.plot_curves(slot).is_empty()),
                                            egui::Button::new("清除投送"),
                                        ).clicked() {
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
                                                            runtime.request(Request::Workspace(WorkspaceRequest::ExportCurve { id: c.id, path }));
                                                        }
                                                        ui.close_menu();
                                                    }
                                                }
                                            });
                                            if checked && ui.button("导出选中曲线").clicked() {
                                                if let Some(directory) = dialogs::pick_folder("选择曲线导出目录") {
                                                    runtime.request(Request::Workspace(WorkspaceRequest::ExportCurves {
                                                        ids: state.selected_ids.iter().copied().collect(), directory,
                                                    }));
                                                }
                                                ui.close_menu();
                                            }
                                        });
                                    });
                                let trace = format!("{:?}", c.trace);
                                ui.label(single_line(ui, &trace, 56., egui::TextStyle::Small)).on_hover_text(trace);
                                ui.label(egui::RichText::new(c.data.axis().len().to_string()).small());
                                ui.end_row();
                            }
                        });
                    }
                });
            });
            ui.add_space(4.0);
            let has_sel = !state.selected_ids.is_empty();
            ui.columns(2, |cols| {
                if cols[0].add_enabled(has_sel, egui::Button::new("绘制选中").min_size(egui::vec2(cols[0].available_width(), 24.0))).clicked() {
                    state.conversion_selection = Some(state.selected_ids.iter().copied().collect());
                    if matches!(state.derive_result, PsdResult::Cumulative | PsdResult::Foundation) {
                        state.derive_result = PsdResult::Psd;
                    }
                    mimo.hide_workspace_result();
                }
                if cols[1].add_enabled(has_sel && !snapshot.busy, egui::Button::new("删除选中").min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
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
            ui.horizontal(|ui| {
                theme::gray_cell_label(ui, "传递率", p);
                let selected = state.right_id.filter(|id| curves.iter().any(|c| c.id == *id && c.trace == TraceKind::Frf));
                let label = curve_label(selected);
                let width = (ui.available_width() - 2.).clamp(80., 180.);
                curve_combo(ui, "wf_transfer_combo", &label, width)
                    .show_ui(ui, |ui| {
                        for c in curves.iter().filter(|c| c.trace == TraceKind::Frf) {
                            ui.selectable_value(&mut state.right_id, Some(c.id), format!("#{} {}", c.id, c.name));
                        }
                        ui.separator();
                        if ui.add_enabled(!snapshot.busy, egui::Button::new("三轴耦合…")).clicked() {
                            mimo.open_configuration(state.derive_dir, state.derive_floor);
                            ui.close_menu();
                        }
                    }).response.on_hover_text(label);
            });
            let transfer = curves.iter().find(|c| Some(c.id) == state.right_id && c.trace == TraceKind::Frf);
            let has_phase = transfer.is_some_and(WorkspaceCurve::has_transfer_phase);
            let targets = state.derivation_targets(curves, has_phase);
            ui.horizontal_wrapped(|ui| {
                theme::gray_cell_label(ui, "方向", p);
                curve_combo(ui, "wf_dir", match state.derive_dir {
                        DeriveDir::BaseToTop => "地基 -> 顶部",
                        DeriveDir::TopToBase => "顶部 -> 地基",
                    }, 115.)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut state.derive_dir, DeriveDir::BaseToTop, "地基 -> 顶部");
                        ui.selectable_value(&mut state.derive_dir, DeriveDir::TopToBase, "顶部 -> 地基");
                    });
                let can_run = transfer.is_some() && !snapshot.busy && !targets.is_empty();
                if ui.add_enabled(can_run, egui::Button::new(egui::RichText::new("计算 / 更新结果").color(egui::Color32::WHITE).strong()).fill(p.accent)).clicked() {
                    if let Some(batch) = state.derivation_for(curves, state.derive_result) {
                        runtime.request(Request::Workspace(WorkspaceRequest::RunBatch(batch)));
                    }
                }
            });
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                theme::gray_cell_label(ui, "待换算数据", p);
                let label = if targets.len() > 1 {
                        format!("批量 {} 条目标", targets.len())
                    } else {
                        curve_label(targets.first().copied())
                    };
                let width = (ui.available_width() - 2.).clamp(80., 240.);
                curve_combo(ui, "wf_target_combo", &label, width)
                    .show_ui(ui, |ui| {
                        for c in curves {
                            if state.accepts_derivation_target(c, has_phase)
                                && ui.selectable_label(state.left_id == Some(c.id), format!("#{} {}", c.id, c.name)).clicked()
                            {
                                state.select_derivation_target(c.id);
                                ui.close_menu();
                            }
                        }
                    }).response.on_hover_text(label);
            });
            ui.add_space(2.0);
            let dir_txt = match state.derive_dir {
                DeriveDir::BaseToTop => "地基 -> 顶部",
                DeriveDir::TopToBase => "顶部 -> 地基",
            };
            let verified_count = curves.iter().filter(|c| verification::has_metrics(c)).count();
            let summary = format!(
                    "传递率：{}  |  {}  |  目标：{}  |  结果校核：{}",
                    curve_label(transfer.map(|curve| curve.id)),
                    dir_txt,
                    curve_label(targets.first().copied()),
                    if verified_count > 0 { format!("已生成 {verified_count} 条结果") } else { "等待计算".into() }
                );
            ui.label(single_line(ui, &summary, width, egui::TextStyle::Small))
                .on_hover_text(summary);
        });
    };

    let render_center_plots = |ui: &mut egui::Ui, state: &mut WorkspaceViewState, mimo: &mut MimoViewState,
                               plot_each_h: f32, status_toast: &mut Option<String>| {
        let transfer_ids = state.right_id.as_slice();
        let has_curves = |ids: &[u64]| ids.iter().any(|id| curves.iter().any(|curve| curve.id == *id));
        state.transfer_plot.install_workspace_preview(&snapshot.workspace, transfer_ids, TraceKind::Frf);
        let transfer_action = ui.horizontal_wrapped(|ui| {
            ui.strong("传递率曲线");
            workspace_plot_buttons(ui, has_curves(transfer_ids), state.transfer_plot.workspace_can_interpolate())
        }).inner;
        if let Some(action) = transfer_action {
            state.transfer_plot.apply_workspace_plot_action(action, p.dark, status_toast);
        }
        state.transfer_plot.render_workspace_plot(ui, p, plot_each_h, status_toast);
        if state.right_tab == WsRightTab::DbEditor && state.right_id == state.edit_curve_id {
            if let Some(transform) = state.transfer_plot.workspace_transform() {
                render_editor_points(ui, transform, false, &state.editor_frequencies, &mut state.draft,
                    !snapshot.busy && state.pending_edit.is_none(), p);
            }
        }

        ui.add_space(6.0);

        if mimo.show_workspace_result(ui, snapshot, runtime, p, display, plot_each_h) {
            return;
        }
        let selected = state.conversion_selection.as_deref().unwrap_or(&snapshot.last_derivation_ids);
        let mode = state.derive_result;
        let options = WorkspaceDisplayOptions::with_display(mode, state.show_source_inputs, display);
        let direct = selected.iter().all(|id| curves.iter().find(|curve| curve.id == *id)
            .is_some_and(|curve| curve.trace == mode.trace()
                && !(mode == PsdResult::ApproximateTime
                    && curve.provenance.metadata.get("derivation").is_some()
                    && curve.provenance.metadata.get("synthetic").and_then(serde_json::Value::as_bool) == Some(true))));
        let needs_preview = !selected.is_empty() && (!direct || options.show_sources || options.display.is_some());
        let projected = snapshot.workspace_result_plot.as_ref().filter(|plot| plot.matches(&snapshot.workspace, selected, options));
        let (document, preview_ids, source_ids) = if let Some(plot) = projected.filter(|_| needs_preview) {
            (&plot.document, plot.visible.as_slice(), plot.sources.as_slice())
        } else if direct && options.display.is_none() {
            (&snapshot.workspace, selected, &[][..])
        } else {
            (&snapshot.workspace, &[][..], &[][..])
        };
        state.conversion_plot.install_workspace_preview(document, preview_ids, mode.trace());
        state.conversion_plot.set_workspace_overlays(source_ids, display);
        let conversion_action = ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("换算图窗").strong().color(p.text));
            let res_label = result_modes().into_iter().find(|(candidate, _)| *candidate == mode).unwrap().1;
            curve_combo(ui, "ws_result_plot_mode", res_label, 94.)
                .show_ui(ui, |ui| {
                    for (mode, name) in result_modes() {
                        if ui.selectable_value(&mut state.derive_result, mode, name).changed() {
                            state.preview_request = None;
                        }
                    }
                });
            workspace_plot_buttons(ui, !preview_ids.is_empty() && mode == state.derive_result, state.conversion_plot.workspace_can_interpolate())
        }).inner;
        if let Some(action) = conversion_action {
            state.conversion_plot.apply_workspace_plot_action(action, p.dark, status_toast);
        }
        state.conversion_plot.render_workspace_plot(ui, p, plot_each_h, status_toast);
        if mode == PsdResult::Psd && state.right_tab == WsRightTab::DbEditor
            && state.edit_curve_id.is_some_and(|id| preview_ids.contains(&id))
        {
            if let Some(transform) = state.conversion_plot.workspace_transform() {
                render_editor_points(ui, transform, true, &state.editor_frequencies, &mut state.draft,
                    !snapshot.busy && state.pending_edit.is_none(), p);
            }
        }
        if needs_preview {
            if let Some(plot) = projected {
                if let Some(issue) = &plot.issue {
                    ui.add(egui::Label::new(issue).truncate(true)).on_hover_text(issue);
                } else if plot.visible.is_empty() {
                    ui.label("所选曲线没有此模式的数据");
                }
            } else {
                let ids = selected.to_vec();
                state.request_conversion_preview(snapshot, runtime, &ids, options);
            }
        }
    };

    let mut render_right_accordion = |ui: &mut egui::Ui, state: &mut WorkspaceViewState, status_toast: &mut Option<String>| {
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
            .stroke(egui::Stroke::new(1.0, p.border))
            .min_size(egui::vec2(ui.available_width(), 24.0));
            if ui.add(bar).clicked() {
                state.right_tab = tab;
            }
            if active {
                theme::group_box_frame(p).show(ui, |ui| {
                    egui::ScrollArea::vertical().id_source(("ws_acc_scroll", label)).max_height(panel_height).show(ui, |ui| {
                        match tab {
                            WsRightTab::Parameters => render_ws_parameters(ui, state, snapshot, p),
                            WsRightTab::DbEditor => render_ws_db_editor(ui, state, snapshot, runtime, status_toast),
                            WsRightTab::Operations => {
                                render_ws_operations(ui, state, snapshot, runtime, p, status_toast);
                                ui.collapsing("结果校核", |ui| render_ws_verification(ui, snapshot, p));
                            }
                            WsRightTab::TimeFilter => render_time_filter(ui),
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
        let left_w = (total_w * 0.31).clamp(228., 276.);
        let right_area_w = total_w - left_w - gap;
        let col_h = ui.available_height().clamp(360.0, 960.0);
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
                let rem_h = ui.available_height().max(240.0);
                let toolbox_w = (total_w * 0.33).clamp(220., 270.);
                let plots_w = right_area_w - toolbox_w - gap;
                let plot_each_h = ((rem_h - 80.0) * 0.5).clamp(120.0, 320.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(plots_w, rem_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                        egui::ScrollArea::vertical().id_source("ws_center_plots_scroll").show(ui, |ui| {
                            render_center_plots(ui, state, mimo, plot_each_h, status_toast);
                        });
                    });
                    ui.allocate_ui_with_layout(egui::vec2(toolbox_w, rem_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                        render_right_accordion(ui, state, status_toast);
                    });
                });
            });
        });
    } else {
        render_workflow_card(ui, state, mimo);
        ui.add_space(6.0);
        render_center_plots(ui, state, mimo, 160.0, status_toast);
        ui.add_space(6.0);
        render_right_accordion(ui, state, status_toast);
        ui.add_space(6.0);
        render_left_panel(ui, state, mimo, status_toast);
    }
    state.render_export(ui.ctx(), snapshot, runtime, status_toast);
    state.render_load_details(ui.ctx());
}

fn render_ws_parameters(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    snapshot: &Snapshot,
    p: Palette,
) {
    let curves = &snapshot.workspace.curves;
    ui.label("VC参考线");
    egui::Grid::new("ws_vc_levels").num_columns(3).show(ui, |ui| {
        for (index, level) in vc::LEVELS.into_iter().enumerate() {
            ui.checkbox(&mut state.conversion_plot.show_vc[index], level.name());
            if index % 3 == 2 {
                ui.end_row();
            }
        }
    });
    ui.checkbox(&mut state.show_source_inputs, "绘制待换算数据");
    let field_width = (ui.available_width() - 144.).clamp(80., 240.);
    let curve_label = |id: Option<u64>| -> String {
        id.and_then(|id| curves.iter().find(|c| c.id == id))
            .map_or("请选择曲线".into(), |c| {
                let label = format!("#{} {}", c.id, c.name);
                let mut short: String = label.chars().take(((field_width - 24.) / 13.) as usize).collect();
                if short.len() < label.len() { short.push('…'); }
                short
            })
    };

    egui::Grid::new("ws_op_select").spacing([10.0, 6.0]).show(ui, |ui| {
        ui.label("曲线 A / 目标:");
        egui::ComboBox::from_id_source("ws_left")
            .selected_text(curve_label(state.left_id))
            .width(field_width)
            .show_ui(ui, |ui| {
                for c in curves {
                    ui.selectable_value(&mut state.left_id, Some(c.id), format!("#{} {} [{:?}]", c.id, c.name, c.trace));
                }
            });
        ui.end_row();

        ui.label("曲线 B / 传递率:");
        egui::ComboBox::from_id_source("ws_right")
            .selected_text(curve_label(state.right_id))
            .width(field_width)
            .show_ui(ui, |ui| {
                for c in curves {
                    ui.selectable_value(&mut state.right_id, Some(c.id), format!("#{} {} [{:?}]", c.id, c.name, c.trace));
                }
            });
        ui.end_row();

        ui.label("相干性修正（可选）:");
        egui::ComboBox::from_id_source("ws_coh")
            .selected_text(state.coh_id.map_or("不使用".into(), |id| curve_label(Some(id))))
            .width(field_width)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.coh_id, None, "不使用");
                for c in curves {
                    if c.trace == TraceKind::Coherence {
                        ui.selectable_value(&mut state.coh_id, Some(c.id), format!("#{} {}", c.id, c.name));
                    }
                }
            });
        ui.end_row();

        ui.label("结果名称 / 单位:");
        ui.vertical(|ui| {
            ui.add(egui::TextEdit::singleline(&mut state.op_name).desired_width(field_width - 10.)
                .hint_text("结果名称"));
            ui.add(egui::TextEdit::singleline(&mut state.op_unit).desired_width(field_width - 10.)
                .hint_text("单位"));
        });
        ui.end_row();
    });

    ui.add_space(6.0);
    theme::soft_panel_frame(p).show(ui, |ui| {
        ui.strong("FRF 传递派生设置");
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut state.derive_dir, DeriveDir::BaseToTop, "正向 (乘 |H|²)");
            ui.radio_value(&mut state.derive_dir, DeriveDir::TopToBase, "逆向 (除 |H|²)");
            ui.radio_value(&mut state.derive_trace, TraceKind::Psd, "PSD");
            ui.radio_value(&mut state.derive_trace, TraceKind::Time, "有相位的时程");
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::DragValue::new(&mut state.derive_input_factor).prefix("数据系数 ").speed(0.1));
            ui.add(egui::DragValue::new(&mut state.derive_transfer_factor).prefix("传递系数 ").speed(0.1));
            ui.add(egui::DragValue::new(&mut state.derive_fmin).prefix("f起 ").clamp_range(0.0..=50000.0));
            ui.add(egui::DragValue::new(&mut state.derive_fmax).prefix("f止 ").clamp_range(0.0..=50000.0));
            ui.add(egui::DragValue::new(&mut state.derive_floor).prefix("正则化 ").speed(1e-6).clamp_range(0.0..=1.0));
        });
        ui.add_space(4.0);
        if let Some(transfer) = curves.iter().find(|curve| Some(curve.id) == state.right_id && curve.trace == TraceKind::Frf) {
            let options = state.derivation_options(transfer.id);
            if options.transfer_profile.is_some() || options.output_quantity.is_some() {
                if ui.small_button("清除配方专用设置").clicked() { state.recipe_options = None; }
            }
        }
    });

}

fn render_ws_operations(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    ui.horizontal_wrapped(|ui| {
        if let (Some(left), Some(right)) = (state.left_id, state.right_id) {
            if ui.button("PSD 比值传递率 (B/A)").clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::PsdTransfer {
                    base: left, response: right, name: state.op_name.clone(),
                })));
            }
            if ui.button("PSD 相加 (A+B)").clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::AddPower {
                    left,
                    right,
                    name: state.op_name.clone(),
                    subtract: false,
                })));
            }
            if ui.button("PSD 相减 (A-B)").clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::AddPower {
                    left,
                    right,
                    name: state.op_name.clone(),
                    subtract: true,
                })));
            }
            if ui.button("PSD 拼合").clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Stitch {
                    left,
                    right,
                    name: state.op_name.clone(),
                    split_hz: state.split_hz,
                    blend_width_hz: (state.blend_hz > 0.0).then_some(state.blend_hz),
                })));
            }
        }
    });
    ui.collapsing("手工传递率 (dB)", |ui| {
        ui.add(egui::TextEdit::multiline(&mut state.manual_text).desired_rows(4)
            .hint_text("频率 Hz, dB").desired_width(f32::INFINITY));
        if ui.add_enabled(!snapshot.busy, egui::Button::new("建立传递率")).clicked() {
            match vna_formats::curve_points::parse(&state.manual_text) {
                Ok(control) => runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::ManualTransfer {
                    name: state.op_name.clone(), control,
                }))),
                Err(error) => *status_toast = Some(error.to_string()),
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::DragValue::new(&mut state.split_hz).prefix("拼合分界 Hz ").clamp_range(0.01..=100000.0));
        ui.add(egui::DragValue::new(&mut state.blend_hz).prefix("过渡宽 Hz ").clamp_range(0.0..=10000.0));
    });

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong("等步长插值 & PSD 合成时程（曲线 A）:");
        ui.add(egui::DragValue::new(&mut state.interp_step).prefix("步长 ").speed(0.1).clamp_range(1e-6..=1e5));
        if let Some(id) = state.left_id {
            if ui.button("等步长插值").clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Interpolate {
                    id,
                    name: format!("{} · 插值", state.op_name),
                    step: state.interp_step,
                })));
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::DragValue::new(&mut state.synth_rate).prefix("采样率 ").speed(10.0).clamp_range(10.0..=200000.0));
        ui.add(egui::DragValue::new(&mut state.synth_count).prefix("点数 ").speed(64.0).clamp_range(64..=262144));
        ui.add(egui::DragValue::new(&mut state.synth_seed).prefix("种子 "));
        if let Some(id) = state.left_id {
            if theme::primary_button(ui, "合成时程", p).clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Synthesize {
                    id,
                    name: state.op_name.clone(),
                    sample_rate: state.synth_rate,
                    count: state.synth_count,
                    seed: state.synth_seed,
                })));
            }
        }
    });

    if state.selected_ids.len() == 1 {
        ui.separator();
        let target_id = *state.selected_ids.iter().next().unwrap();
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("重命名 #{target_id}:"));
            let width = (ui.available_width() - 56.).clamp(64., 160.);
            ui.add(egui::TextEdit::singleline(&mut state.rename_text).desired_width(width));
            if ui.button("应用").clicked() && !state.rename_text.trim().is_empty() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Rename {
                    id: target_id,
                    name: state.rename_text.trim().to_string(),
                })));
            }
        });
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
    if let Ok(profile) = curves::db_profile(&point_curve(&draft.points), frequencies) {
        let path: Vec<_> = profile.x.iter().zip(&profile.y)
            .map(|(&frequency, &db)| to_screen(frequency, db))
            .filter(|point| point.x.is_finite() && point.y.is_finite()).collect();
        if path.len() >= 2 {
            painter.add(egui::Shape::line(path, egui::Stroke::new(1.5, p.accent)));
        }
    }
    for index in 0..draft.points.len() {
        let [frequency, db] = draft.points[index];
        let center = to_screen(frequency, db);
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
                ui.ctx().request_repaint();
            }
        }
        let border = if draft.selected == Some(index) { p.accent } else { p.danger };
        painter.circle(center, 4.5, p.control_bg, egui::Stroke::new(1.4, border));
    }
}

fn render_ws_verification(ui: &mut egui::Ui, snapshot: &Snapshot, p: Palette) {
    let rows: Vec<_> = snapshot
        .workspace
        .curves
        .iter()
        .filter(|c| verification::has_metrics(c))
        .collect();
    if rows.is_empty() {
        ui.label(egui::RichText::new("当前工作区暂无带派生校核指标的曲线。执行 FRF 派生或 PSD 合成时程后将自动记录 PSD RMS、时程 RMS、累计 3σ 与 1/3 倍频程峰值。").color(p.muted_text));
        return;
    }
    egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
        egui::Grid::new("ws_verify_grid").striped(true).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.strong("曲线");
            ui.strong("校核指标");
            ui.strong("数值");
            ui.strong("单位");
            ui.end_row();
            for c in rows {
                for m in verification::metrics(c) {
                    let kind_label = match m.kind {
                        MetricKind::PsdRms => "PSD RMS",
                        MetricKind::TimeRms => "直接时程 RMS",
                        MetricKind::SyntheticTimeRms => "近似合成时程 RMS",
                        MetricKind::CumulativeThreeSigma => "累计 3σ",
                        MetricKind::ThirdOctavePeak => "1/3 倍频程峰值",
                    };
                    ui.label(&c.name);
                    theme::pill_badge(ui, kind_label, p.accent_soft, p.accent);
                    ui.strong(format_eng(m.value));
                    ui.label(&m.unit);
                    ui.end_row();
                }
            }
        });
    });
}
