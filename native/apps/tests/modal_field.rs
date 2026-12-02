use num_complex::Complex64;
use std::{fmt::Write, path::Path, sync::Arc, time::{Duration, Instant}};
use vna_core::modal::{Measurement, Settings};
use vna_formats::{modal, point_map, project};
use vna_ui::runtime::{Request, Runtime, Snapshot};

#[test]
#[ignore = "requires the nine public ModeLAB SignalCalc example files in VNA_MODAL_FIELD_DATA"]
fn modelab_beam_import_identify_check_and_reopen() {
    let root = std::env::var_os("VNA_MODAL_FIELD_DATA").expect("VNA_MODAL_FIELD_DATA");
    let root = Path::new(&root);
    let started = Instant::now();
    let coordinates = [0.1, 0.25, 0.375, 0.5, 0.65, 0.8, 0.925, 1.05, 1.2];
    let mut sources = Vec::new();
    let mut mapping = String::from("point_id,file_name,x_ch,y_ch,z_ch,x_scale,x,y,z,use\n");
    for (index, z) in coordinates.into_iter().enumerate() {
        let number = index + 1;
        let file_name = format!("Hxysv{number:05}.txt");
        let raw = std::fs::read(root.join(&file_name)).unwrap();
        let mut frequency_hz = Vec::new();
        let mut values = Vec::new();
        for row in raw.split(|byte| *byte == b'\n').skip(9).filter(|row| !row.is_empty()) {
            let row = std::str::from_utf8(row).unwrap();
            let row: Vec<f64> = row.split_whitespace().map(|value| value.parse().unwrap()).collect();
            assert_eq!(row.len(), 3);
            frequency_hz.push(row[0]);
            values.push(Some(Complex64::new(row[1], row[2])));
        }
        assert_eq!(frequency_hz.len(), 51_201);
        assert_eq!(frequency_hz[0], 0.);
        assert_eq!(frequency_hz[51_200], 1000.);
        let point = format!("P{number}");
        // A fixed accelerometer and roving hammer define reciprocal FRFs for this example.
        // The setup file lists the accelerometer at P4, with polarity opposite to the hammer.
        writeln!(mapping, "{point},{file_name},2,0,0,-1,0,0,{z},1").unwrap();
        sources.push(Measurement {
            label: point.clone(), point, coordinates: [0., 0., z], axis: 0, file_name,
            frequency_hz, values, coherence: Vec::new(), force_key: "ai0".into(),
            response_key: "ai1".into(), response_unit: "m/s^2".into(), force_unit: "N".into(),
            response_factor: 1., force_factor: 1., force_axis: Some(0),
            mass_warning: "Independent force calibration was unavailable for the public example.".into(),
        });
    }
    let mapping_path = root.join("ModeLAB-PointMap.csv");
    std::fs::write(&mapping_path, mapping).unwrap();
    let rows = point_map::load(&mapping_path).unwrap();
    let (measurements, included, _) = point_map::bind(&rows, &sources).unwrap();
    let settings = Settings { minimum_hz: 65., maximum_hz: 1000., ..Settings::default() };
    let input_path = root.join("ModeLAB-input.vnamodal");
    modal::save(&input_path, &modal::Document {
        measurements, included, driving: 3, reference_axis: Some(0), settings: settings.clone(),
        geometry_points: rows, embedded_sources: Arc::new(sources), ..Default::default()
    }).unwrap();
    let runtime = Runtime::start_three_plot_analysis();
    let run = |request| -> Snapshot {
        let revision = runtime.snapshot().revision;
        runtime.request(request);
        let start = Instant::now();
        loop {
            let snapshot = runtime.snapshot();
            if snapshot.revision > revision && !snapshot.busy {
                assert!(snapshot.error.is_none(), "{}: {:?}", snapshot.status, snapshot.error);
                return snapshot;
            }
            assert!(start.elapsed() < Duration::from_secs(900), "{}", snapshot.status);
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    let loaded = run(Request::LoadModalSession { path: input_path, previous_dataset_ids: vec![] });
    let document = loaded.modal_document.as_deref().unwrap();
    assert_eq!(document.measurements.len(), 9);
    assert!(document.measurements.iter().all(|measurement| measurement.values.len() == 51_201));
    eprintln!("import: {:.3}s, 460809 original bins", started.elapsed().as_secs_f64());
    let make_request = || modal::ReferenceGroup::configured(
        document.measurements.iter().zip(document.included.iter().copied()), 3, Some(0), None,
    ).identification_request(&settings).unwrap();
    let identify_start = Instant::now();
    let identified = run(Request::Modal { request: make_request() });
    let result = identified.modal_result.as_ref().unwrap();
    let frequency_bands = [(108., 116.), (300., 312.), (590., 600.), (970., 980.)];
    eprintln!("identify: {:.3}s, {} fitted modes, {} model bins, errors {:?}", identify_start.elapsed().as_secs_f64(),
        result.modes.len(), result.frequency_hz.len(), result.channel_errors);
    eprintln!("identify modes: {:?}", result.modes.iter().map(|m| (m.frequency_hz, m.damping_ratio)).collect::<Vec<_>>());
    assert_eq!(result.frequency_hz.len(), 47_873);
    let selected: Vec<_> = frequency_bands.into_iter().map(|(low, high)| {
        let found = result.poles.iter().filter(|pole| (low..=high).contains(&pole.frequency_hz))
            .max_by(|a, b| a.stable.cmp(&b.stable).then(a.stable_count.cmp(&b.stable_count))
                .then(a.relative_contribution.total_cmp(&b.relative_contribution)));
        found.unwrap_or_else(|| panic!("no identified pole in {low}–{high} Hz")).clone()
    }).collect();
    let fit_start = Instant::now();
    let fitted = run(Request::Modal { request: vna_core::modal::Request {
        selected_poles: Some(selected), ..make_request()
    }});
    let fitted_result = fitted.modal_result.as_ref().unwrap();
    assert_eq!(fitted_result.modes.len(), 4);
    assert_eq!(fitted_result.reconstructed.as_ref().unwrap().len(), 47_873);
    eprintln!("selected fit: {:.3}s, channel errors {:?}, AutoMAC {:?}", fit_start.elapsed().as_secs_f64(),
        fitted_result.channel_errors, fitted_result.automac);
    for (index, (mode, (low, high))) in fitted_result.modes.iter().zip(frequency_bands).enumerate() {
        assert!((low..=high).contains(&mode.frequency_hz));
        let automatic = result.modes.iter().min_by(|a, b| (a.frequency_hz - mode.frequency_hz).abs()
            .total_cmp(&(b.frequency_hz - mode.frequency_hz).abs()));
        let mac = automatic.filter(|m| (low..=high).contains(&m.frequency_hz))
            .map(|m| vna_core::modal::mac(&mode.shape, &m.shape));
        eprintln!("mode {}: {:.6} Hz, damping {:.6}%, MAC vs automatic {:?}", index + 1,
            mode.frequency_hz, mode.damping_ratio * 100., mac);
    }
    let recon = root.join("ModeLAB-Drive-FRF.csv");
    run(Request::ExportModalReconstruction { path: recon.clone(), channel: 3,
        quantity: modal::ResponseQuantity::Acceleration, expected: fitted_result.clone() });
    assert!(std::fs::metadata(recon).unwrap().len() > 100_000);
    let draft = project::ModalDraft {
        measurements: document.measurements.clone(), included: document.included.clone(), driving: 3,
        reference_axis: Some(0), settings, geometry_points: document.geometry_points.clone(),
        embedded_sources: document.embedded_sources.clone(), ..Default::default()
    };
    let project_path = root.join("ModeLAB-reopen.vnaproject");
    let reopen_start = Instant::now();
    run(Request::SaveProject { path: project_path.clone(), display: Default::default(), modal_draft: Some(Arc::new(draft)) });
    let reopened = run(Request::Load { path: project_path });
    let reloaded = reopened.modal_result.as_ref().expect("identification restored");
    assert_eq!(reloaded.fingerprint, fitted_result.fingerprint);
    assert_eq!(reloaded.reconstructed, fitted_result.reconstructed);
    assert_eq!(reopened.project_modal_draft.as_deref().unwrap().measurements[3].values,
        document.measurements[3].values);
    eprintln!("project save and reopen: {:.3}s", reopen_start.elapsed().as_secs_f64());
}
