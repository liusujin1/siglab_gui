use std::{sync::{Arc, atomic::AtomicBool}, time::{Duration, Instant}};
use vna_core::{analysis::{AnalysisOptions, Calibration}, traces::{TraceKind, ValueMode},
    workspace::{Command, CurveData, Provenance, WorkspaceCurve}};
use vna_ui::runtime::{PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest};

fn wait(runtime:&Runtime, predicate:impl Fn(&Snapshot)->bool)->Snapshot{
    let started=Instant::now();
    loop{
        let state=runtime.snapshot();
        if predicate(&state){return state;}
        assert!(started.elapsed()<Duration::from_secs(20),"project task: {} {:?}",state.status,state.error);
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn source(path:&std::path::Path,gain:f64){
    let mut text=String::from("time_s,Response[V],Force[V]\n");
    for i in 0..2048{
        text.push_str(&format!("{},{},{}\n",i as f64/1024.,gain*(i as f64*0.13).sin(),(i as f64*0.13).cos()));
    }
    std::fs::write(path,text).unwrap();
}
fn idle_after(runtime:&Runtime,revision:u64)->Snapshot{
    wait(runtime,|s|s.revision>revision&&!s.busy)
}
#[test]
fn embedded_project_restores_datasets_processing_notes_logs_and_view_without_source_files(){
    let folder=tempfile::tempdir().unwrap();
    let a_path=folder.path().join("测点006.csv");
    let b_path=folder.path().join("测点007.csv");
    let readme=folder.path().join("readme.txt");
    std::fs::write(&readme, "\u{feff}006：甲原始工况\n007：乙原始工况\n").unwrap();
    source(&a_path,1.);source(&b_path,4.);
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::Load{path:a_path.clone()});
    let a=wait(&runtime,|s|!s.busy&&s.datasets.len()==1);
    assert_eq!(a.notes, "甲原始工况");
    let a_id=a.active_dataset.unwrap();
    let raw_a=a.dataset.unwrap();
    let options=AnalysisOptions{sample_start:5,sample_end:Some(1029),calibrations:vec![
        Calibration{factor:2.,unit:"m/s^2".into()},Calibration{factor:3.,unit:"N".into()}],..Default::default()};
    runtime.request(Request::Analyze{options:options.clone()});
    let a=wait(&runtime,|s|!s.busy&&s.analysis.as_ref().map_or(false,|v|v.options==options));
    let computed_a=a.analysis.unwrap();
    runtime.request(Request::SetNotes{notes:"甲工况：四通道试验".into()});
    wait(&runtime,|s|s.notes=="甲工况：四通道试验");
    runtime.request(Request::Load{path:b_path.clone()});
    let b=wait(&runtime,|s|!s.busy&&s.datasets.len()==2);
    assert_eq!(b.notes, "乙原始工况");
    let b_id=b.active_dataset.unwrap();
    let raw_b=b.dataset.unwrap();
    runtime.request(Request::SetNotes{notes:"乙工况".into()});
    wait(&runtime,|s|s.notes=="乙工况");
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add{
        curve:WorkspaceCurve{id:0,name:"带缺口的复数 FRF".into(),trace:TraceKind::Frf,unit:"m/N".into(),
            data:CurveData::Complex{x:vec![1.,2.,3.],y:vec![Some(num_complex::Complex64::new(1.,2.)),None,
                Some(num_complex::Complex64::new(-2.,1.))]},provenance:Provenance::default(),nonpositive_clipped:false},
    })));
    wait(&runtime,|s|!s.busy&&s.workspace.curves.len()==1);
    let log=folder.path().join("传感器.dat");
    std::fs::write(&log,"Time SN_PS_H1(um) SN_PS_H2(um)\n2026-11-18 09:00:00 10 100\n2026-11-18 09:00:01 20 200\n2026-11-18 09:00:02 30 300\n").unwrap();
    runtime.request(Request::Load{path:log.clone()});
    let logs=wait(&runtime,|s|!s.busy&&s.workspace.log_sources.len()==1);
    let key=logs.workspace.log_sources.keys().next().unwrap().clone();
    runtime.request(Request::SelectDataset{id:a_id});
    wait(&runtime,|s|s.active_dataset==Some(a_id));
    let log_options=vna_core::logs::Options{channels:vec![0,1],start:2,end:Some(3),demean:true,..Default::default()};
    runtime.request(Request::PlotLog{source:key.clone(),options:log_options,slot:PlotSlot::Lower});
    let before=wait(&runtime,|s|!s.busy&&s.log_lower.is_some());
    let mut display=vna_formats::project::Display{
        top:TraceKind::Psd,bottom:TraceKind::Time,value_mode:Some(ValueMode::Db),visible_channels:vec!["Response".into()],
        dark:true,views:[vna_formats::project::PlotView{x:Some([0.5,2.]),y:Some([-40.,20.]),cursor:Some(16.),
            annotations:vec![vna_formats::project::Annotation{name:"一阶".into(),x:16.,y:4.}],
            tracking:false,log_axes:[true,false],x_unit:vna_core::traces::XAxisUnit::Rpm,..Default::default()},Default::default()],
        ..Default::default()
    };
    display.views[0].curve_styles.insert("Response [V²/Hz]".into(), vna_formats::project::CurveStyle {
        palette_index: 5, width: 3, pattern: vna_formats::project::StrokePattern::Dot,
    });
    display.views[0].curve_presentation.insert("Response [V²/Hz]".into(), vna_formats::project::CurvePresentation {
        label: Some("校核用响应".into()), hidden: true,
    });
    display.views[0].markers = [Some(vna_formats::project::Annotation { name: "Response [V²/Hz]".into(), x: 16., y: 4. }),
        Some(vna_formats::project::Annotation { name: "Response [V²/Hz]".into(), x: 28., y: 7. })];
    display.views[0].history.previous.push([None, None]);
    display.views[0].history.next.push([Some([0.75, 1.5]), Some([-30., 10.])]);
    display.overlays.capture(0,TraceKind::Psd,ValueMode::Db,"历史曲线 [V]".into(),1,
        &vna_core::ground::RealCurve{x:vec![1.,2.,3.],y:vec![-40.,f64::NAN,20.]}).unwrap();
    display.vc_levels=vec![vna_core::vc::Level::B,vna_core::vc::Level::C];
    let project=folder.path().join("完整工程.vnaproject");
    runtime.request(Request::SaveProject{path:project.clone(),display:display.clone(),modal_draft:None});
    wait(&runtime,|s|!s.busy&&s.status=="分析工程已保存");
    // The source dataset is serialized exactly once despite imported-table/active/cache references.
    let stored=vna_formats::project::load(&project,Arc::new(AtomicBool::new(false))).unwrap();
    assert!(stored.datasets.iter().all(|e|e.imported.as_ref().unwrap().0.dataset.is_none()));
    assert_eq!(stored.datasets[0].dataset.values,raw_a.values);
    assert_eq!(stored.datasets[1].dataset.values,raw_b.values);
    for path in [&a_path,&b_path,&log,&readme]{std::fs::remove_file(path).unwrap();}
    let restored=Runtime::start(vna_ui::Product::Analysis);
    restored.request(Request::Load{path:project.clone()});
    let opened=wait(&restored,|s|!s.busy&&s.status=="分析工程已恢复");
    assert_eq!(opened.datasets.len(),2);
    assert_eq!(opened.active_dataset,Some(a_id));
    assert_eq!(opened.notes,"甲工况：四通道试验");
    assert_eq!(opened.readme.as_ref().unwrap().condition.as_deref(), Some("甲原始工况"));
    assert_eq!(opened.dataset.as_ref().unwrap().values,raw_a.values);
    assert_eq!(opened.project_display.as_ref().unwrap().views[0].markers[1].as_ref().unwrap().x, 28.);
    assert!(Arc::ptr_eq(opened.dataset.as_ref().unwrap(),&opened.datasets[0].dataset));
    assert!(Arc::ptr_eq(opened.dataset.as_ref().unwrap(),opened.imported.as_ref().unwrap().dataset.as_ref().unwrap()));
    assert_eq!(serde_json::to_value(opened.analysis.as_ref().unwrap()).unwrap(),serde_json::to_value(&computed_a).unwrap());
    assert_eq!(serde_json::to_value(&opened.workspace).unwrap(),serde_json::to_value(&before.workspace).unwrap());
    assert_eq!(serde_json::to_value(&opened.log_lower.as_ref().unwrap().curves).unwrap(),
        serde_json::to_value(&before.log_lower.as_ref().unwrap().curves).unwrap());
    assert_eq!(serde_json::to_value(opened.project_display.unwrap()).unwrap(),serde_json::to_value(display).unwrap());
    restored.request(Request::SelectDataset{id:b_id});
    let selected=wait(&restored,|s|s.active_dataset==Some(b_id));
    assert_eq!(selected.notes,"乙工况");
    assert_eq!(selected.readme.as_ref().unwrap().condition.as_deref(), Some("乙原始工况"));
    assert_eq!(selected.dataset.as_ref().unwrap().values,raw_b.values);
    // A later dataset that cannot be processed must not partially replace any old dataset or workspace.
    let mut invalid=stored;
    invalid.datasets[1].options.reference_channel=999;
    let bad=folder.path().join("bad.vnaproject");
    vna_formats::project::save(&bad,&invalid,Arc::new(AtomicBool::new(false))).unwrap();
    let revision=selected.revision;
    restored.request(Request::Load{path:bad});
    let failed=idle_after(&restored,revision);
    assert!(failed.error.is_some());
    assert_eq!(failed.active_dataset,Some(b_id));
    assert!(Arc::ptr_eq(selected.dataset.as_ref().unwrap(),failed.dataset.as_ref().unwrap()));
    assert!(Arc::ptr_eq(&selected.workspace,&failed.workspace));
    assert_eq!(failed.datasets.len(),2);
}

