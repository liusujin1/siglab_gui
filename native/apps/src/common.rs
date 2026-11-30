use std::{path::PathBuf, time::{Duration, Instant}};
use vna_core::{dsp::{Processor, Window}, Error, Result, SessionConfig};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|v| v == name).and_then(|i| args.get(i+1)).cloned()
        .or_else(|| args.iter().find_map(|v| v.strip_prefix(&format!("{name}=")).map(String::from)))
}
pub fn main(product: vna_ui::Product, launch: fn(vna_ui::Options) -> Result<()>) {
    if let Err(error) = execute(product, launch) {
        eprintln!("{error}");
        if !std::env::args().any(|a| a == "--daq-host" || a == "--no-dialog") {
            unsafe {
                let message: Vec<u16> = error.to_string().encode_utf16().chain(Some(0)).collect();
                let title: Vec<u16> = "VNA".encode_utf16().chain(Some(0)).collect();
                windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(0, message.as_ptr(), title.as_ptr(),
                    windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR);
            }
        }
        std::process::exit(1);
    }
}
fn execute(product: vna_ui::Product, launch: fn(vna_ui::Options) -> Result<()>) -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--daq-host") { return vna_daq::host::run(); }
    let output = arg(&args, "--output").map(PathBuf::from);
    if let Some(path) = arg(&args, "--inspect-legacy-acquisition") {
        let (settings, notices) = vna_ui::acquisition_defaults::import_legacy(
            &PathBuf::from(path), "simulated".into(), String::new())?;
        return emit(output, &serde_json::json!({"settings": settings, "notices": notices}));
    }
    if let Some(path) = arg(&args, "--inspect-dasp-channels") {
        let import = vna_formats::dasp::load_channels(&PathBuf::from(path))?;
        return emit(output, &serde_json::to_value(import)?);
    }
    if let Some(path) = arg(&args, "--select-update") {
        let input: serde_json::Value = serde_json::from_reader(std::fs::File::open(path)?)?;
        let manifest = input.get("manifest").ok_or_else(|| Error::Invalid("Missing manifest".into()))?;
        let current = input
            .get("current_version")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(vna_core::NATIVE_VERSION);
        let manifest_url = input
            .get("manifest_url")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let allow_full = input
            .get("allow_full")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let decision = vna_formats::updater::select_update(manifest, current, manifest_url, allow_full)?;
        return emit(output, &serde_json::to_value(decision)?);
    }
    if let Some(path) = arg(&args, "--write-legacy-vna").or_else(|| arg(&args, "--write-hdf5")) {
        let frame: vna_core::Frame = serde_json::from_reader(std::fs::File::open(path)?)?;
        let path = arg(&args, "--session").ok_or_else(|| Error::Invalid("Missing --session".into()))?;
        let session = vna_formats::session::read_session(&PathBuf::from(path))?;
        let measurement = Processor::new(session.clone(), true)?.process(&frame)?;
        let output = output.ok_or_else(|| Error::Invalid("Missing --output".into()))?;
        if arg(&args, "--write-hdf5").is_some() {
            vna_formats::hdf5::write(&output, &session, &frame, Some(&measurement))?;
        } else {
            let display: Option<vna_formats::legacy_vna::LegacyDisplay> = arg(&args, "--vna-display")
                .map(|path| -> Result<_> { Ok(serde_json::from_reader(std::fs::File::open(path)?)?) })
                .transpose()?;
            vna_formats::legacy_vna::write_with_display(&output, &session, &frame, Some(&measurement), display.as_ref())?;
        }
        return Ok(());
    }
    if let Some(path) = arg(&args, "--inspect-hdf5") {
        let (dataset, curves) = vna_formats::hdf5::read(&PathBuf::from(path), &Default::default())?;
        return emit(output, &serde_json::json!({"dataset": dataset, "curves": curves}));
    }
    if let Some(path) = arg(&args, "--write-recording") {
        let frame: vna_core::Frame = serde_json::from_reader(std::fs::File::open(path)?)?;
        let path = arg(&args, "--session").ok_or_else(|| Error::Invalid("Missing --session".into()))?;
        let session = vna_formats::session::read_session(&PathBuf::from(path))?;
        let seconds = session.acquisition.recording.segment_seconds;
        let output = output.ok_or_else(|| Error::Invalid("Missing --output".into()))?;
        let mut writer = vna_formats::recording::RecordingWriter::create(&output, session, frame.channel_names.clone(), seconds)?;
        writer.write(&frame)?;
        writer.finish(None)?;
        return Ok(());
    }
    if let Some(path) = arg(&args, "--excitation-waveform") {
        let session = vna_formats::session::read_session(&PathBuf::from(path))?;
        let config = &session.acquisition;
        let values = vna_core::excitation::generate(&config.excitation, config.sample_rate, config.frame_size)?;
        return emit(output, &serde_json::json!(values));
    }
    if let Some(name)=arg(&args,"--vc-reference"){
        let level=vna_core::vc::LEVELS.into_iter().find(|v|v.name()==name)
            .ok_or_else(||vna_core::Error::Invalid("Unknown VC reference name".into()))?;
        let grid=if let Some(path)=arg(&args,"--grid"){
            serde_json::from_reader::<_,Vec<f64>>(std::fs::File::open(path)?)?
        }else{vec![]};
        return emit(output,&serde_json::json!({"velocity":level.velocity(),"psd":level.acceleration_psd(),
            "band_edges":level.band_edges(),"dense":level.acceleration_on_grid(&grid)?}));
    }
    if let Some(directory)=arg(&args,"--make-impact-demo"){
        let directory=PathBuf::from(directory);std::fs::create_dir_all(&directory)?;
        let mut session=SessionConfig::default();
        let config=&mut session.acquisition;config.sample_rate=1024.;config.frame_size=512;config.bandwidth_hz=400.;
        config.averaging.count=3;config.trigger.enabled=true;config.trigger.source="ai0".into();
        config.trigger.mode="Every Frame".into();config.trigger.level=0.5;config.trigger.pretrigger_samples=-10;
        config.trigger.timeout_seconds=0.5;config.modal.smart_hit_auto_range_enabled=true;
        let mut volts=vec![vec![0.;4608];4];
        for (index,gain) in [8.,2.,2.,8.,2.].into_iter().enumerate(){
            let at=128+index*768;volts[0][at]=1.;volts[1][at+3]=gain + if index == 4 { 3. } else { 0. };
            volts[2][at+5]=gain * 0.75;volts[3][at+8]=gain;
        }
        let frame=vna_core::Frame{sample_rate:1024.,channel_names:(0..4).map(|i|format!("ai{i}")).collect(),
            volts,frame_index:0,start_unix_ns:0,metadata:[
                ("simulated".into(),serde_json::json!(true)),("source".into(),serde_json::json!("native-impact-example")),
                ("stream_continuity_verified".into(),serde_json::json!(false)),
            ].into_iter().collect()};
        vna_formats::write_npz(&directory.join("hammer-replay.npz"),&frame,None)?;
        vna_formats::session::write_session(&directory.join("hammer-session.json"),&session,None,None)?;
        return Ok(());
    }
    if let Some(path)=arg(&args,"--inspect-project"){
        let document=vna_formats::project::load(PathBuf::from(path).as_path(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)))?;
        return emit(output,&serde_json::json!({"format":document.format,"version":document.version,
            "title":document.title,"datasets":document.datasets.len(),"active_dataset":document.active_dataset,
            "curves":document.workspace.curves.len(),"display":document.display}));
    }
    if let Some(path)=arg(&args,"--trigger-stream"){
        let input:serde_json::Value=serde_json::from_reader(std::fs::File::open(path)?)?;
        let session:SessionConfig=serde_json::from_value(input["session"].clone())?;
        session.validate()?;
        let packets:Vec<vna_core::Frame>=serde_json::from_value(input["packets"].clone())?;
        let arms:Vec<usize>=serde_json::from_value(input.get("arms").cloned().unwrap_or_else(||serde_json::json!([])))?;
        let channels=session.ai_channels.iter().filter(|c|c.enabled).map(|c|c.name.clone()).collect::<Vec<_>>();
        let source=session.acquisition.trigger.source.rsplit('/').next().unwrap_or("");
        let reference=channels.iter().position(|v|v.rsplit('/').next()==Some(source)).unwrap_or(0);
        let mut trigger=vna_core::trigger::TriggerBuffer::new(session.acquisition.trigger.clone(),channels.len(),session.acquisition.frame_size,reference)?;
        trigger.set_overlap(session.acquisition.overlap_percent)?;
        let mut frames=vec![];
        for (index,packet) in packets.iter().enumerate(){
            if arms.contains(&index){trigger.arm()?;}
            frames.extend(trigger.feed(packet)?);
        }
        return emit(output,&serde_json::json!({"frames":frames,"report":trigger.report()}));
    }
    if let Some(path)=arg(&args,"--impact-stream"){
        let input:serde_json::Value=serde_json::from_reader(std::fs::File::open(path)?)?;
        let average=input.get("average").and_then(serde_json::Value::as_bool).unwrap_or(true);
        let session=vna_core::impact::prepare_session(serde_json::from_value(input["session"].clone())?,average)?;
        let frames:Vec<vna_core::Frame>=serde_json::from_value(input["frames"].clone())?;
        let mut processor=vna_core::impact::AcquisitionProcessor::new(session,average)?;
        let outputs=frames.into_iter().map(|frame|processor.process(std::sync::Arc::new(frame))).collect::<Result<Vec<_>>>()?;
        return emit(output,&serde_json::to_value(outputs)?);
    }
    if let Some(path)=arg(&args,"--double-hit"){
        let input:serde_json::Value=serde_json::from_reader(std::fs::File::open(path)?)?;
        let values:Vec<f64>=serde_json::from_value(input["values"].clone())?;
        let modal=serde_json::from_value(input["modal"].clone())?;
        let rate=input["sample_rate"].as_f64().ok_or_else(||Error::Invalid("Missing double-hit sample rate".into()))?;
        return emit(output,&serde_json::to_value(vna_core::impact::double_hit(&values,&modal,rate)?)?);
    }
    if args.iter().any(|a| a == "--probe-json") {
        let ni = vna_daq::ni::enumerate();
        let usb = vna_daq::usb::enumerate();
        let report = serde_json::json!({
            "native_version": vna_core::NATIVE_VERSION,
            "baseline": vna_core::BASELINE_VERSION,
            "ni": {"devices": ni.as_ref().ok(), "error": ni.as_ref().err().map(ToString::to_string)},
            "usb": {"devices": usb.as_ref().ok(), "error": usb.as_ref().err().map(ToString::to_string)},
            "read_only": true,
        });
        return emit(output, &report);
    }
    if let Some(path)=arg(&args,"--recording-range") {
        let start=arg(&args,"--start-sample").unwrap_or_else(||"0".into()).parse()
            .map_err(|_|Error::Invalid("Invalid --start-sample".into()))?;
        let end=arg(&args,"--end-sample").ok_or_else(||Error::Invalid("--end-sample is required".into()))?
            .parse().map_err(|_|Error::Invalid("Invalid --end-sample".into()))?;
        let dataset=vna_formats::recording::load_recording_range(PathBuf::from(path).as_path(),start,end,
            &std::sync::atomic::AtomicBool::new(false),&mut|_,_|{})?;
        return emit(output,&serde_json::to_value(dataset)?);
    }
    if let Some(path)=arg(&args,"--export-recording") {
        let target=output.ok_or_else(||Error::Invalid("--export-recording requires --output".into()))?;
        return vna_formats::recording::export_recording_csv(PathBuf::from(path).as_path(),&target,
            &std::sync::atomic::AtomicBool::new(false),&mut|_,_|{});
    }
    if let Some(path) = arg(&args, "--dump-dataset") {
        let dataset = vna_formats::load_dataset(PathBuf::from(path).as_path(), 1000.0)?;
        return emit(output, &serde_json::to_value(dataset)?);
    }
    if let Some(path) = arg(&args, "--inspect-legacy-vna") {
        let source = vna_formats::mat::load_for_analysis(&PathBuf::from(path), 1000., &Default::default())?;
        if let vna_formats::mat::AnalysisSource::Legacy(dataset, curves, _) = source {
            return emit(output, &serde_json::json!({"dataset": dataset, "curves": curves}));
        }
        return Err(Error::Invalid("所选文件不是旧版 VNA".into()));
    }
    if let Some(path) = arg(&args, "--convert") {
        let target = output.ok_or_else(||Error::Invalid("--convert requires --output".into()))?;
        if target.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("vna")) {
            return reexport_vna(PathBuf::from(path), target);
        }
        let dataset = vna_formats::load_dataset(PathBuf::from(path).as_path(), 1000.0)?;
        match target.extension().and_then(|v|v.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
            "mat" => vna_formats::mat::write_dataset(&target,&dataset)?,
            "npz" => {
                let frame = dataset.frame(0,0,dataset.values[0].len())?;
                vna_formats::write_npz(&target,&frame,None)?;
            }
            "csv" => vna_formats::text::write_csv(&target,&dataset.frame(0,0,dataset.values[0].len())?)?,
            _ => return Err(Error::Invalid("Conversion supports .mat, .npz, .csv and .vna".into())),
        }
        return Ok(());
    }
    if let Some(path) = arg(&args, "--inspect") {
        let dataset = vna_formats::load_dataset(PathBuf::from(path).as_path(), 1000.0)?;
        return emit(output, &serde_json::json!({"title": dataset.title, "sample_rate": dataset.sample_rate,
            "channels": dataset.channel_names, "samples": dataset.values.first().map_or(0, Vec::len), "metadata": dataset.metadata}));
    }
    if let Some(path) = arg(&args, "--analyze") {
        let dataset = vna_formats::load_dataset(PathBuf::from(path).as_path(), 1000.0)?;
        let count = dataset.values.first().map_or(0, Vec::len).min(4096);
        let frame = dataset.frame(0,0,count)?;
        let mut session = SessionConfig::default();
        session.acquisition.frame_size = count; session.acquisition.sample_rate = frame.sample_rate;
        let result = Processor::new(session, true)?.process(&frame)?;
        return emit(output, &serde_json::to_value(result)?);
    }
    if let Some(path) = arg(&args, "--offline-analyze") {
        let dataset = vna_formats::load_dataset(PathBuf::from(path).as_path(), 1000.0)?;
        let options = match arg(&args, "--analysis-config") {
            Some(path) => serde_json::from_reader(std::fs::File::open(path)?)?,
            None => vna_core::analysis::AnalysisOptions::for_dataset(&dataset)?,
        };
        let result = vna_core::analysis::analyze(&dataset, &options)?;
        return emit(output, &serde_json::to_value(result)?);
    }
    if let Some(path) = arg(&args, "--mimo") {
        let request = serde_json::from_reader(std::fs::File::open(path)?)?;
        let result = vna_core::mimo::execute(&request, &std::sync::atomic::AtomicBool::new(false), &mut |_, _| {})?;
        return emit(output, &serde_json::to_value(result)?);
    }
    if let Some(path)=arg(&args,"--modal-identify") {
        let request=serde_json::from_reader(std::fs::File::open(path)?)?;
        let result=vna_core::modal::execute(&request,&std::sync::atomic::AtomicBool::new(false),&mut|_,_|{})?;
        return emit(output,&serde_json::to_value(result)?);
    }
    if let Some(path)=arg(&args,"--modal-session") {
        let document=vna_formats::modal::load(PathBuf::from(path).as_path())?;
        return emit(output,&serde_json::to_value(document)?);
    }
    if let Some(path)=arg(&args,"--log-view"){
        let imported=vna_formats::external_import::load(PathBuf::from(&path).as_path(),&Default::default(),
            &std::sync::atomic::AtomicBool::new(false))?;
        let source:vna_core::logs::Source=imported.curves.first()
            .and_then(|curve|curve.provenance.metadata.get("log_source_document")).cloned()
            .ok_or_else(||Error::Invalid("文件不是可分组日志".into())).and_then(|v|Ok(serde_json::from_value(v)?))?;
        let mut options:vna_core::logs::Options=match arg(&args,"--log-config"){
            Some(path)=>serde_json::from_reader(std::fs::File::open(path)?)?,None=>Default::default(),
        };
        if options.channels.is_empty(){
            options.channels=source.groups.get(options.group).ok_or_else(||Error::Invalid("日志分组无效".into()))?.indices.clone();
        }
        let curves=vna_core::logs::select(&source,&imported.curves,&options,&std::sync::atomic::AtomicBool::new(false))?;
        return emit(output,&serde_json::json!({"source":source,"curves":curves,"options":options}));
    }
    if let Some(path)=arg(&args,"--import-table"){
        let options=match arg(&args,"--import-config"){
            Some(path)=>serde_json::from_reader(std::fs::File::open(path)?)?,None=>Default::default(),
        };
        let document=vna_formats::external_import::load(PathBuf::from(path).as_path(),&options,&std::sync::atomic::AtomicBool::new(false))?;
        return emit(output,&serde_json::to_value(document)?);
    }
    if let Some(path)=arg(&args,"--export-workbook"){
        let tables:Vec<vna_formats::tables::Table>=serde_json::from_reader(std::fs::File::open(path)?)?;
        let destination=output.ok_or_else(||Error::Invalid("--export-workbook requires --output".into()))?;
        return vna_formats::tables::write_workbook(&destination,&tables);
    }
    if let Some(path)=arg(&args,"--modal-session-save") {
        let path = PathBuf::from(path);
        let target=output.ok_or_else(||Error::Invalid("--modal-session-save requires --output".into()))?;
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vnamodal")) {
            use vna_formats::modal::{self, AnalysisArchiveSource};
            let (document, datasets) = modal::load_for_analysis(&path, &Default::default())?;
            let sources = datasets.iter().filter_map(|source| Some(AnalysisArchiveSource {
                path: &source.path, dataset: &source.dataset, recorded: source.recorded.as_deref()?,
                readme: Some(&source.readme), notes: &source.notes,
            })).collect::<Vec<_>>();
            return modal::save_with_analysis(&target, &document, &sources);
        }
        let document=serde_json::from_reader(std::fs::File::open(path)?)?;
        return vna_formats::modal::save(&target,&document);
    }
    if let Some(path)=arg(&args,"--modal-candidates") {
        let request=serde_json::from_reader(std::fs::File::open(path)?)?;
        let result=vna_core::modal::candidates::execute(&request,&std::sync::atomic::AtomicBool::new(false),&mut|_,_|{})?;
        return emit(output,&serde_json::to_value(result)?);
    }
    if let Some(path)=arg(&args,"--modal-local") {
        let request:vna_core::modal::Request=serde_json::from_reader(std::fs::File::open(path)?)?;
        let target=arg(&args,"--frequency").ok_or_else(||Error::Invalid("--modal-local requires --frequency".into()))?
            .parse().map_err(|_|Error::Invalid("Invalid --frequency".into()))?;
        let input=vna_core::modal::prepare(&request.measurements,request.driving_index,&request.settings)?;
        let result=vna_core::modal::fit_local(&input,target,&std::sync::atomic::AtomicBool::new(false),&mut|_,_|{})?;
        return emit(output,&serde_json::to_value(result)?);
    }
    if let Some(path) = arg(&args, "--curve-operation") {
        let request = serde_json::from_reader(std::fs::File::open(path)?)?;
        return emit(output, &serde_json::to_value(vna_core::curves::execute(&request)?)?);
    }
    if let Some(path) = arg(&args, "--plot-interpolation") {
        let (data, grid, log_y) = serde_json::from_reader(std::fs::File::open(path)?)?;
        let curve = vna_core::resample::interpolate_plot(&data, grid, log_y)?;
        return emit(output, &serde_json::json!({ "curve": curve }));
    }
    if let Some(path) = arg(&args, "--workspace-batch") {
        let request = serde_json::from_reader(std::fs::File::open(path)?)?;
        return emit(output, &serde_json::to_value(vna_core::workspace::execute_batch(request)?)?);
    }
    if args.iter().any(|a| a == "--self-check") {
        let mut session = SessionConfig::default();
        session.acquisition.sample_rate = 4096.0; session.acquisition.frame_size = 2048;
        let mut backend = vna_daq::simulated::Simulated::new();
        use vna_daq::Backend;
        backend.configure(&session,None)?; backend.start()?;
        let stop = std::sync::atomic::AtomicBool::new(false);
        let first = backend.read(&stop)?.ok_or_else(|| Error::Invalid("No simulated frame".into()))?;
        backend.stop()?;
        let (_, psd) = vna_core::dsp::periodogram(&first.volts[0], first.sample_rate, Window::HannPeriodic, true)?;
        return emit(output, &serde_json::json!({"ok": true, "samples": first.volts[0].len(), "psd_bins": psd.len()}));
    }
    if let Some(backend_name) = arg(&args, "--capture") {
        let mut session = match arg(&args, "--session") {
            Some(path) => vna_formats::session::read_session(PathBuf::from(path).as_path())?,
            None => SessionConfig::default(),
        };
        let profile = arg(&args, "--profile");
        let device = arg(&args, "--device");
        let duration = arg(&args, "--seconds").and_then(|v| v.parse::<f64>().ok()).unwrap_or(1.0);
        if !duration.is_finite() || duration <= 0.0 || duration > 3600.0 { return Err(Error::Invalid("Capture duration must be 0..3600 seconds".into())); }
        let mut backend = vna_daq::create(&backend_name,profile.as_deref())?;
        let actual = backend.configure(&session,device.as_deref())?;
        session.acquisition.sample_rate = actual;
        let stop = std::sync::atomic::AtomicBool::new(false);
        backend.start()?;
        let mut frames = 0; let mut samples = 0; let started = Instant::now();
        let result: Result<()> = (|| {
            while started.elapsed() < Duration::from_secs_f64(duration) {
                if let Some(frame) = backend.read(&stop)? { frames += 1; samples += frame.validate()?; }
            }
            Ok(())
        })();
        let stop_started = Instant::now();
        let stopped = backend.stop();
        result?; stopped?;
        return emit(output, &serde_json::json!({"backend": backend_name, "actual_sample_rate": actual,
            "frames": frames, "samples_per_channel": samples, "elapsed_seconds": started.elapsed().as_secs_f64(),
            "stop_ms": stop_started.elapsed().as_secs_f64() * 1000.0, "stop_confirmed": true,
            "calibration_verified": false, "stream_continuity_verified": false}));
    }
    let window_size = arg(&args, "--size").map(|value| -> Result<(i32, i32)> {
        let (width, height) = value.split_once('x').ok_or_else(|| Error::Invalid("--size expects WIDTHxHEIGHT".into()))?;
        let width: i32 = width.parse().map_err(|_| Error::Invalid("Invalid window width".into()))?;
        let height: i32 = height.parse().map_err(|_| Error::Invalid("Invalid window height".into()))?;
        if !(960..=7680).contains(&width) || !(600..=4320).contains(&height) {
            return Err(Error::Invalid("Window size must be between 960x600 and 7680x4320".into()));
        }
        Ok((width, height))
    }).transpose()?;
    let startup_measurement_stdin = args.iter().any(|arg| arg == "--measurement-stdin");
    if startup_measurement_stdin && product != vna_ui::Product::Analysis {
        return Err(Error::Invalid("Only VIanalysis accepts a transferred measurement".into()));
    }
    if ["--open","--workspace","--offline-session"].iter().filter(|name|arg(&args,name).is_some()).count()
        + usize::from(startup_measurement_stdin) > 1 {
        return Err(Error::Invalid("Choose one startup data, workspace or offline acquisition session".into()));
    }
    if arg(&args,"--replay-file").is_some()&&arg(&args,"--offline-session").is_none(){
        return Err(Error::Invalid("--replay-file requires --offline-session".into()));
    }
    let startup_acquisition=arg(&args,"--offline-session").map(|path|->Result<_>{
        if product!=vna_ui::Product::Test{return Err(Error::Invalid("Offline acquisition startup is available in VNATest".into()));}
        Ok(vna_ui::StartupAcquisition{session:vna_formats::session::read_session(PathBuf::from(path).as_path())?,
            replay:arg(&args,"--replay-file").map(PathBuf::from)})
    }).transpose()?;
    let startup_path = arg(&args, "--open").map(PathBuf::from).or_else(|| match args.as_slice() {
        [path] if !path.starts_with('-') => Some(PathBuf::from(path)),
        _ => None,
    });
    launch(vna_ui::Options { product, smoke_ms: arg(&args,"--smoke-ms").and_then(|v|v.parse().ok()),
        window_size,startup_acquisition,startup_measurement_stdin,
        startup_path,workspace_path:arg(&args,"--workspace").map(PathBuf::from),
        report: arg(&args,"--report").map(PathBuf::from) })
}
fn reexport_vna(source: PathBuf, target: PathBuf) -> Result<()> {
    use vna_ui::runtime::{Request, Runtime, Snapshot};
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |ready: &dyn Fn(&Snapshot) -> bool| -> Result<Snapshot> {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let snapshot = runtime.snapshot();
            if !snapshot.busy {
                if let Some(error) = snapshot.error { return Err(Error::Invalid(error)); }
                if ready(&snapshot) { return Ok(snapshot); }
            }
            if Instant::now() >= deadline { return Err(Error::Invalid(format!("VNA 导出超时：{}", snapshot.status))); }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    runtime.request(Request::Load { path: source });
    let loaded = wait(&|snapshot| snapshot.dataset.is_some() || snapshot.imported.is_some()
        || snapshot.status.starts_with("模态会话") || snapshot.status.starts_with("分析工程"))?;
    if !loaded.datasets.iter().any(|entry| Some(entry.id) == loaded.active_dataset && entry.recorded_vna.is_some()) {
        return Err(Error::Invalid("VNA 转存需要含原始频谱存档的活动 VNA 数据集".into()));
    }
    runtime.request(Request::Save { path: target, vna_display: None, notes: None });
    wait(&|snapshot| snapshot.status.starts_with("已导出完整原始数据") || snapshot.status.starts_with("已导出 VNA 存档谱"))?;
    Ok(())
}

fn emit(output: Option<PathBuf>, value: &serde_json::Value) -> Result<()> {
    if let Some(path) = output {
        vna_formats::session::atomic_write(&path, |file| { serde_json::to_writer_pretty(file,value)?; Ok(()) })
    } else { println!("{}", serde_json::to_string_pretty(value)?); Ok(()) }
}