#[test]
fn project_with_only_frequency_tables_keeps_exportable_raw_table_and_notes(){
    let folder=tempfile::tempdir().unwrap();
    let path=folder.path().join("psd.csv");
    std::fs::write(&path,"frequency_hz,PSD[(m/s^2)^2/Hz]\n1,2\n2,3\n3,4\n").unwrap();
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::Load{path:path.clone()});
    let loaded=wait(&runtime,|s|!s.busy&&s.imported.is_some());
    assert!(loaded.dataset.is_none());
    let table=loaded.imported.as_ref().unwrap().table.clone();
    runtime.request(Request::SetNotes{notes:"频域工况".into()});
    wait(&runtime,|s|s.notes=="频域工况");
    let project=folder.path().join("频域.vnaproject");
    runtime.request(Request::SaveProject{path:project.clone(),display:Default::default(),modal_draft:None});
    wait(&runtime,|s|!s.busy&&s.status=="分析工程已保存");
    std::fs::remove_file(path).unwrap();
    let reopened=Runtime::start(vna_ui::Product::Analysis);
    reopened.request(Request::Load{path:project});
    let restored=wait(&reopened,|s|!s.busy&&s.status=="分析工程已恢复");
    assert!(restored.dataset.is_none()&&restored.analysis.is_none()&&restored.datasets.is_empty());
    assert_eq!(restored.notes,"频域工况");
    assert_eq!(serde_json::to_value(&restored.imported.as_ref().unwrap().table).unwrap(),serde_json::to_value(table).unwrap());
    assert_eq!(serde_json::to_value(restored.workspace).unwrap(),serde_json::to_value(loaded.workspace).unwrap());
}

#[test]
fn project_reopens_modal_draft_and_both_directions_of_workspace_history() {
    let folder = tempfile::tempdir().unwrap();
    let project = folder.path().join("草稿.vnaproject");
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let curve = WorkspaceCurve {
        id: 0, name: "初始曲线".into(), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
        data: CurveData::Real { x: vec![1., 2.], y: vec![Some(1.), Some(2.)] },
        provenance: Provenance::default(), nonpositive_clipped: false,
    };
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add { curve })));
    let added = wait(&runtime, |state| !state.busy && state.workspace.curves.len() == 1);
    let id = added.workspace.curves[0].id;
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Rename { id, name: "重命名曲线".into() })));
    let renamed = wait(&runtime, |state| !state.busy && state.workspace.curves[0].name == "重命名曲线");
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    let undone = idle_after(&runtime, renamed.revision);
    assert!(undone.workspace_can_undo && undone.workspace_can_redo);
    let camera = vna_core::modal::shape::Camera {
        center: [1., 2., 3.],
        distance: 6.,
        azimuth: 20.,
        elevation: 30.,
        fov: 45.,
        pan: [0.1, 0.2],
        zoom: 1.25,
        legacy_projection: false,
    };
    let modal_draft = Arc::new(vna_formats::project::ModalDraft {
        lines: "尚未完成的测点映射".into(),
        local_frequency_hz: Some(25.5),
        settings: vna_core::modal::Settings { maximum_order: 30, ..Default::default() },
        preview_views: vna_formats::modal::PreviewViews {
            skeleton: Some(camera.clone()),
            mode_shape: Some(vna_core::modal::shape::Camera { azimuth: 55., ..camera }),
            mode_selected: true,
            playback: Some(vna_formats::modal::PreviewPlayback {
                gain: 7.5, gif_frames: 48, phase_turns: 0.25, animate: false, original: false,
            }),
            single_frequency: Some(vna_formats::modal::SingleFrequencyPreview {
                requested_frequency_hz: 25.5,
                base_scale: 0.18,
                historical_fit: None,
                shape: vna_core::modal::shape::Shape {
                    points: vec![vna_core::modal::shape::Point {
                        label: "测点 A".into(), coordinates: [1., 2., 3.],
                        displacement: [num_complex::Complex64::new(1., 0.5), 0.0.into(), 0.0.into()],
                    }],
                    lines: vec![],
                    frequency_hz: 25.48,
                    preview_only: true,
                },
            }),
        },
        ..Default::default()
    });
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(),
        modal_draft: Some(modal_draft.clone()) });
    wait(&runtime, |state| !state.busy && state.status == "分析工程已保存");
    let reopened = Runtime::start(vna_ui::Product::Analysis);
    reopened.request(Request::Load { path: project });
    let restored = wait(&reopened, |state| !state.busy && state.status == "分析工程已恢复");
    assert!(restored.workspace_can_undo && restored.workspace_can_redo);
    assert_eq!(serde_json::to_value(restored.project_modal_draft.as_ref().unwrap()).unwrap(),
        serde_json::to_value(modal_draft).unwrap());
    reopened.request(Request::Workspace(WorkspaceRequest::Execute(Command::Redo)));
    let redone = idle_after(&reopened, restored.revision);
    assert_eq!(redone.workspace.curves[0].name, "重命名曲线");
    reopened.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    let undone = idle_after(&reopened, redone.revision);
    assert_eq!(undone.workspace.curves[0].name, "初始曲线");
    reopened.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    let empty = idle_after(&reopened, undone.revision);
    assert!(empty.workspace.curves.is_empty());
}
