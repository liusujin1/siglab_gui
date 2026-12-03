use crate::Product;
use std::{collections::{BTreeMap, HashSet, VecDeque}, path::{Path, PathBuf},
    process::{Child, ChildStdin, Command as ProcessCommand, Stdio},
    sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc, Mutex}, time::{Duration, Instant}};
use vna_core::{dsp::Processor, protocol::{self, Command, Device, Event},
    analysis::{self, AnalysisOptions, AnalysisResult},
    workspace::batch::BatchStep,
    trigger::TriggerBuffer, Dataset, Error, Frame, Measurement, Result, SessionConfig};
use vna_formats::{external_import::AnalysisKind, project::{ProjectImport, TableEntry, MAX_DATA_SOURCES, MAX_STANDALONE_TABLE_CELLS}, recording::RecordingWriter};
#[path = "project_runtime.rs"]
mod project;
#[path = "analysis_transfer.rs"]
mod analysis_transfer;
#[path = "selected_transfer.rs"]
mod selected_transfer;
pub use selected_transfer::{SelectedTransferInput, SelectedTransferSpectrum};
pub(crate) use selected_transfer::{workspace_pair_coherence, workspace_time_transfer};
#[path = "source_refresh.rs"]
mod source_refresh;
#[path = "load_results.rs"]
mod load_results;
pub use load_results::{LoadOutcome, LoadReport};
#[path = "mimo_dataset.rs"]
mod mimo_dataset;
#[path = "modal_session_runtime.rs"]
mod modal_session;
#[path = "average_progress.rs"]
mod average_progress;
pub use average_progress::{AveragePhase, AverageProgress};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode { Instant, Average, Record }
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum PlotSlot{Upper,Lower,Third}
impl PlotSlot {
    pub const ALL: [Self; 3] = [Self::Upper, Self::Lower, Self::Third];
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DatasetCurveSource {
    Analyzed { channel: usize, trace: vna_core::traces::TraceKind },
    Archived { id: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspacePowerSource {
    CurrentResult(u64),
    HeldResult(usize),
    Dataset { id: u64, channel: usize },
    Workspace(u64),
}

pub enum WorkspaceRequest{
    AddAnalysis{channel:usize,trace:vna_core::traces::TraceKind},
    AddDatasetCurve { dataset: u64, source: DatasetCurveSource },
    SelectDerivationSource {
        source: crate::workspace_input::DerivationSource,
        ready: mpsc::Sender<(u64, u64)>,
    },
    AddCurves(Vec<vna_core::workspace::WorkspaceCurve>),
    Execute(vna_core::workspace::Command),
    OperatePower {
        sources: [WorkspacePowerSource; 2],
        current_results: Vec<(WorkspacePowerSource, vna_core::workspace::WorkspaceCurve)>,
        display: crate::mimo_display::MimoDisplay,
        operation: vna_core::workspace::power_operation::Operation,
        name: String,
        committed: mpsc::Sender<u64>,
    },
    RunBatch(vna_core::workspace::BatchDerivation<vna_core::workspace::DerivationTarget>),
    RunBatchWithSettings {
        batch: vna_core::workspace::BatchDerivation<vna_core::workspace::DerivationTarget>,
        settings: crate::workspace_input::BatchSettings,
    },
    EditDbProfile {
        id: u64,
        control: Option<vna_core::ground::RealCurve>,
        expected: Arc<vna_core::workspace::Document>,
        committed: mpsc::Sender<()>,
    },
    Open{path:PathBuf},
    OpenRecipe { path: PathBuf },
    Save{path:PathBuf},
    ImportCurve{path:PathBuf},
    ExportCurve{id:u64,path:PathBuf},
    ExportCurves{ids:Vec<u64>,directory:PathBuf},
    Plot{ids:Vec<u64>,slot:PlotSlot},
    ClearPlot{slot:PlotSlot},
}
pub enum MimoRequest {
    Estimate { inputs:Vec<usize>, outputs:Vec<usize>, options:vna_core::mimo::EstimateOptions },
    Assemble {
        title: String, input_units: Vec<String>, output_units: Vec<String>,
        ids: Vec<u64>, path: vna_core::curves::Direction, options: vna_core::mimo::EstimateOptions,
    },
    AssembleAndEvaluate {
        assembly: MimoAssembly, target: MimoTarget, direction: vna_core::coupling::Direction, floor: f64,
    },
    Evaluate { target:MimoTarget, direction:vna_core::coupling::Direction, floor:f64 },
    Synthesize { group: vna_core::coupling::MatrixGroup, sample_rate: f64, count: usize, seed: u64 },
    Open { path:PathBuf },
    Save { path:PathBuf },
    SaveResult { path:PathBuf },
    ExportPsd {
        path: PathBuf, group: vna_core::coupling::MatrixGroup, axis: usize,
        display: crate::mimo_display::MimoDisplay,
    },
}
pub struct MimoAssembly {
    pub title: String,
    pub input_units: Vec<String>,
    pub output_units: Vec<String>,
    pub ids: Vec<u64>,
    pub path: vna_core::curves::Direction,
    pub options: vna_core::mimo::EstimateOptions,
}

impl MimoAssembly {
    fn build(
        self, workspace: &vna_core::workspace::Workspace, cancel: &AtomicBool,
        progress: &mut impl FnMut(usize, usize),
    ) -> Result<vna_core::coupling::Model> {
        let curves = self.ids.iter().map(|id| workspace.curve(*id)).collect::<Result<Vec<_>>>()?;
        vna_core::coupling::from_transfer_curves(
            self.title, self.input_units, self.output_units, &curves, self.path, self.options, cancel, progress,
        )
    }
}

pub enum MimoTarget {
    Channels(Vec<usize>),
    Psd(Vec<MimoPsdSource>),
    ImportedPsd { sources: Vec<MimoPsdSource>, settings: MimoDatasetPsd },
    ArchivedChannels(Vec<usize>),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MimoPsdSource {
    Workspace(u64),
    Dataset { id: u64, channel: usize },
    Vc(vna_core::vc::Level),
}
#[derive(Clone)]
pub struct MimoDatasetPsd {
    pub scale: f64,
    pub from_time: bool,
    pub block_size: usize,
    pub filter: vna_core::filter::FilterConfig,
    pub time_window_seconds: Option<[Option<f64>; 2]>,
}
impl MimoTarget {
    pub fn workspace_psd(ids: Vec<u64>) -> Self {
        Self::Psd(ids.into_iter().map(MimoPsdSource::Workspace).collect())
    }
}

pub fn mimo_dataset_psd_unit(
    snapshot: &Snapshot, entry: &DatasetEntry, channel: usize, model_unit: &str, from_time: bool,
) -> Option<String> {
    let unit = mimo_dataset::source_unit(snapshot, entry, channel, from_time)?;
    mimo_dataset::matches_unit(&unit, model_unit).then_some(unit)
}
#[derive(Clone)]
pub struct LogPlot {
    pub source:String,
    pub options:vna_core::logs::Options,
    pub curves:Vec<vna_core::workspace::WorkspaceCurve>,
}
#[derive(Clone)]
pub struct DatasetEntry {
    pub id:u64,
    pub source:PathBuf,
    pub dataset:Arc<Dataset>,
    pub options: AnalysisOptions,
    pub analysis:Option<Arc<AnalysisResult>>,
    pub frame:Option<Arc<Frame>>,
    pub measurement:Option<Arc<Measurement>>,
    pub session:SessionConfig,
    pub imported:Option<Arc<vna_formats::external_import::Imported>>,
    pub notes:String,
    pub readme: Option<Arc<vna_formats::text::ConditionReadme>>,
    pub attached_lower:Vec<u64>,
    pub vna_curves: Vec<u64>,
    pub archived_spectra: Vec<u64>,
    pub source_curve_ids: Vec<u64>,
    pub recorded_vna: Option<Arc<vna_formats::recorded_vna::RecordedSpectra>>,
}
type CurveAttachment<'a> = (&'a Arc<Mutex<vna_core::workspace::Workspace>>,
    Vec<vna_core::workspace::WorkspaceCurve>, Option<Arc<vna_formats::recorded_vna::RecordedSpectra>>);

impl DatasetEntry {
    pub fn has_partial_recording(&self) -> bool {
        self.dataset.metadata.contains_key("recording_source")
            && self.dataset.metadata.get("partial_preview").and_then(serde_json::Value::as_bool) == Some(true)
    }

    pub fn requires_recording_spectra(&self, options: &AnalysisOptions) -> bool {
        self.has_partial_recording() && long_recording_selection(&self.dataset, options)
    }

    pub fn needs_recording_spectra(&self, options: &AnalysisOptions) -> bool {
        self.requires_recording_spectra(options)
            && !self.analysis.as_ref().is_some_and(|result| {
                result.recording_spectrum.is_some() && result.options == *options
            })
    }

    pub fn archived_channels(&self) -> &[String] {
        self.recorded_vna.as_ref().map_or(&self.dataset.channel_names, |archive| archive.channel_names())
    }

    pub fn archived_channel_number(&self, index: usize) -> Option<usize> {
        match &self.recorded_vna {
            Some(archive) => archive.channel_number(index),
            None => (index < self.dataset.channel_names.len()).then(|| index + 1),
        }
    }

    pub fn channel_label<'a>(&'a self, name: &'a str) -> &'a str {
        self.session.ai_channels.iter().find(|channel| channel.name == name)
            .map_or(name, vna_core::ChannelConfig::display_name)
    }

    pub fn owns_archive_curve(&self, curve: &vna_core::workspace::WorkspaceCurve) -> bool {
        self.vna_curves.contains(&curve.id) || self.archived_spectra.contains(&curve.id)
            || self.source_curve_ids.contains(&curve.id)
                && curve.provenance.metadata.contains_key("source_response_number")
    }
}

fn long_recording_selection(dataset: &Dataset, options: &AnalysisOptions) -> bool {
    options.time_window_seconds.map_or(true, |seconds| {
        if options.uses_full_recording() { return true; }
        vna_formats::recording::sample_range_from_seconds(dataset, seconds).ok().is_some_and(|range| {
            let count = range.end.saturating_sub(range.start);
            count > 1_048_576 || count.saturating_mul(dataset.channel_names.len() as u64) > 8_000_000
        })
    })
}
#[derive(Clone)]
pub struct BatchRow {
    pub label: String,
    pub status: BatchStep,
}

#[derive(Clone)]
pub struct BatchReport {
    pub rows: Vec<BatchRow>,
    pub finished: bool,
    pub cancel_requested: bool,
}

impl BatchReport {
    pub fn can_cancel(&self) -> bool {
        self.rows.len() > 1 && !self.finished && !self.cancel_requested
            && self.rows.iter().any(|row| row.status == BatchStep::Waiting)
    }

    fn summary(&self) -> String {
        let finished = self.rows.iter().filter(|row| matches!(row.status, BatchStep::Complete | BatchStep::Warning(_))).count();
        let failed = self.rows.iter().filter(|row| matches!(row.status, BatchStep::Failed(_))).count();
        let cancelled = self.rows.iter().filter(|row| row.status == BatchStep::Cancelled).count();
        format!("换算结束 · 完成 {finished} · 失败 {failed} · 取消 {cancelled}")
    }
}

#[derive(Clone)]
struct HardwareTarget {
    backend: String,
    device: String,
}

impl HardwareTarget {
    fn new(backend: &str, device: Option<&str>) -> Option<Self> {
        matches!(backend, "ni" | "usb" | "netdaq").then(|| Self {
            backend: backend.into(),
            device: device.unwrap_or_default().trim().into(),
        })
    }
}

#[derive(Clone)]
pub struct Snapshot {
    analysis_three_plots: bool,
    pub session: SessionConfig,
    pub channels: Vec<String>,
    pub time: Arc<Vec<Vec<f64>>>,
    pub measurement: Option<Arc<Measurement>>,
    pub frame: Option<Arc<Frame>>,
    pub dataset: Option<Arc<Dataset>>,
    pub datasets:Vec<DatasetEntry>,
    pub analysis_delete_revision: u64,
    pub load_report: Option<Arc<LoadReport>>,
    pub active_dataset:Option<u64>,
    pub tables: Vec<TableEntry>,
    pub active_table: Option<u64>,
    pub project_display:Option<Arc<vna_formats::project::Display>>,
    pub project_modal_draft: Option<Arc<vna_formats::project::ModalDraft>>,
    next_dataset_id:u64,
    next_table_id: u64,
    pub analysis: Option<Arc<AnalysisResult>>,
    selected_transfer: Option<Arc<selected_transfer::SelectedTransfer>>,
    pub imported:Option<Arc<vna_formats::external_import::Imported>>,
    pub import_preview:Option<Arc<vna_formats::tables::Table>>,
    pub import_preview_source:Option<PathBuf>,
    pub import_sheets:Vec<String>,
    pub workspace:Arc<vna_core::workspace::Document>,
    pub workspace_generation: u64,
    pub workspace_can_undo:bool,
    pub workspace_can_redo:bool,
    pub last_derivation_ids: Vec<u64>,
    pub derivation_report: Option<Arc<BatchReport>>,
    calculated_batch: Option<Arc<crate::workspace_export::CalculatedBatch>>,
    pub derivation_psd: Arc<std::collections::BTreeMap<u64, vna_core::workspace::DerivationPsdBasis>>,
    pub workspace_result_plot: Option<Arc<crate::workspace_display::Preview>>,
    pub restored_derivation_recipe: Option<Arc<vna_formats::workspace::DerivationRecipe>>,
    pub workspace_upper:Vec<u64>,
    pub workspace_lower:Vec<u64>,
    pub workspace_third:Vec<u64>,
    pub log_upper:Option<Arc<LogPlot>>,
    pub log_lower:Option<Arc<LogPlot>>,
    pub log_third:Option<Arc<LogPlot>>,
    pub log_page: Option<Arc<crate::host_logs::Plot>>,
    pub mimo_model:Option<Arc<vna_core::coupling::Model>>,
    pub mimo_result:Option<Arc<vna_core::coupling::Evaluation>>,
    pub mimo_plot:Option<Arc<crate::mimo_display::PlotData>>,
    pub foundation_report: Option<Arc<crate::foundation::Report>>,
    pub modal_input:Option<Arc<vna_core::modal::Input>>,
    pub modal_result:Option<Arc<vna_core::modal::Identification>>,
    pub modal_candidates:Option<Arc<vna_core::modal::candidates::SearchResult>>,
    pub modal_local_input:Option<Arc<vna_core::modal::Input>>,
    pub modal_local:Option<Arc<vna_core::modal::LocalPreview>>,
    pub modal_document:Option<Arc<vna_formats::modal::Document>>,
    pub devices: Vec<Device>,
    pub device_query_revision: u64,
    pub netdaq_probe: Option<Arc<protocol::NetDaqProbe>>,
    pub usb_probe: Option<Arc<protocol::UsbProbe>>,
    pub detected_hardware: Option<Arc<[Device]>>,
    last_hardware_connection: Option<(HardwareTarget, bool)>,
    pub hardware_stop_uncertain: bool,
    pub backend: String,
    pub restored_acquisition_default: Option<Arc<crate::acquisition_defaults::Settings>>,
    pub acquisition_import_notices: Vec<String>,
    pub status: String,
    pub error: Option<String>,
    pub error_revision: u64,
    pub running: bool,
    pub busy: bool,
    pub acquisition_can_stop: bool,
    pub average_count: usize,
    pub average_progress: Option<AverageProgress>,
    pub trigger:Option<vna_core::trigger::Report>,
    pub impact:Option<Arc<vna_core::impact::Report>>,
    pub first_hit:Option<vna_core::impact::FirstHit>,
    pub acquisition_quality: Option<Arc<vna_core::quality::Report>>,
    pub samples: u64,
    pub elapsed_seconds: f64,
    pub dsp_ms: f64,
    pub notes: String,
    pub readme: Option<Arc<vna_formats::text::ConditionReadme>>,
    test_notes_edited: bool,
    pub test_condition_file: Option<PathBuf>,
    pub test_configuration_display: Option<Arc<vna_formats::legacy_vna::LegacyDisplay>>,
    pub test_measurement_configuration: Option<Arc<SessionConfig>>,
    pub source_path: Option<PathBuf>,
    pub revision: u64,
    waker: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
}
impl Snapshot {
    fn notify(&self) {
        let cb = self.waker.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(wake) = cb {
            wake();
        }
    }
}
impl Default for Snapshot {
    fn default() -> Self {
        Self { analysis_three_plots: false, session: SessionConfig::default(), channels: vec![], time: Arc::default(),
            measurement: None, frame: None, dataset: None,datasets:vec![],analysis_delete_revision:0,load_report:None,active_dataset:None,project_display:None,
            project_modal_draft: None, next_dataset_id:1,
            tables: Vec::new(), active_table: None, next_table_id: 1,
            analysis: None, selected_transfer: None, imported:None,
            import_preview:None,import_preview_source:None,import_sheets:vec![],
            workspace:Arc::new(vna_core::workspace::Document::default()),workspace_can_undo:false,workspace_can_redo:false,
            workspace_generation: 0,
            last_derivation_ids: Vec::new(), derivation_report: None, calculated_batch: None,
            derivation_psd: Default::default(), workspace_result_plot: None,
            restored_derivation_recipe: None,
            workspace_upper:vec![],workspace_lower:vec![],workspace_third:vec![],
            log_upper:None,log_lower:None,log_third:None,log_page:None,
            mimo_model:None,mimo_result:None,mimo_plot:None,modal_input:None,modal_result:None,
            foundation_report:None,
            modal_candidates:None,modal_local_input:None,modal_local:None,modal_document:None,
            devices: vec![], device_query_revision: 0, netdaq_probe: None, usb_probe: None,
            detected_hardware: None, last_hardware_connection: None,
            hardware_stop_uncertain: false, backend: "simulated".into(), restored_acquisition_default: None,
            acquisition_import_notices: Vec::new(),
            status: "就绪".into(), error: None, error_revision: 0, running: false, busy: false, acquisition_can_stop: false, average_count: 0,
            average_progress: None,
            trigger:None,impact:None,first_hit:None,acquisition_quality:None,
            samples: 0, elapsed_seconds: 0.0, dsp_ms: 0.0, notes: String::new(), readme: None,
            test_notes_edited: false, test_condition_file: None, test_configuration_display: None,
            test_measurement_configuration: None,
            source_path: None, revision: 0, waker: Arc::default() }
    }
}

type PlotAssignments = ([Vec<u64>; 3], [Option<Arc<LogPlot>>; 3]);

impl Snapshot {
    pub fn fresh_derivation(&self) -> Option<&vna_core::workspace::BatchDerivation> {
        self.calculated_batch.as_ref()?.current(self)
    }

    pub fn fresh_derivation_targets(&self) -> Option<&[vna_core::workspace::DerivationTarget]> {
        let batch = self.calculated_batch.as_ref()?;
        batch.current(self)?;
        batch.selected()
    }

    pub fn fresh_derivation_settings(&self) -> Option<&crate::workspace_input::BatchSettings> {
        let batch = self.calculated_batch.as_ref()?;
        batch.current(self)?;
        batch.settings()
    }

    pub fn plot_curves(&self, slot: PlotSlot) -> &Vec<u64> {
        match slot {
            PlotSlot::Upper => &self.workspace_upper,
            PlotSlot::Lower => &self.workspace_lower,
            PlotSlot::Third => &self.workspace_third,
        }
    }

    pub fn plot_log(&self, slot: PlotSlot) -> Option<&Arc<LogPlot>> {
        match slot {
            PlotSlot::Upper => &self.log_upper,
            PlotSlot::Lower => &self.log_lower,
            PlotSlot::Third => &self.log_third,
        }.as_ref()
    }

    fn set_workspace_plot(&mut self, slot: PlotSlot, ids: Vec<u64>) {
        let (selected, log) = match slot {
            PlotSlot::Upper => (&mut self.workspace_upper, &mut self.log_upper),
            PlotSlot::Lower => (&mut self.workspace_lower, &mut self.log_lower),
            PlotSlot::Third => (&mut self.workspace_third, &mut self.log_third),
        };
        *selected = ids;
        *log = None;
    }

    fn clear_plot_assignments(&mut self) {
        self.restore_plot_assignments(Default::default());
    }

    fn take_plot_assignments(&mut self) -> PlotAssignments {
        use std::mem::take;
        ([take(&mut self.workspace_upper), take(&mut self.workspace_lower), take(&mut self.workspace_third)],
         [self.log_upper.take(), self.log_lower.take(), self.log_third.take()])
    }

    fn restore_plot_assignments(&mut self, (curves, logs): PlotAssignments) {
        [self.workspace_upper, self.workspace_lower, self.workspace_third] = curves;
        [self.log_upper, self.log_lower, self.log_third] = logs;
    }
    pub fn hardware_connection(&self, backend: &str, device: &str) -> Option<bool> {
        if !matches!(backend, "ni" | "usb" | "netdaq") {
            return None;
        }
        let device = device.trim();
        if let Some((last, connected)) = &self.last_hardware_connection {
            if last.backend == backend && last.device == device {
                return Some(*connected);
            }
        }
        if backend == "netdaq" || (self.devices.is_empty() && self.detected_hardware.is_none()) {
            return None;
        }
        Some(self.devices.iter().any(|item| {
            item.backend == backend && (device.is_empty() || item.name == device)
        }))
    }
}
pub enum Request {
    Start { session: SessionConfig, backend: String, device: Option<String>, profile: Option<String>,
        mode: Mode, record_directory: Option<PathBuf> },
    Stop,
    Arm,
    SetRollingPreview(bool),
    ConfigureSession { session:SessionConfig },
    ClearUsbDcBaselines,
    SaveConfiguration { path:PathBuf, session:SessionConfig },
    SaveAcquisitionDefault { directory: PathBuf, settings: crate::acquisition_defaults::Settings },
    LoadAcquisitionDefault { directory: PathBuf, backend: Option<String>, quiet: bool },
    ImportLegacyAcquisitionDefault { path: PathBuf, backend: String, device: String },
    ExportImpacts { path:PathBuf },
    Probe,
    DiscoverHardware,
    ProbeNetDaq { device: String, channels: Vec<u8> },
    ProbeUsb { index: u8, channels: Vec<u8>, timeout_ms: u16 },
    Load { path: PathBuf },
    ReceiveAnalysis,
    OpenInAnalysis { display: vna_formats::project::Display, notes: String },
    LoadMany { paths: Vec<PathBuf> },
    LoadAnalysisFiles { paths: Vec<PathBuf>, kind: AnalysisKind },
    LoadHostFiles { paths: Vec<PathBuf> },
    LoadModalFiles { files: crate::modal_inputs::FilesToLoad },
    SelectDataset {id:u64},
    RemoveDataset {id:u64},
    DeleteAnalysisSources { datasets: Vec<u64>, tables: Vec<u64> },
    SelectTable { id: u64 },
    RemoveTable { id: u64 },
    CloseDataSources,
    RefreshDataSources,
    Import {path:PathBuf,options:vna_formats::external_import::Options},
    AdjustSdm {id:u64,sampling:vna_formats::sdm::Sampling},
    InspectImport {path:PathBuf,sheet:Option<String>},
    ExportImportedTable {path:PathBuf},
    LoadSession { path: PathBuf },
    Analyze { options: AnalysisOptions },
    AnalyzeSelection { jobs: Vec<(u64, AnalysisOptions)> },
    CalculateSelectedTransfer { input: SelectedTransferInput },
    EditAnalysisChannel { id: u64, channel: String, alias: String, options: Option<AnalysisOptions> },
    ApplyIdeFactors { ids: Vec<u64>, factors: [Option<f64>; 4] },
    Save { path: PathBuf, vna_display: Option<vna_formats::legacy_vna::LegacyDisplay>, notes: Option<String> },
    SaveTestConfiguration {
        path: PathBuf,
        session: SessionConfig,
        vna_display: Option<vna_formats::legacy_vna::LegacyDisplay>,
        notes: Option<String>,
        readme: Option<(vna_formats::text::ReadmeEditor, String, String)>,
    },
    ExportTestMeasurement { path: PathBuf },
    SaveTestWithReadme {
        path: PathBuf,
        vna_display: Option<vna_formats::legacy_vna::LegacyDisplay>,
        notes: Option<String>,
        fallback_notes: String,
        editor: vna_formats::text::ReadmeEditor,
        text: String,
    },
    SaveProject { path: PathBuf, display: vna_formats::project::Display, modal_draft: Option<Arc<vna_formats::project::ModalDraft>> },
    SetNotes { notes: String },
    WriteTestCondition { vna: PathBuf, editor: vna_formats::text::ReadmeEditor, text: String, notes: String, edited: bool },
    ApplyTestReadme { vna: PathBuf, readme: vna_formats::text::ConditionReadme },
    Workspace(WorkspaceRequest),
    CancelDerivationBatch,
    PreviewWorkspaceResult {
        expected: Arc<vna_core::workspace::Document>,
        ids: Vec<u64>,
        options: crate::workspace_display::Options,
    },
    PreviewVisiblePsdTime {
        curves: Vec<crate::workspace_display::VisiblePsd>,
        ready: mpsc::Sender<Option<crate::workspace_display::Preview>>,
    },
    PrepareDerivationExport {
        expected: Arc<vna_core::workspace::Document>,
        mode: vna_core::workspace::PsdResult,
        template: String,
        interpolation: vna_core::resample::InterpolationDefaults,
        ready: mpsc::Sender<crate::workspace_export::Prepared>,
    },
    ExportDerivation {
        directory: PathBuf,
        prepared: crate::workspace_export::Prepared,
    },
    PlotLog {source:String,options:vna_core::logs::Options,slot:PlotSlot},
    PlotLogPage { selections: Vec<crate::host_logs::Selection>, files: Vec<String>, hold: bool },
    CloseHostFiles { tables: Vec<u64>, datasets: Vec<u64>, clear_plot: bool },
    Mimo(MimoRequest),
    PreviewMimo {
        expected: Arc<vna_core::coupling::Evaluation>,
        options: crate::mimo_display::PlotOptions,
    },
    ExportMimoPlot { path: PathBuf, plot: Arc<crate::mimo_display::PlotData> },
    Foundation(crate::foundation::Selection),
    BackgroundFoundation(crate::foundation::Selection),
    LoadRecordingRange { path:PathBuf, start:u64, end:u64 },
    ExportRecording { source:PathBuf, target:PathBuf, range: Option<std::ops::Range<u64>> },
    Modal { request:vna_core::modal::Request },
    RemoveModalModes { request: vna_core::modal::Request, expected: Arc<vna_core::modal::Identification>, rows: Vec<usize> },
    ModalCandidates { request:vna_core::modal::candidates::Request },
    BackgroundModalCandidates { request:vna_core::modal::candidates::Request },
    ModalLocal { request:vna_core::modal::Request, frequency:f64 },
    LoadModalSession { path: PathBuf, previous_dataset_ids: Vec<u64> },
    SaveModalSession {
        path: PathBuf,
        draft: vna_formats::project::ModalDraft,
        lines: Vec<[String; 2]>,
        source_paths: Vec<String>,
    },
    ExportModalShape {
        path: PathBuf,
        scene: crate::ModalShapeScene,
        phase: f64,
        gif_frames: Option<usize>,
    },
    SaveModalResult { path:PathBuf },
    ExportModalCandidates { path: PathBuf, request: vna_core::modal::candidates::Request },
    ExportModalReconstruction {
        path: PathBuf,
        channel: usize,
        quantity: vna_formats::modal::ResponseQuantity,
        expected: Arc<vna_core::modal::Identification>,
    },
    Shutdown,
}

pub struct Runtime {
    sender: mpsc::Sender<Request>,
    snapshot: Arc<Mutex<Snapshot>>,
    controller: std::thread::JoinHandle<()>,
}
#[derive(Clone)]
pub struct Client{
    sender:mpsc::Sender<Request>,
    snapshot:Arc<Mutex<Snapshot>>,
}
impl Client{
    pub fn request(&self,request:Request){let _=self.sender.send(request);}
    pub fn snapshot(&self)->Snapshot{self.snapshot.lock().unwrap_or_else(|e|e.into_inner()).clone()}
}
impl Runtime {
    pub fn start(product: Product) -> Self {
        Self::with_host_executable(product,None)
    }
    /// Select an isolated native host for embedding and process integration tests.
    /// Production windows use their own executable through `start`.
    pub fn with_host_executable(product:Product,host_executable:Option<PathBuf>)->Self{
        Self::launch(product, host_executable, false)
    }
    pub fn start_three_plot_analysis() -> Self {
        Self::launch(Product::Analysis, None, true)
    }
    fn launch(product: Product, host_executable: Option<PathBuf>, analysis_three_plots: bool) -> Self {
        let (sender, requests) = mpsc::channel();
        let snapshot = Arc::new(Mutex::new(Snapshot { analysis_three_plots, ..Default::default() }));
        let state = snapshot.clone();
        let controller = std::thread::spawn(move || controller(product, requests, state, host_executable));
        Self { sender, snapshot, controller }
    }
    pub fn request(&self, request: Request) { let _ = self.sender.send(request); }
    pub fn revision(&self) -> u64 { self.snapshot.lock().unwrap_or_else(|e| e.into_inner()).revision }
    pub fn snapshot(&self) -> Snapshot { self.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone() }
    pub fn set_repaint_callback(&self, wake: impl Fn() + Send + Sync + 'static) {
        let state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        *state.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(wake));
    }
    pub fn client(&self)->Client{Client{sender:self.sender.clone(),snapshot:self.snapshot.clone()}}
    pub fn shutdown_finished(&self) -> bool { self.controller.is_finished() }
}
impl Drop for Runtime { fn drop(&mut self) { let _ = self.sender.send(Request::Shutdown); } }

enum HostMessage { Event(Event), Frame(Frame), Error(String) }
struct Host {
    process: Child,
    input: ChildStdin,
    output: mpsc::Receiver<HostMessage>,
    closing: Option<Instant>,
    hardware: Option<HardwareTarget>,
}
impl Host {
    fn spawn(executable: Option<&Path>, hardware: Option<HardwareTarget>) -> Result<Self> {
        use std::os::windows::process::CommandExt;
        let executable=match executable{Some(path)=>path.to_path_buf(),None=>std::env::current_exe()?};
        if !executable.is_absolute(){return Err(Error::Invalid("采集宿主必须为原生程序的绝对路径".into()));}
        let mut child = ProcessCommand::new(executable)
            .arg("--daq-host").creation_flags(0x08000000)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let input = child.stdin.take().ok_or_else(|| Error::Backend("Missing acquisition control pipe".into()))?;
        let mut output = child.stdout.take().ok_or_else(|| Error::Backend("Missing acquisition data pipe".into()))?;
        let (sender, receiver) = mpsc::sync_channel(8);
        std::thread::spawn(move || loop {
            let item = match protocol::read_message::<Event>(&mut output) {
                Ok(Event::Data) => match protocol::read_frame(&mut output) {
                    Ok(frame) => HostMessage::Frame(frame),
                    Err(error) => { let _ = sender.send(HostMessage::Error(error.to_string())); break; }
                },
                Ok(event) => HostMessage::Event(event),
                Err(error) => { let _ = sender.send(HostMessage::Error(error.to_string())); break; }
            };
            let closed=matches!(&item,HostMessage::Event(Event::Closed));
            if sender.send(item).is_err()||closed { break; }
        });
        Ok(Self { process: child, input, output: receiver, closing: None, hardware })
    }
    fn observe_connection(&self, view: &mut Snapshot, connected: bool) {
        if let Some(target) = &self.hardware {
            view.last_hardware_connection = Some((target.clone(), connected));
        }
    }
    fn send(&mut self, command: &Command) -> Result<()> { protocol::write_message(&mut self.input, command) }
    fn close(&mut self) -> Result<()> {
        if self.closing.is_none() {
            self.send(&Command::RequestStop)?;
            self.send(&Command::Close)?;
            self.closing = Some(Instant::now());
        }
        Ok(())
    }
}

// This child only enumerates devices. It never configures or starts acquisition.
struct HardwareDiscovery {
    host: Host,
    deadline: Instant,
    devices: Vec<Device>,
}

impl HardwareDiscovery {
    fn start(executable: Option<&Path>) -> Result<Self> {
        Ok(Self {
            deadline: Instant::now() + Duration::from_secs(4),
            host: Host::spawn(executable, None)?,
            devices: Vec::new(),
        })
    }

    fn poll(&mut self) -> Option<Vec<Device>> {
        while let Ok(message) = self.host.output.try_recv() {
            match message {
                HostMessage::Event(Event::Ready) => {
                    if self.host.send(&Command::DiscoverHardware).is_err() { break; }
                }
                HostMessage::Event(Event::UsbCandidates { devices }) => self.devices = devices,
                HostMessage::Event(Event::Devices { devices }) => {
                    self.devices.extend(devices);
                    return Some(std::mem::take(&mut self.devices));
                }
                HostMessage::Error(_) | HostMessage::Event(Event::Error { .. }) => {
                    return Some(std::mem::take(&mut self.devices));
                }
                _ => {}
            }
        }
        (Instant::now() >= self.deadline).then(|| std::mem::take(&mut self.devices))
    }
}

impl Drop for HardwareDiscovery {
    fn drop(&mut self) {
        // A hung discovery can be discarded without touching the acquisition host.
        if !matches!(self.host.process.try_wait(), Ok(Some(_))) {
            if self.host.process.kill().is_ok() {
                let _ = self.host.process.wait();
            }
        }
    }
}

struct Processing {
    session: SessionConfig,
    processor: vna_core::impact::AcquisitionProcessor,
    trigger: TriggerBuffer,
    ring: Vec<VecDeque<f64>>,
    mode: Mode,
    recorder: Option<RecordingWriter>,
    record_directory: Option<PathBuf>,
    started: Instant,
    samples: u64,
    quality: vna_core::quality::Statistics,
    dc_stream: Option<vna_core::dc_stream::DcStream>,
    average_complete: bool,
    finished: bool,
}
impl Processing {
    fn new(session: SessionConfig, mode: Mode, directory: Option<PathBuf>, backend: String) -> Result<Self> {
        let enabled: Vec<_> = session.ai_channels.iter().filter(|c| c.enabled).collect();
        let source=session.acquisition.trigger.source.rsplit('/').next().unwrap_or("");
        let reference = enabled.iter().position(|c| c.name.rsplit('/').next()==Some(source)).unwrap_or(0);
        let mut trigger=TriggerBuffer::new(session.acquisition.trigger.clone(),enabled.len(),session.acquisition.frame_size,reference)?;
        trigger.set_overlap(session.acquisition.overlap_percent)?;
        Ok(Self {
            processor: vna_core::impact::AcquisitionProcessor::new(session.clone(), mode == Mode::Average)?,
            trigger,
            quality: vna_core::quality::Statistics::new(backend, &session.ai_channels),
            ring: vec![VecDeque::new(); enabled.len()], session, mode, average_complete: false, finished: false,
            recorder: None, record_directory: directory, started: Instant::now(), samples: 0, dc_stream: None,
        })
    }
    fn configure_source(&mut self, rate: f64, replay_channels: Option<Vec<vna_core::ChannelConfig>>) -> Result<()> {
        let mut session = self.session.clone();
        session.acquisition.sample_rate = rate;
        if let Some(mut channels) = replay_channels {
            let first = channels.first().ok_or_else(|| Error::Invalid("回放源缺少通道".into()))?.name.clone();
            let config = &mut session.acquisition;
            if !channels.iter().any(|channel| channel.name == config.reference_channel) {
                config.reference_channel = first;
            }
            config.response_channels.retain(|name| channels.iter().any(|channel| &channel.name == name));
            for channel in &mut channels {
                if let Some(configured) = session.ai_channels.iter().find(|configured| {
                    configured.name == channel.name && (configured.dc_removal_configured || configured.dc_removal_enabled)
                }) {
                    channel.dc_removal_enabled = configured.dc_removal_enabled;
                    channel.dc_removal_cutoff_hz = configured.dc_removal_cutoff_hz;
                    channel.dc_removal_configured = configured.dc_removal_configured;
                }
                channel.enabled = true;
                channel.is_reference = channel.name == config.reference_channel;
            }
            session.ai_channels = channels;
            session = vna_core::impact::prepare_session(session, self.mode == Mode::Average)?;
        }
        *self = Self::new(session, self.mode, self.record_directory.clone(), self.quality.backend().into())?;
        Ok(())
    }
    fn consume(&mut self, mut frame: Frame, state: &Arc<Mutex<Snapshot>>,
        baselines: &mut vna_core::dc_baselines::Memory, rolling_preview: bool) -> Result<bool> {
        if self.average_complete || self.finished { return Ok(false); }
        let started = Instant::now();
        frame.validate()?;
        if frame.sample_rate != self.session.acquisition.sample_rate {
            return Err(Error::Invalid(format!("采集帧采样率不一致：预期 {} Hz，收到 {} Hz",
                self.session.acquisition.sample_rate, frame.sample_rate)));
        }
        if frame.volts.len() != self.ring.len() { return Err(Error::Invalid("Device channel count changed".into())); }
        let usb = self.quality.backend() == "usb";
        if self.dc_stream.is_none() {
            let live = usb.then(|| baselines.begin(&frame));
            self.dc_stream = Some(vna_core::dc_stream::DcStream::open(
                &self.session.ai_channels, &frame, live.as_ref())?);
        }
        if usb {
            baselines.observe(&frame, vna_core::dc_baselines::packet_zero_prefix(&frame));
            frame.metadata.remove("usb_dc_identities");
        }
        self.quality.add(&frame);
        let corrected = self.dc_stream.as_mut().unwrap().apply(&frame)?;
        if let Some(corrected) = &corrected { self.quality.add_processed(corrected); }
        if self.mode == Mode::Record {
            if self.recorder.is_none() {
                let directory = self.record_directory.as_ref().ok_or_else(|| Error::Invalid("No recording directory".into()))?;
                self.recorder = Some(RecordingWriter::create_from_frame(directory, self.session.clone(), &frame, corrected.as_ref())?);
            }
            let recorder = self.recorder.as_mut().unwrap();
            if usb || corrected.is_some() { recorder.update_dc_provenance(corrected.as_ref().unwrap_or(&frame)); }
            recorder.write(&frame)?;
        }
        let preview = corrected.as_ref().unwrap_or(&frame);
        let frame_size = self.session.acquisition.frame_size;
        if rolling_preview || self.mode == Mode::Record {
            for (ring, values) in self.ring.iter_mut().zip(&preview.volts) {
                ring.extend(values);
                if rolling_preview {
                    ring.drain(..ring.len().saturating_sub(frame_size));
                }
            }
        }
        // Recording previews use non-overlapping blocks, independent of measurement triggers.
        let recording_preview = if self.mode == Mode::Record && !rolling_preview {
            let full_frames = self.ring[0].len() / frame_size;
            (full_frames > 0).then(|| self.ring.iter_mut().map(|ring| {
                ring.drain(..(full_frames - 1) * frame_size);
                ring.drain(..frame_size).collect()
            }).collect())
        } else {
            None
        };
        self.samples += frame.volts[0].len() as u64;
        let mut latest = None;
        let processor=&mut self.processor;let session=&mut self.session;
        let averaging = &session.acquisition.averaging;
        let target = (self.mode == Mode::Average && matches!(averaging.mode.as_str(), "linear" | "peak"))
            .then(|| averaging.count.max(1));
        let mut complete = false;
        self.trigger.feed_until(preview, corrected.as_ref().map(|_| frame.volts.as_slice()), |mut frame,raw,trigger|{
            if frame.metadata.get("dc_removed").and_then(serde_json::Value::as_bool) == Some(true) {
                frame.metadata.insert("raw_voltage_available".into(), false.into());
            }
            let frame=Arc::new(frame);
            let output=processor.process_with_raw(frame.clone(), raw.as_deref())?;
            if let Some(first)=&output.first_hit{
                trigger.set_level(first.trigger_level_v)?;
                session.acquisition.trigger.level=first.trigger_level_v;
                session.acquisition.trigger.level_percent=None;
                if let Some(channel)=session.ai_channels.iter_mut().find(|c|c.name==first.channel){
                    channel.full_scale=first.full_scale_v;
                }
            }
            complete = target.is_some_and(|count| output.measurement.average_count >= count);
            latest = Some((frame,output));
            Ok(if complete { std::ops::ControlFlow::Break(()) } else { std::ops::ControlFlow::Continue(()) })
        })?;
        self.average_complete = complete;
        let mut snapshot = state.lock().unwrap_or_else(|e| e.into_inner());
        snapshot.channels.clone_from(&preview.channel_names);
        let captured=latest.is_some();
        let trigger = self.trigger.report();
        if let Some(progress) = &mut snapshot.average_progress {
            progress.observe(
                latest.as_ref().map(|(_, output)| &output.measurement),
                &trigger,
                self.session.acquisition.averaging.count,
            );
        }
        if let Some((frame, output)) = latest {
            snapshot.average_count = output.measurement.average_count;
            snapshot.frame = Some(frame); snapshot.measurement = Some(Arc::new(output.measurement));
            snapshot.impact=output.report.map(Arc::new);snapshot.first_hit=output.first_hit;
            snapshot.session=self.session.clone();
        }
        snapshot.trigger=Some(trigger);
        let hold = snapshot.frame.is_some() && (complete
            || (self.mode != Mode::Record && snapshot.trigger.as_ref().is_some_and(|v| v.state != "free_run")));
        if rolling_preview && !hold {
            snapshot.time = Arc::new(self.ring.iter().map(|ring| ring.iter().copied().collect()).collect());
        } else if self.mode == Mode::Record && !rolling_preview {
            if let Some(volts) = recording_preview {
                snapshot.time = Arc::new(volts);
            }
        } else if captured {
            snapshot.time = Arc::new(snapshot.frame.as_ref().unwrap().volts.clone());
        }
        Self::status(&mut snapshot);
        if let Some(warning) = preview.metadata.get("replay_warning").and_then(serde_json::Value::as_str) {
            snapshot.status.push_str(&format!(" · {warning}"));
        }
        snapshot.samples = self.samples; snapshot.elapsed_seconds = self.started.elapsed().as_secs_f64();
        snapshot.dsp_ms = started.elapsed().as_secs_f64() * 1000.0;
        snapshot.revision += 1;
        snapshot.notify();
        Ok(complete)
    }
    fn status(snapshot:&mut Snapshot){
        let Some(trigger)=&snapshot.trigger else{return;};
        snapshot.status=if trigger.can_arm{"等待手动 Arm".into()}
            else if trigger.state=="waiting"{format!("等待触发：{}，|电压| ≥ {:.6} V · 平均 {}",
                trigger.source,trigger.level_v,snapshot.average_count)}
            else if trigger.state=="capturing"{"触发后采集中…".into()}
            else{"采集中".into()};
        if let Some(report)=&snapshot.impact{
            if let Some(last)=report.latest(){
                snapshot.status.push_str(&format!(" · {}/{} · {}",report.accepted,snapshot.session.acquisition.averaging.count,last.reason));
            }
        }
    }
    fn tick(&mut self,state:&Arc<Mutex<Snapshot>>){
        if self.trigger.poll_timeout(Instant::now()){
            update(state,|view|{view.trigger=Some(self.trigger.report());Self::status(view);});
        }
    }
    fn finish(&mut self, error: Option<&str>) -> Result<()> {
        // A failed run can still receive queued frames while the host stops.
        self.finished = true;
        if let Some(recorder) = &mut self.recorder { recorder.finish(error)?; }
        Ok(())
    }
}
fn update(state: &Arc<Mutex<Snapshot>>, operation: impl FnOnce(&mut Snapshot)) {
    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
    operation(&mut state);
    state.revision += 1;
    state.notify();
}
fn record_error(view: &mut Snapshot, message: String) {
    view.error = Some(message);
    view.error_revision += 1;
}

fn mark_failed(view: &mut Snapshot, message: String) {
    view.status = "操作失败".into();
    record_error(view, message);
    view.busy = false;
}

fn fail(state: &Arc<Mutex<Snapshot>>, error: impl ToString) {
    let message = error.to_string();
    update(state, |view| mark_failed(view, message));
}

fn fail_host(state: &Arc<Mutex<Snapshot>>, error: impl ToString, acquiring: bool) {
    let message = error.to_string();
    update(state, |view| {
        mark_failed(view, message);
        view.busy = true;
        if let Some(progress) = view.average_progress.as_mut().filter(|_| acquiring) {
            progress.phase = AveragePhase::Failed;
        }
    });
}

struct OfflineTask {
    done: mpsc::Receiver<Result<()>>,
    cancel: Arc<AtomicBool>,
    cancel_batch: Option<Arc<AtomicBool>>,
}
impl OfflineTask {
    fn spawn(operation: impl FnOnce(Arc<AtomicBool>) -> Result<()> + Send + 'static) -> Self {
        let (sender, done) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || { let _ = sender.send(operation(flag)); });
        Self { done, cancel, cancel_batch: None }
    }
}

fn controller(product: Product, requests: mpsc::Receiver<Request>, state: Arc<Mutex<Snapshot>>,host_executable:Option<PathBuf>) {
    let mut host: Option<Host> = None;
    let mut manual_query = false;
    let mut discovery = None;
    let mut processing: Option<Processing> = None;
    let mut rolling_preview = false;
    let mut pending: Option<Command> = None;
    let mut shutdown = false;
    let mut offline: Option<OfflineTask> = None;
    let workspace=Arc::new(Mutex::new(vna_core::workspace::Workspace::default()));
    let mut usb_baselines = vna_core::dc_baselines::Memory::default();
    loop {
        let request = if shutdown {
            std::thread::sleep(Duration::from_millis(5));
            None
        } else {
            requests.recv_timeout(Duration::from_millis(5)).ok()
        };
        if let Some(request) = request {
            let querying = matches!(&request, Request::Probe | Request::ProbeNetDaq { .. } | Request::ProbeUsb { .. });
            let background_foundation = matches!(&request, Request::BackgroundFoundation(_));
            let background_modal_candidates = matches!(&request, Request::BackgroundModalCandidates { .. });
            let result: Result<()> = (|| {
                match request {
                    Request::Start { mut session, backend, device, profile, mode, record_directory } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("Wait until the previous task is stopped".into())); }
                        discovery = None;
                        if backend == "usb" { vna_core::dc_baselines::apply_usb_defaults(&mut session); }
                        let session=vna_core::impact::prepare_session(session,mode==Mode::Average)?;
                        let next = Processing::new(session.clone(), mode, record_directory, backend.clone())?;
                        let hardware = HardwareTarget::new(&backend, device.as_deref());
                        host = Some(Host::spawn(host_executable.as_deref(), hardware)?);
                        processing = Some(next);
                        pending = Some(Command::Configure { backend: backend.clone(), device, profile, session: session.clone() });
                        update(&state, |view| {
                            if product == Product::Test && view.notes != session.notes {
                                view.test_notes_edited = true;
                            }
                            view.notes.clone_from(&session.notes);
                            view.readme = None;
                            view.test_condition_file = None;
                            view.test_configuration_display = None;
                            view.test_measurement_configuration = None;
                            view.average_progress = (mode == Mode::Average).then(|| AverageProgress::start(&session));
                            view.session = session; view.backend = backend; view.running = false; view.busy = true;
                            view.acquisition_can_stop = true;
                            view.error = None; view.average_count = 0; view.samples = 0;
                            view.frame = None; view.measurement = None; view.time = Arc::default(); view.channels.clear();
                            view.trigger=None;view.impact=None;view.first_hit=None;view.acquisition_quality=None;
                            view.dataset = None; view.analysis = None;view.imported=None;view.active_dataset=None;view.active_table=None;
                            view.clear_plot_assignments();
                            view.status = "正在连接设备…".into();
                        });
                    }
                    Request::Stop => {
                        if let Some(task) = &offline {
                            task.cancel.store(true, Ordering::Relaxed);
                            update(&state, |view| { view.busy = true; view.status = "正在取消…".into(); });
                        }
                        if manual_query && !host.as_ref().and_then(|host| host.hardware.as_ref())
                            .is_some_and(|target| target.backend == "usb") {
                            if let Some(mut query) = host.take() {
                                // These queries only read device information.
                                let _ = query.process.kill();
                            }
                            manual_query = false;
                            pending = None;
                            update(&state, |view| {
                                view.busy = offline.is_some();
                                view.netdaq_probe = None;
                                view.status = "已取消设备查询".into();
                                view.device_query_revision += 1;
                            });
                        } else if let Some(host) = host.as_mut().filter(|host| host.closing.is_none()) {
                            host.close()?;
                            update(&state, |view| {
                                if processing.is_some() {
                                    if let Some(progress) = &mut view.average_progress {
                                        progress.phase = AveragePhase::Stopping;
                                    }
                                }
                                view.acquisition_can_stop = false;
                                view.busy = true;
                                view.status = "正在停止…".into();
                            });
                        }
                    }
                    Request::Arm=>{
                        if !state.lock().unwrap_or_else(|e|e.into_inner()).running{return Err(Error::Invalid("请先开始手动 Arm 采集".into()));}
                        let value=processing.as_mut().filter(|_|host.as_ref().map_or(false,|h|h.closing.is_none()))
                            .ok_or_else(||Error::Invalid("请先开始手动 Arm 采集".into()))?;
                        value.trigger.arm()?;
                        update(&state,|view|{view.trigger=Some(value.trigger.report());Processing::status(view);});
                    }
                    Request::SetRollingPreview(enabled) => {
                        if enabled != rolling_preview {
                            rolling_preview = enabled;
                            if let Some(processing) = &mut processing {
                                processing.ring.iter_mut().for_each(VecDeque::clear);
                                if !enabled && processing.mode != Mode::Record {
                                    update(&state, |view| {
                                        view.time = view.frame.as_ref().map_or_else(Arc::default,
                                            |frame| Arc::new(frame.volts.clone()));
                                    });
                                }
                            }
                        }
                    }
                    Request::ConfigureSession{session}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        session.validate()?;
                        update(&state,|view|{
                            if product == Product::Test { view.notes.clone_from(&session.notes); }
                            view.session=session;view.error=None;view.status="采集参数已更新".into();
                        });
                    }
                    Request::ClearUsbDcBaselines => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        usb_baselines.clear();
                        update(&state, |view| {
                            view.error = None;
                            view.status = "已清除 USB 去直流记忆基线".into();
                        });
                    }
                    Request::SaveConfiguration{path,session}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        session.validate()?;
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在保存采集参数…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|_|{
                            vna_formats::session::write_session(&path,&session,None,None)?;
                            update(&state,|view|view.status="采集参数已保存".into());Ok(())
                        }));
                    }
                    Request::SaveAcquisitionDefault { directory, settings } => {
                        if product != Product::Test || host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请在采集软件停止当前任务后保存默认配置".into()));
                        }
                        let state = state.clone();
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在保存默认配置…".into(); });
                        offline = Some(OfflineTask::spawn(move |_| {
                            crate::acquisition_defaults::save(&directory, settings)?;
                            update(&state, |view| view.status = "已保存为默认配置".into());
                            Ok(())
                        }));
                    }
                    Request::LoadAcquisitionDefault { directory, backend, quiet } => {
                        if product != Product::Test || host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请在采集软件停止当前任务后恢复默认配置".into()));
                        }
                        let state = state.clone();
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            if !quiet { view.status = "正在读取默认配置…".into(); }
                        });
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let result = crate::acquisition_defaults::load(&directory, backend.as_deref());
                            if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            match result {
                                Ok(Some(settings)) => update(&state, |view| {
                                    restore_acquisition_settings(view, settings, "已恢复默认采集配置", vec![]);
                                }),
                                Ok(None) if !quiet => update(&state, |view| view.status = "该后端尚未保存默认配置".into()),
                                Err(error) if quiet => update(&state, |view| {
                                    view.status = format!("读取默认配置失败 · {error}");
                                }),
                                Err(error) => return Err(error),
                                Ok(None) => (),
                            }
                            Ok(())
                        }));
                    }
                    Request::ImportLegacyAcquisitionDefault { path, backend, device } => {
                        if product != Product::Test || host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请停止当前任务后导入旧版配置".into()));
                        }
                        let state = state.clone();
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在读取旧版 VNA 配置…".into(); });
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let (settings, notices) = crate::acquisition_defaults::import_legacy(&path, backend, device)?;
                            if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            update(&state, |view| restore_acquisition_settings(view, settings, "已导入旧版采集配置", notices));
                            Ok(())
                        }));
                    }
                    Request::ExportImpacts{path}=>{
                        if offline.is_some(){return Err(Error::Invalid("请等待当前文件操作完成".into()));}
                        let report=state.lock().unwrap_or_else(|e|e.into_inner()).impact.clone()
                            .ok_or_else(||Error::Invalid("当前没有选锤记录".into()))?;
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在导出选锤记录…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            vna_formats::session::atomic_write(&path,|file|{
                                let mut writer=csv::Writer::from_writer(file);
                                writer.write_record(["number","frame_index","state","force_peak","deviation","channel","reason","warnings","force_unit"])
                                    .map_err(vna_formats::format_error)?;
                                for item in &report.history{
                                    if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消记录导出".into()));}
                                    writer.write_record([item.number.to_string(),item.frame_index.to_string(),item.state.clone(),item.force_peak.to_string(),
                                        item.deviation.map(|v|v.to_string()).unwrap_or_default(),item.channel.clone(),item.reason.clone(),item.warnings.join("；"),report.force_unit.clone()])
                                        .map_err(vna_formats::format_error)?;
                                }
                                writer.flush()?;Ok(())
                            })?;
                            update(&state,|view|view.status="选锤记录已导出".into());Ok(())
                        }));
                    }
                    Request::DiscoverHardware => {
                        if product == Product::Test && host.is_none() && offline.is_none() && discovery.is_none() {
                            discovery = HardwareDiscovery::start(host_executable.as_deref()).ok();
                        }
                    }
                    request @ (Request::Probe | Request::ProbeNetDaq { .. } | Request::ProbeUsb { .. }) => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("Stop the current task before device enumeration".into())); }
                        discovery = None;
                        update(&state, |view| {
                            view.busy = true; view.error = None;
                            view.netdaq_probe = None; view.usb_probe = None;
                            view.status = "正在查询设备…".into();
                        });
                        // Probe itself is isolated so a driver query cannot block this controller.
                        let (command, hardware) = match request {
                            Request::ProbeNetDaq { device, channels } => {
                                let hardware = HardwareTarget::new("netdaq", Some(&device));
                                (Command::ProbeNetDaq { device, channels }, hardware)
                            }
                            Request::ProbeUsb { index, channels, timeout_ms } => {
                                let hardware = HardwareTarget::new("usb", Some(&index.to_string()));
                                (Command::ProbeUsb { index, channels, timeout_ms }, hardware)
                            }
                            _ => (Command::Enumerate, None),
                        };
                        pending = Some(command);
                        host = Some(Host::spawn(host_executable.as_deref(), hardware)?);
                        manual_query = true;
                    }
                    Request::Load { path } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("Stop the current task before opening data".into())); }
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            view.load_report = None;
                            view.status = "正在加载数据…".into();
                        });
                        let state = state.clone();let workspace=workspace.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let result = if product == Product::Analysis && path.is_dir() {
                                update(&state, |view| view.status = "正在读取数据目录…".into());
                                load_folder(&path, &state, &workspace, &cancel)
                            } else {
                                let kind = (product == Product::Analysis).then_some(AnalysisKind::Auto);
                                let result = load_source(&path, &state, &workspace, &cancel, product == Product::Test, kind);
                                if product == Product::Test && result.is_err() && !cancel.load(Ordering::Relaxed)
                                    && open_test_configuration(&path, &state, &cancel)?
                                {
                                    Ok(())
                                } else {
                                    result
                                }
                            };
                            if product == Product::Analysis && state.lock().unwrap_or_else(|error| error.into_inner())
                                .load_report.as_ref().map_or(true, |report| !report.finished)
                            {
                                report_single_load(path, &state, &cancel, result);
                                return Ok(());
                            }
                            result
                        }));
                    }
                    Request::ReceiveAnalysis => {
                        if product != Product::Analysis || host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("当前窗口无法接收测量".into()));
                        }
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在接收测量…".into(); });
                        let state = state.clone();
                        let workspace = workspace.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let document = vna_formats::project::read_json(std::io::stdin().lock(), cancel.clone())?;
                            project::restore(document, &state, &workspace, cancel)
                        }));
                    }
                    Request::OpenInAnalysis { display, notes } => {
                        if product != Product::Test || host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务再打开分析".into()));
                        }
                        let snapshot = state.lock().unwrap_or_else(|e|e.into_inner()).clone();
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在打开 VIanalysis…".into(); });
                        let state = state.clone();
                        let workspace = workspace.clone();
                        let executable = host_executable.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            analysis_transfer::open(&snapshot, display, notes, &workspace, executable.as_deref(), cancel)?;
                            update(&state, |view| view.status = "已打开 VIanalysis".into());
                            Ok(())
                        }));
                    }
                    Request::LoadMany { ref paths } | Request::LoadHostFiles { ref paths }
                    | Request::LoadAnalysisFiles { ref paths, .. } => {
                        if host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        update(&state, |view| { view.busy = true; view.error = None; view.load_report = None; });
                        let state = state.clone();
                        let workspace = workspace.clone();
                        let paths = paths.clone();
                        let host_files = matches!(request, Request::LoadHostFiles { .. });
                        let kind = match request {
                            Request::LoadAnalysisFiles { kind, .. } => Some(kind),
                            Request::LoadMany { .. } if product == Product::Analysis => Some(AnalysisKind::Auto),
                            _ => None,
                        };
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            load_many(paths, &state, &workspace, &cancel, host_files, kind)
                        }));
                    }
                    Request::LoadModalFiles { files } => {
                        if host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            view.load_report = None;
                            view.status = "正在加载模态文件…".into();
                        });
                        let state = state.clone();
                        let workspace = workspace.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let paths = files.paths()?;
                            let paths = {
                                let view = state.lock().unwrap_or_else(|error| error.into_inner());
                                crate::modal_inputs::new_modal_paths(paths, &view)
                            };
                            if paths.is_empty() {
                                update(&state, |view| view.status = "所选模态文件已加载".into());
                                return Ok(());
                            }
                            load_many(paths, &state, &workspace, &cancel, false, None)
                        }));
                    }
                    Request::SelectDataset{id}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        let entry=state.lock().unwrap_or_else(|e|e.into_inner()).datasets.iter().find(|v|v.id==id).cloned()
                            .ok_or_else(||Error::Invalid("所选数据集已关闭".into()))?;
                        update(&state,|view|activate_dataset(view,&entry));
                    }
                    Request::RemoveDataset{id}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        let mut workspace = workspace.lock().unwrap_or_else(|error| error.into_inner());
                        update(&state,|view|{
                            let index=view.datasets.iter().position(|v|v.id==id).unwrap_or(0);
                            release_data_sources(view, &mut workspace, |entry| entry.id == id, |_| false);
                            if view.active_dataset==Some(id){
                                if let Some(entry)=view.datasets.get(index.min(view.datasets.len().saturating_sub(1))).cloned(){
                                    activate_dataset(view,&entry);
                                }else if let Some(entry) = view.tables.last().cloned() {
                                    activate_table(view, &entry);
                                }else{
                                    clear_data_selection(view);
                                    view.status="数据集已关闭".into();
                                }
                            }
                        });
                    }
                    Request::DeleteAnalysisSources { datasets, tables } => {
                        if host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        let mut workspace = workspace.lock().unwrap_or_else(|error| error.into_inner());
                        update(&state, |view| {
                            let (datasets_removed, tables_removed) = release_data_sources(view, &mut workspace,
                                |entry| datasets.contains(&entry.id), |entry| tables.contains(&entry.id));
                            let deleted = datasets_removed + tables_removed;
                            if deleted > 0 {
                                view.selected_transfer = None;
                                view.analysis_delete_revision = view.revision + 1;
                            }
                            if view.active_dataset.is_some_and(|id| datasets.contains(&id))
                                || view.active_table.is_some_and(|id| tables.contains(&id))
                            {
                                let plots = view.take_plot_assignments();
                                clear_data_selection(view);
                                view.restore_plot_assignments(plots);
                            }
                            view.error = None;
                            view.status = if deleted == 0 {
                                "No selected data to delete".into()
                            } else {
                                format!("已删除 {deleted} 个数据；图像将在下次绘图时刷新")
                            };
                        });
                    }
                    Request::SelectTable { id } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let entry = state.lock().unwrap_or_else(|e| e.into_inner()).tables.iter()
                            .find(|entry| entry.id == id).cloned()
                            .ok_or_else(|| Error::Invalid("所选表格已关闭".into()))?;
                        update(&state, |view| activate_table(view, &entry));
                    }
                    Request::RemoveTable { id } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let mut workspace = workspace.lock().unwrap_or_else(|error| error.into_inner());
                        update(&state, |view| {
                            release_data_sources(view, &mut workspace, |_| false, |entry| entry.id == id);
                            if view.active_table == Some(id) {
                                if let Some(entry) = view.tables.last().cloned() {
                                    activate_table(view, &entry);
                                } else if let Some(entry) = view.datasets.last().cloned() {
                                    activate_dataset(view, &entry);
                                } else {
                                    clear_data_selection(view);
                                    view.status = "表格已关闭".into();
                                }
                            }
                        });
                    }
                    Request::CloseDataSources => {
                        if host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        let mut workspace = workspace.lock().unwrap_or_else(|error| error.into_inner());
                        update(&state, |view| {
                            release_data_sources(view, &mut workspace, |_| true, |_| true);
                            view.log_page = None;
                            clear_data_selection(view);
                            view.selected_transfer = None;
                            view.load_report = None;
                            view.project_display = None;
                            view.status = "已关闭全部数据源".into();
                        });
                    }
                    Request::RefreshDataSources => {
                        if host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        update(&state, |view| { view.busy = true; view.error = None; });
                        let state = state.clone();
                        let workspace = workspace.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| source_refresh::refresh(&state, &workspace, &cancel)));
                    }
                    Request::InspectImport{path,sheet}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        update(&state,|view|{
                            view.busy=true;view.error=None;view.status="正在读取表头与工作表…".into();
                            view.import_preview=None;
                            if view.import_preview_source.as_ref() != Some(&path) {
                                view.import_sheets.clear();
                                view.import_preview_source=Some(path.clone());
                            }
                        });
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            let (table,sheets)=vna_formats::external_import::inspect(&path,sheet.as_deref(),&cancel)?;
                            if cancel.load(Ordering::Relaxed){return Ok(());}
                            update(&state,|view|{
                                view.import_preview=Some(Arc::new(table));view.import_sheets=sheets;view.import_preview_source=Some(path);
                                view.status="导入列预览已就绪".into();
                            });Ok(())
                        }));
                    }
                    Request::Import{path,options}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        update(&state,|view|{view.busy=true;view.error=None;view.load_report=None;view.status="正在导入表格…".into();});
                        let state=state.clone();let workspace=workspace.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            let result = import_table(&path,&options,&state,&workspace,&cancel);
                            if product == Product::Analysis {
                                report_single_load(path, &state, &cancel, result);
                                return Ok(());
                            }
                            result
                        }));
                    }
                    Request::AdjustSdm{id,sampling}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        let entry = state.lock().unwrap_or_else(|e|e.into_inner()).datasets.iter()
                            .find(|entry| entry.id == id).cloned()
                            .ok_or_else(|| Error::Invalid("当前 SDM 数据集已关闭".into()))?;
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在更新 SDM 采样率…".into();});
                        let state=state.clone();let workspace=workspace.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|adjust_sdm(entry,sampling,&state,&workspace,&cancel)));
                    }
                    Request::ExportImportedTable{path}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        let imported=state.lock().unwrap_or_else(|e|e.into_inner()).imported.clone()
                            .ok_or_else(||Error::Invalid("请先导入表格".into()))?;
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在导出原始表格…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            let mut table=imported.table.clone();
                            if !vna_formats::tables::is_workbook(Path::new(&imported.source)) {
                                table.name = "Data".into();
                            }
                            vna_formats::tables::write_workbook_cancellable(&path, &[table], &cancel)?;
                            if !cancel.load(Ordering::Relaxed){update(&state,|view|view.status="原始表格已导出".into());}Ok(())
                        }));
                    }
                    Request::LoadRecordingRange{path,start,end}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在读取记录区间…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            let dataset=vna_formats::recording::load_recording_range(&path,start,end,&cancel,
                                &mut|current,total|update(&state,|view|view.status=format!("读取记录 {current}/{total} 点…")))?;
                            publish_dataset(Arc::new(dataset),&path,&state,&cancel,None,None,None)
                        }));
                    }
                    Request::ExportRecording{source,target,range}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在导出全记录…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            vna_formats::recording::export_recording_csv_range(&source,&target,range,&cancel,
                                &mut|current,total|update(&state,|view|view.status=format!("导出记录 {current}/{total} 点…")))?;
                            if !cancel.load(Ordering::Relaxed){update(&state,|view|view.status="完整记录已导出".into());}
                            Ok(())
                        }));
                    }
                    Request::LoadSession { path } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("Stop the current task before loading a session".into())); }
                        let session = vna_formats::session::read_session(&path)?;
                        update(&state, |view| {
                            if product == Product::Test {
                                view.notes.clone_from(&session.notes);
                                view.readme = None;
                                view.test_condition_file = None;
                                view.test_notes_edited = false;
                            }
                            view.session = session;
                            view.error = None;
                            view.status = "会话配置已加载".into();
                        });
                    }
                    Request::Analyze { options } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("Stop the current task before offline processing".into())); }
                        let view = state.lock().unwrap_or_else(|e| e.into_inner());
                        let dataset = view.dataset.clone()
                            .ok_or_else(|| Error::Invalid("请先打开离线数据".into()))?;
                        let recording = view.datasets.iter().find(|entry| {
                            Some(entry.id) == view.active_dataset
                                && entry.dataset.metadata.contains_key("recording_source")
                        }).cloned();
                        drop(view);
                        if dataset.values.is_empty() {
                            return Err(Error::Invalid("当前 VNA 仅含存档谱，无法从时程重新计算".into()));
                        }
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在计算…".into(); });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            if let Some(mut entry) = recording {
                                reanalyze_selection(&mut entry, options, &state, &cancel)?;
                                if !cancel.load(Ordering::Relaxed) {
                                    update(&state, |view| {
                                        install_analysis_entry(view, entry);
                                        view.clear_plot_assignments();
                                        view.status = "离线计算完成".into();
                                    });
                                }
                                return Ok(());
                            }
                            let result = analyze_offline(&dataset, &options, &state, &cancel)?;
                            if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            update(&state, |view| {
                                let result=Arc::new(result);
                                if let Some(entry)=view.datasets.iter_mut().find(|v|Some(v.id)==view.active_dataset){
                                    entry.options = result.options.clone();
                                    entry.analysis = Some(result.clone());
                                }
                                view.analysis = Some(result);
                                view.clear_plot_assignments();
                                view.status = "离线计算完成".into();
                            });
                            Ok(())
                        }));
                    }
                    Request::AnalyzeSelection { jobs } => {
                        if product != Product::Analysis || host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        let view = state.lock().unwrap_or_else(|e| e.into_inner());
                        let jobs = jobs.into_iter().map(|(id, options)| {
                            let entry = view.datasets.iter().find(|entry| entry.id == id)
                                .ok_or_else(|| Error::Invalid("待计算的数据集已关闭".into()))?;
                            Ok((entry.clone(), options))
                        }).collect::<Result<Vec<_>>>()?;
                        let mut cached: usize = view.datasets.iter()
                            .flat_map(|entry| &entry.dataset.values).map(Vec::len).sum();
                        drop(view);
                        if jobs.is_empty() { return Ok(()); }
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在计算所选数据…".into(); });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let mut results = Vec::with_capacity(jobs.len());
                            for (mut entry, options) in jobs {
                                let previous: usize = entry.dataset.values.iter().map(Vec::len).sum();
                                reanalyze_selection(&mut entry, options, &state, &cancel)?;
                                let current: usize = entry.dataset.values.iter().map(Vec::len).sum();
                                cached = cached.saturating_sub(previous) + current;
                                if cached > 16_000_000 {
                                    return Err(Error::Invalid("所选记录区间超过当前工程容量".into()));
                                }
                                results.push(entry);
                            }
                            if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            let completed_recording = results.iter().any(|entry| entry.analysis.as_ref()
                                .is_some_and(|result| result.recording_spectrum.is_some()));
                            update(&state, |view| {
                                for entry in results {
                                    install_analysis_entry(view, entry);
                                }
                                view.status = if completed_recording { "连续记录频谱计算完成" } else { "所选数据计算完成" }.into();
                            });
                            Ok(())
                        }));
                    }
                    Request::CalculateSelectedTransfer { input } => {
                        if product != Product::Analysis || host.is_some() || offline.is_some()
                            || state.lock().unwrap_or_else(|e| e.into_inner()).selected_transfer(&input).is_some()
                        {
                            return Ok(());
                        }
                        update(&state, |view| { view.busy = true; view.status = "正在计算配对传递率…".into(); });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let spectrum = selected_transfer::calculate(&input, &cancel);
                            let result = Arc::new(selected_transfer::SelectedTransfer { input, spectrum });
                            update(&state, |view| {
                                view.status = if result.spectrum.is_some() { "已计算配对传递率" } else { "已绘制各数据源的传递率" }.into();
                                view.selected_transfer = Some(result);
                            });
                            Ok(())
                        }));
                    }
                    Request::EditAnalysisChannel { id, channel, alias, options } => {
                        if product != Product::Analysis || host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("当前无法编辑分析通道".into()));
                        }
                        let alias = alias.trim();
                        if !alias.is_empty() && !vna_formats::project::valid_curve_label(alias) {
                            return Err(Error::Invalid("通道别名过长或含有控制字符".into()));
                        }
                        let mut entry = state.lock().unwrap_or_else(|error| error.into_inner()).datasets.iter()
                            .find(|entry| entry.id == id).cloned()
                            .ok_or_else(|| Error::Invalid("待编辑的数据集已关闭".into()))?;
                        let config = entry.session.ai_channels.iter_mut().find(|config| config.name == channel)
                            .ok_or_else(|| Error::Invalid("待编辑的通道已不存在".into()))?;
                        config.label = alias.to_owned();
                        if let Some(options) = options {
                            if options.calibrations.len() != entry.dataset.channel_names.len()
                                || options.calibrations.iter().any(|value| !value.factor.is_finite()) {
                                return Err(Error::Invalid("待提交的通道系数无效".into()));
                            }
                            if !entry.dataset.values.is_empty() {
                                update(&state, |view| {
                                    view.busy = true; view.error = None; view.status = "正在重算通道标定…".into();
                                });
                                let state = state.clone();
                                offline = Some(OfflineTask::spawn(move |cancel| {
                                    reanalyze_selection(&mut entry, options, &state, &cancel)?;
                                    if !cancel.load(Ordering::Relaxed) {
                                        install_channel_edit(&state, entry);
                                    }
                                    Ok(())
                                }));
                                return Ok(());
                            }
                            entry.options = options;
                        }
                        install_channel_edit(&state, entry);
                    }
                    Request::ApplyIdeFactors { ids, factors } => {
                        if host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        let entries = {
                            let view = state.lock().unwrap_or_else(|error| error.into_inner());
                            view.datasets.iter().filter(|entry| ids.contains(&entry.id)).cloned().collect::<Vec<_>>()
                        };
                        if entries.is_empty() || entries.len() != ids.len() {
                            return Err(Error::Invalid("所选 IDE 数据集无效或已关闭".into()));
                        }
                        update(&state, |view| {
                            view.busy = true; view.error = None; view.status = "正在批量校准 IDE Trace…".into();
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let mut changes = Vec::new();
                            let mut channels = 0;
                            for entry in entries {
                                let mut options = entry.options.clone();
                                let affected = vna_formats::external_import::apply_ide_factors(&entry.dataset, &mut options, factors)?;
                                if affected == 0 { continue; }
                                let result = analyze_offline(&entry.dataset, &options, &state, &cancel)?;
                                channels += affected;
                                changes.push((entry.id, Arc::new(result)));
                                if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            }
                            if changes.is_empty() {
                                return Err(Error::Invalid("所选 IDE 数据集中没有匹配的通道后缀".into()));
                            }
                            if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            update(&state, |view| {
                                for (id, analysis) in &changes {
                                    if let Some(entry) = view.datasets.iter_mut().find(|entry| entry.id == *id) {
                                        entry.options = analysis.options.clone();
                                        entry.analysis = Some(analysis.clone());
                                    }
                                    if view.active_dataset == Some(*id) {
                                        view.analysis = Some(analysis.clone());
                                        view.clear_plot_assignments();
                                    }
                                }
                                view.status = format!("IDE 批量校准完成 · {} 个文件 · {channels} 个通道", changes.len());
                            });
                            Ok(())
                        }));
                    }
                    Request::PlotLog { source, mut options, slot } => {
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        let document=state.lock().unwrap_or_else(|e|e.into_inner()).workspace.clone();
                        let definition=document.log_sources.get(&source).cloned().ok_or_else(||Error::Invalid("日志数据源不存在".into()))?;
                        options.normalize_range(definition.rows);
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在准备日志曲线…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            let input=document.curves.iter().filter(|curve|curve.provenance.metadata.get("log_source")
                                .and_then(serde_json::Value::as_str)==Some(source.as_str())).cloned().collect::<Vec<_>>();
                            let curves=vna_core::logs::select(&definition,&input,&options,&cancel)?;
                            if cancel.load(Ordering::Relaxed){return Ok(());}
                            let plot=Some(Arc::new(LogPlot{source,options,curves}));
                            update(&state,|view|{
                                match slot{
                                    PlotSlot::Upper=>{view.log_upper=plot;view.workspace_upper.clear();},
                                    PlotSlot::Lower=>{view.log_lower=plot;view.workspace_lower.clear();},
                                    PlotSlot::Third=>{view.log_third=plot;view.workspace_third.clear();},
                                }
                                view.status="日志曲线已绘制".into();
                            });Ok(())
                        }));
                    }
                    Request::CloseHostFiles { tables, datasets, clear_plot } => {
                        if host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        close_host_files(&state, &workspace, &tables, &datasets, clear_plot);
                    }
                    Request::PlotLogPage { selections, files, hold } => {
                        if host.is_some() || offline.is_some() || files.is_empty() {
                            return Err(Error::Invalid("当前无法绘制所选日志".into()));
                        }
                        let (document, held) = {
                            let view = state.lock().unwrap_or_else(|error| error.into_inner());
                            (Arc::clone(&view.workspace), view.log_page.clone().filter(|_| hold))
                        };
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            view.status = "正在准备日志曲线…".into();
                        });
                        let state = Arc::clone(&state);
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let plot = crate::host_logs::Plot::build(&document, selections, files, held.as_deref(), &cancel)?;
                            if !cancel.load(Ordering::Relaxed) {
                                update(&state, |view| {
                                    view.status = format!("已绘制上位机数据曲线：{} 条", plot.curves.len());
                                    view.log_page = Some(Arc::new(plot));
                                });
                            }
                            Ok(())
                        }));
                    }
                    request @ (Request::Save { .. } | Request::SaveTestWithReadme { .. } | Request::SaveTestConfiguration { .. }) => {
                        let (path, vna_display, notes, preview, configuration) = match request {
                            Request::Save { path, vna_display, notes } => (path, vna_display, notes, None, None),
                            Request::SaveTestWithReadme { path, vna_display, notes, fallback_notes, editor, text } =>
                                (path, vna_display, notes, Some((editor, text, fallback_notes)), None),
                            Request::SaveTestConfiguration { path, session, vna_display, notes, readme } => {
                                if product != Product::Test {
                                    return Err(Error::Invalid("仅采集程序支持保存纯配置".into()));
                                }
                                session.validate()?;
                                (path, vna_display, notes, readme, Some(session))
                            }
                            _ => unreachable!(),
                        };
                        if product == Product::Test && host.is_some() {
                            return Err(Error::Invalid("请停止采集后再保存测量".into()));
                        }
                        if offline.is_some() { return Err(Error::Invalid("Wait until the current file operation is complete".into())); }
                        if notes.as_ref().is_some_and(|text| text.len() > 1024 * 1024)
                            || preview.as_ref().is_some_and(|(_, _, text)| text.len() > 1024 * 1024)
                        {
                            return Err(Error::Invalid("工况说明超过 1 MiB".into()));
                        }
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在保存…".into(); });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |_| {
                            save(&path, &state, product, vna_display.as_ref(), notes, preview, configuration)
                        }));
                    }
                    Request::ExportTestMeasurement { path } => {
                        if product != Product::Test || host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务再导出测量".into()));
                        }
                        let snapshot = state.lock().unwrap_or_else(|error| error.into_inner()).clone();
                        if snapshot.measurement.is_none() {
                            return Err(Error::Invalid("请先至少采集一帧数据。".into()));
                        }
                        let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
                        if !matches!(extension.to_ascii_lowercase().as_str(), "json" | "npz" | "csv" | "h5" | "hdf5" | "mat") {
                            return Err(Error::Invalid("请选择 JSON、NPZ、CSV、HDF5 或 MAT 格式。".into()));
                        }
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            view.status = "正在导出测量…".into();
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |_| {
                            save_frame_payload(&path, &snapshot, None)?;
                            update(&state, |view| view.status = format!("已导出到 {}", path.display()));
                            Ok(())
                        }));
                    }
                    Request::SaveProject { path, display, modal_draft } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        display.validate()?;
                        let snapshot = state.lock().unwrap_or_else(|e|e.into_inner()).clone();
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在保存分析工程…".into(); });
                        let state = state.clone();
                        let workspace = workspace.clone();
                        offline = Some(OfflineTask::spawn(move |cancel|
                            project::save(&path, &snapshot, display, &workspace, modal_draft, &state, cancel)));
                    }
                    Request::SetNotes { notes } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        if notes.len() > 1024 * 1024 { return Err(Error::Invalid("工况说明超过 1 MiB".into())); }
                        update(&state, |view| {
                            if product == Product::Test { view.test_notes_edited = true; }
                            view.session.notes = notes.clone();
                            view.notes = notes.clone();
                            if let Some(entry) = view.datasets.iter_mut().find(|v| Some(v.id) == view.active_dataset) {
                                entry.notes = notes.clone();
                                entry.session.notes.clone_from(&notes);
                            }
                            if let Some(entry) = view.tables.iter_mut().find(|entry| Some(entry.id) == view.active_table) {
                                entry.notes = notes;
                            }
                        });
                    }
                    Request::WriteTestCondition { vna, editor, text, notes, edited } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        if product != Product::Test || !vna_formats::text::ReadmeEditor::supports(&vna)
                            || state.lock().unwrap_or_else(|e| e.into_inner()).source_path.as_ref() != Some(&vna)
                            || editor.path() != vna.with_file_name("readme.txt")
                        {
                            return Err(Error::Invalid("当前 VNA 已变化，请刷新工况".into()));
                        }
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            view.status = "正在保存工况…".into();
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |_| {
                            let (notes, readme) = editor.save_condition(&text, &notes, edited)?;
                            update(&state, |view| update_test_condition(view, &vna, readme, Some(notes)));
                            Ok(())
                        }));
                    }
                    Request::ApplyTestReadme { vna, readme } => {
                        readme.validate()?;
                        update(&state, |view| {
                            if product != Product::Test || view.test_condition_file.as_deref() != Some(vna.as_path()) {
                                return;
                            }
                            update_test_condition(view, &vna, readme, None);
                        });
                    }
                    Request::Workspace(request)=>{
                        if let WorkspaceRequest::ClearPlot{slot}=&request{
                            update(&state, |view| view.set_workspace_plot(*slot, Vec::new()));
                            return Ok(());
                        }
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        let snapshot = state.lock().unwrap_or_else(|error| error.into_inner()).clone();
                        let batch_report = if let WorkspaceRequest::RunBatch(batch)
                            | WorkspaceRequest::RunBatchWithSettings { batch, .. } = &request
                        {
                            let inputs = snapshot.workspace_input_choices(batch.trace);
                            Some(Arc::new(BatchReport {
                                rows: batch.targets.iter().take(128).map(|target| BatchRow {
                                    label: match *target {
                                        vna_core::workspace::DerivationTarget::Vc(level) => level.name().into(),
                                        vna_core::workspace::DerivationTarget::Curve(id) => snapshot.workspace.curves
                                            .iter().find(|curve| curve.id == id)
                                            .map_or_else(|| format!("#{id}"), |curve| curve.name.clone()),
                                        vna_core::workspace::DerivationTarget::Dataset { dataset, channel } => inputs.iter()
                                            .find(|choice| choice.source.dataset == dataset && choice.source.channel == channel)
                                            .map_or_else(|| format!("数据源 {dataset} · 通道 {}", channel + 1),
                                                |choice| choice.label.clone()),
                                    },
                                    status: BatchStep::Waiting,
                                }).collect(),
                                finished: false, cancel_requested: false,
                            }))
                        } else { None };
                        let cancel_batch = batch_report.as_ref().map(|_| Arc::new(AtomicBool::new(false)));
                        update(&state,|view|{
                            view.busy=true;view.error=None;view.status="正在处理工作区…".into();
                            view.restored_derivation_recipe = None;
                            if matches!(&request, WorkspaceRequest::Execute(vna_core::workspace::Command::DeriveBatch(_))) {
                                view.calculated_batch = None;
                            }
                            if let Some(report) = batch_report {
                                view.calculated_batch = None;
                                view.derivation_report = Some(report);
                            }
                        });
                        let workspace=workspace.clone();let state=state.clone();
                        let stop_after_target = cancel_batch.clone();
                        let mut task = OfflineTask::spawn(move|cancel|{
                            workspace_operation(request,&workspace,&state,&snapshot,&cancel,stop_after_target.as_deref())
                        });
                        task.cancel_batch = cancel_batch;
                        offline = Some(task);
                    }
                    Request::CancelDerivationBatch => {
                        let Some(cancel_batch) = offline.as_ref().and_then(|task| task.cancel_batch.as_ref()) else { return Ok(()) };
                        update(&state, |view| {
                            if let Some(report) = view.derivation_report.as_mut().filter(|report| report.can_cancel()) {
                                cancel_batch.store(true, Ordering::Relaxed);
                                Arc::make_mut(report).cancel_requested = true;
                                view.status = "将在当前目标完成后取消剩余任务".into();
                            }
                        });
                    }
                    Request::PreviewWorkspaceResult { expected, ids, options } => {
                        if host.is_some() || offline.is_some() || ids.len() > vna_core::workspace::MAX_WORKSPACE_CURVES { return Ok(()); }
                        let snapshot = state.lock().unwrap_or_else(|error| error.into_inner());
                        if !Arc::ptr_eq(&snapshot.workspace, &expected) { return Ok(()); }
                        let bases = snapshot.derivation_psd.clone();
                        let datasets = if options.mode == vna_core::workspace::PsdResult::ApproximateTime {
                            snapshot.datasets.clone()
                        } else {
                            Vec::new()
                        };
                        drop(snapshot);
                        update(&state, |view| { view.busy = true; view.error = None; });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            if let Some(plot) = crate::workspace_display::Preview::build(&expected, &bases, &datasets, ids, options, &cancel, true) {
                                update(&state, |view| {
                                    view.workspace_result_plot = Some(Arc::new(plot));
                                });
                            }
                            Ok(())
                        }));
                    }
                    Request::PreviewVisiblePsdTime { curves, ready } => {
                        if host.is_some() || offline.is_some() { return Ok(()); }
                        update(&state, |view| { view.busy = true; view.error = None; });
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let preview = crate::workspace_display::Preview::from_visible_psd(curves, &cancel);
                            let _ = ready.send(preview);
                            Ok(())
                        }));
                    }
                    Request::PrepareDerivationExport { expected, mode, template, interpolation, ready } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let snapshot = state.lock().unwrap_or_else(|error| error.into_inner()).clone();
                        if !Arc::ptr_eq(&snapshot.workspace, &expected) {
                            return Err(crate::workspace_export::stale());
                        }
                        update(&state, |view| {
                            view.busy = true; view.error = None; view.status = "正在准备批量导出…".into();
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            if let Some(prepared) = crate::workspace_export::Prepared::build(&snapshot, mode, template, interpolation, &cancel)? {
                                let _ = ready.send(prepared);
                                update(&state, |view| view.status = "请选择批量导出目录并确认".into());
                            }
                            Ok(())
                        }));
                    }
                    Request::ExportDerivation { directory, prepared } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let snapshot = state.lock().unwrap_or_else(|error| error.into_inner());
                        if !prepared.for_document(&snapshot.workspace) || snapshot.fresh_derivation().is_none() {
                            return Err(crate::workspace_export::stale());
                        }
                        drop(snapshot);
                        update(&state, |view| {
                            view.busy = true; view.error = None; view.status = "正在导出换算结果…".into();
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let count = prepared.write(&directory, &cancel, |count| {
                                update(&state, |view| view.status = format!("已导出 {count} 条换算结果…"));
                            })?;
                            update(&state, |view| view.status = format!("已导出 {count} 条结果及 JSON 处理元数据"));
                            Ok(())
                        }));
                    }
                    Request::Mimo(request)=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        let snapshot=state.lock().unwrap_or_else(|e|e.into_inner()).clone();
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在处理耦合模型…".into();});
                        let workspace=workspace.clone();let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|mimo_operation(request,&workspace,&state,&snapshot,&cancel)));
                    }
                    Request::PreviewMimo { expected, options } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let snapshot = state.lock().unwrap_or_else(|error| error.into_inner());
                        if !snapshot.mimo_result.as_ref().is_some_and(|result| Arc::ptr_eq(result, &expected)) {
                            return Err(Error::Invalid("耦合结果已变化，请重新打开结果".into()));
                        }
                        let model = snapshot.mimo_model.clone()
                            .ok_or_else(|| Error::Invalid("当前结果缺少耦合模型".into()))?;
                        drop(snapshot);
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            view.status = format!("正在生成 {} 曲线…", options.mode.title());
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let plot = crate::mimo_display::PlotData::calculate(&model, &expected, options, &cancel)?;
                            if !cancel.load(Ordering::Relaxed) {
                                update(&state, |view| {
                                    view.status = if plot.curves.is_empty() {
                                        format!("当前结果没有可绘制的 {} 曲线", options.mode.title())
                                    } else {
                                        format!("已显示 {} · {} 条曲线", options.mode.title(), plot.curves.len())
                                    };
                                    view.mimo_plot = Some(Arc::new(plot));
                                });
                            }
                            Ok(())
                        }));
                    }
                    Request::ExportMimoPlot { path, plot } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let matches_result = state.lock().unwrap_or_else(|error| error.into_inner())
                            .mimo_result.as_ref().is_some_and(|result| plot.belongs_to(result));
                        if !matches_result {
                            return Err(Error::Invalid("耦合结果已变化，请重新打开结果".into()));
                        }
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            view.status = "正在导出耦合结果曲线…".into();
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            crate::mimo_display::write(&path, &plot, &cancel)?;
                            update(&state, |view| view.status = "当前耦合结果曲线已导出".into());
                            Ok(())
                        }));
                    }
                    Request::Foundation(selection) | Request::BackgroundFoundation(selection) => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let snapshot = state.lock().unwrap_or_else(|error| error.into_inner()).clone();
                        update(&state, |view| {
                            view.busy = true;
                            if !background_foundation {
                                view.error = None;
                                view.status = "正在计算地面振动…".into();
                            }
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let report = crate::foundation::calculate(&snapshot, &selection, &cancel)?;
                            if !cancel.load(Ordering::Relaxed) {
                                update(&state, |view| {
                                    view.foundation_report = Some(Arc::new(report));
                                    if !background_foundation {
                                        view.status = "地面振动计算完成".into();
                                    }
                                });
                            }
                            Ok(())
                        }));
                    }
                    Request::Modal{mut request}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        let previous=state.lock().unwrap_or_else(|e|e.into_inner()).modal_result.clone();
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在准备模态识别…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            let input=vna_core::modal::prepare(&request.measurements,request.driving_index,&request.settings)?;
                            let same_input=previous.as_ref().is_some_and(|result|!result.is_historical() && result.fingerprint==input.fingerprint);
                            if !same_input {
                                if let Some(poles)=&mut request.selected_poles {
                                    for pole in poles {pole.stable=false;}
                                }
                            }
                            let mut progress=|percent,text:&str|update(&state,|view|view.status=format!("{text} {percent}%"));
                            let result=if let Some(poles)=request.selected_poles {
                                let mut result=vna_core::modal::fit_selected(&input,&poles,&cancel,&mut progress)?;
                                if same_input {
                                    if let Some(previous)=&previous{result.poles=previous.poles.clone();result.diagnostics=previous.diagnostics.clone();}
                                }else{
                                    result.poles=poles;
                                    result.diagnostics.push("手动极点拟合：输入已变化，历史稳定性不再作为质量依据".into());
                                }
                                result
                            }else{vna_core::modal::identify(&input,&cancel,&mut progress)?};
                            if cancel.load(Ordering::Relaxed){return Ok(());}
                            update(&state,|view|{view.modal_input=Some(Arc::new(input));view.modal_result=Some(Arc::new(result));
                                view.status="模态识别与质量校核完成".into();});
                            Ok(())
                        }));
                    }
                    Request::RemoveModalModes { request, expected, rows } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let current = state.lock().unwrap_or_else(|e| e.into_inner()).modal_result.clone();
                        if !current.as_ref().is_some_and(|result| !result.is_historical() && Arc::ptr_eq(result, &expected)) {
                            return Err(Error::Invalid("模态结果已变化，请重新选择".into()));
                        }
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在更新模态拟合…".into(); });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            let input = vna_core::modal::prepare(&request.measurements, request.driving_index, &request.settings)?;
                            let result = vna_core::modal::remove_modes(&input, &expected, &rows, &cancel,
                                &mut |percent, text| update(&state, |view| view.status = format!("{text} {percent}%")))?;
                            if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            update(&state, |view| {
                                view.status = if result.modes.is_empty() { "已清空拟合模态" } else { "剩余模态已重新拟合" }.into();
                                view.modal_input = Some(Arc::new(input));
                                view.modal_result = Some(Arc::new(result));
                            });
                            Ok(())
                        }));
                    }
                    Request::ModalCandidates{request} | Request::BackgroundModalCandidates{request}=>{
                        if host.is_some()||offline.is_some(){
                            if background_modal_candidates { return Ok(()); }
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在搜索模态候选…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            let result = match vna_core::modal::candidates::execute(&request,&cancel,
                                &mut|percent,text|update(&state,|view|view.status=format!("{text} {percent}%"))) {
                                Ok(result) => result,
                                Err(error) if background_modal_candidates && !cancel.load(Ordering::Relaxed) => {
                                    update(&state, |view| {
                                        view.status = format!("数据已加载 · 自动找峰未完成：{error}");
                                    });
                                    return Ok(());
                                }
                                Err(error) => return Err(error),
                            };
                            if cancel.load(Ordering::Relaxed){return Ok(());}
                            update(&state,|view|{view.modal_candidates=Some(Arc::new(result));view.status="模态候选搜索完成".into();});
                            Ok(())
                        }));
                    }
                    Request::ModalLocal{request,frequency}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在拟合局部预览…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            let input=vna_core::modal::prepare(&request.measurements,request.driving_index,&request.settings)?;
                            let result=vna_core::modal::fit_local(&input,frequency,&cancel,
                                &mut|percent,text|update(&state,|view|view.status=format!("{text} {percent}%")))?;
                            if cancel.load(Ordering::Relaxed){return Ok(());}
                            update(&state,|view|{view.modal_local_input=Some(Arc::new(input));view.modal_local=Some(Arc::new(result));
                                view.status="局部振型拟合完成，仅供预览".into();});
                            Ok(())
                        }));
                    }
                    Request::LoadModalSession { path, previous_dataset_ids } => {
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在恢复模态会话…".into();});
                        let state=state.clone();
                        let workspace = workspace.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            modal_session::load(&path, &previous_dataset_ids, &state, &workspace, &cancel)
                        }));
                    }
                    Request::SaveModalSession { path, draft, lines, source_paths } => {
                        if host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        let snapshot = state.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            view.status = "正在保存模态会话…".into();
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            let results = snapshot.modal_results_for(&draft);
                            let mut sources = draft.embedded_sources;
                            let mut autospectra = draft.embedded_autospectra;
                            let source_keys: std::collections::BTreeSet<_> = source_paths.iter().map(String::as_str)
                                .chain(draft.measurements.iter().map(|value| value.file_name.as_str()))
                                .chain(draft.geometry_points.iter().map(|row| row.file_name.as_str()))
                                .map(vna_formats::modal::file_key).collect();
                            let mut analysis_sources = Vec::new();
                            let mut analysis_indices = std::collections::BTreeMap::new();
                            for entry in &snapshot.datasets {
                                if cancel.load(Ordering::Relaxed) { return Ok(()); }
                                let identity = vna_formats::modal::file_key(&entry.source.to_string_lossy());
                                if !source_keys.contains(&identity) { continue; }
                                if let Some(recorded) = entry.recorded_vna.as_deref() {
                                    let source = vna_formats::modal::AnalysisArchiveSource {
                                        path: &entry.source, dataset: &entry.dataset, recorded,
                                        readme: entry.readme.as_deref(), notes: &entry.notes,
                                    };
                                    if let Some(&index) = analysis_indices.get(&identity) {
                                        if entry.dataset.metadata.contains_key("modal_session_source") {
                                            analysis_sources[index] = source;
                                        }
                                    } else {
                                        analysis_indices.insert(identity.clone(), analysis_sources.len());
                                        analysis_sources.push(source);
                                    }
                                }
                                if !sources.iter().any(|source| vna_formats::modal::file_key(&source.file_name) == identity) {
                                    let catalog = crate::modal_inputs::file_measurements(&snapshot, entry)
                                        .into_iter().filter(|value| vna_formats::point_map::channel_number(&value.response_key).is_some());
                                    Arc::make_mut(&mut sources).extend(catalog);
                                }
                                if !autospectra.iter().any(|source| vna_formats::modal::file_key(&source.file_name) == identity) {
                                    Arc::make_mut(&mut autospectra).extend(crate::modal_inputs::file_autospectra(&snapshot, entry));
                                }
                            }
                            if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            let document = vna_formats::modal::Document {
                                measurements: draft.measurements,
                                included: draft.included,
                                driving: draft.driving,
                                embedded_sources: sources,
                                embedded_autospectra: autospectra,
                                reference_axis: draft.reference_axis,
                                file_options: draft.file_options,
                                identification_controls: draft.identification_controls,
                                candidate_list: draft.candidate_list,
                                settings: draft.settings,
                                candidate_settings: draft.candidate_settings,
                                lines,
                                line_rows: draft.line_rows,
                                camera: draft.camera,
                                preview_views: draft.preview_views,
                                local_frequency_hz: draft.local_frequency_hz,
                                geometry_points: draft.geometry_points,
                                point_order: draft.point_order,
                                identified: results.identified,
                                candidates: results.candidates,
                                local: results.local,
                                ..Default::default()
                            };
                            vna_formats::modal::save_with_analysis(&path, &document, &analysis_sources)?;
                            if !cancel.load(Ordering::Relaxed) {
                                update(&state, |view| view.status = "模态会话已保存".into());
                            }
                            Ok(())
                        }));
                    }
                    Request::ExportModalShape { path, scene, phase, gif_frames } => {
                        if host.is_some() || offline.is_some() {
                            return Err(Error::Invalid("请先停止当前任务".into()));
                        }
                        update(&state, |view| {
                            view.busy = true;
                            view.error = None;
                            view.status = "正在导出模态图像…".into();
                        });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            if cancel.load(Ordering::Relaxed) { return Ok(()); }
                            if let Some(count) = gif_frames {
                                crate::modal_gif::write(&path, &scene, count, &cancel, |frame| {
                                    update(&state, |view| view.status = format!("正在导出 GIF · {frame}/{count}"));
                                })?;
                            } else {
                                crate::shape_window::write_scene_image(&path, &scene, [960, 640], phase)?;
                            }
                            if !cancel.load(Ordering::Relaxed) {
                                update(&state, |view| view.status = "模态图像已导出".into());
                            }
                            Ok(())
                        }));
                    }
                    Request::SaveModalResult{path}=>{
                        if host.is_some()||offline.is_some(){return Err(Error::Invalid("请先停止当前任务".into()));}
                        let snapshot=state.lock().unwrap_or_else(|e|e.into_inner()).clone();
                        let input=snapshot.modal_input.ok_or_else(||Error::Invalid("没有可导出的模态输入".into()))?;
                        let result=snapshot.modal_result.ok_or_else(||Error::Invalid("没有可导出的识别结果".into()))?;
                        if result.is_historical() { return Err(Error::Invalid("历史结果需重新识别后导出".into())); }
                        if result.modes.is_empty() { return Err(Error::Invalid("没有可导出的拟合模态".into())); }
                        update(&state,|view|{view.busy=true;view.error=None;view.status="正在导出模态识别结果…".into();});
                        let state=state.clone();
                        offline=Some(OfflineTask::spawn(move|cancel|{
                            vna_formats::modal::export_identification(&path, &input, &result,
                                || cancel.load(Ordering::Relaxed))?;
                            if !cancel.load(Ordering::Relaxed){update(&state,|view|view.status="模态识别结果已导出".into());}
                            Ok(())
                        }));
                    }
                    Request::ExportModalReconstruction { path, channel, quantity, expected } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let current = state.lock().unwrap_or_else(|e| e.into_inner()).modal_result.clone();
                        if !current.as_ref().is_some_and(|result| !result.is_historical() && Arc::ptr_eq(result, &expected)) {
                            return Err(Error::Invalid("模态结果已变化，请重新识别后导出".into()));
                        }
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在导出重构 FRF…".into(); });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            vna_formats::modal::export_reconstruction(&path, &expected, channel, quantity,
                                || cancel.load(Ordering::Relaxed))?;
                            update(&state, |view| view.status = "重构 FRF 已导出".into());
                            Ok(())
                        }));
                    }
                    Request::ExportModalCandidates { path, request } => {
                        if host.is_some() || offline.is_some() { return Err(Error::Invalid("请先停止当前任务".into())); }
                        let result = state.lock().unwrap_or_else(|e| e.into_inner()).modal_candidates.clone()
                            .ok_or_else(|| Error::Invalid("没有可导出的模态候选".into()))?;
                        update(&state, |view| { view.busy = true; view.error = None; view.status = "正在导出模态候选…".into(); });
                        let state = state.clone();
                        offline = Some(OfflineTask::spawn(move |cancel| {
                            vna_formats::modal::export_candidates(&path, &request, &result, || cancel.load(Ordering::Relaxed))?;
                            update(&state, |view| view.status = "模态候选已导出".into());
                            Ok(())
                        }));
                    }
                    Request::Shutdown => {
                        shutdown = true;
                        discovery = None;
                        if let Some(task) = &offline { task.cancel.store(true, Ordering::Relaxed); }
                        if let Some(host) = &mut host { host.close()?; }
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                update(&state, |view| {
                    mark_failed(view, error.to_string());
                    view.busy = offline.is_some() || host.is_some();
                    if querying { view.device_query_revision += 1; }
                });
            }
        }
        if let Some(task) = &offline {
            let completed = match task.done.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(Error::Invalid("Offline worker terminated unexpectedly".into()))),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = completed {
                if task.cancel_batch.is_some() {
                    update(&state, |view| {
                        if let Some(report) = &mut view.derivation_report {
                            let report = Arc::make_mut(report);
                            report.finished = true;
                            for row in &mut report.rows {
                                if task.cancel.load(Ordering::Relaxed)
                                    && !matches!(row.status, BatchStep::Failed(_) | BatchStep::Cancelled) {
                                    row.status = BatchStep::Cancelled;
                                } else if let Err(error) = &result {
                                    if !matches!(row.status, BatchStep::Failed(_) | BatchStep::Cancelled) {
                                        row.status = BatchStep::Failed(error.to_string());
                                    }
                                }
                            }
                            view.status = report.summary();
                        }
                    });
                }
                if task.cancel.load(Ordering::Relaxed) {
                    update(&state, |view| {
                        view.busy = false;
                        view.error = None;
                        if !view.load_report.as_ref().is_some_and(|report| report.finished && view.status == report.summary()) {
                            view.status = "已取消".into();
                        }
                    });
                } else {
                    match result {
                        Ok(()) => update(&state, |view| view.busy = false),
                        Err(error) => fail(&state, error),
                    }
                }
                offline = None;
            }
        }
        if let Some(devices) = discovery.as_mut().and_then(HardwareDiscovery::poll) {
            discovery = None;
            update(&state, |view| {
                view.devices.clone_from(&devices);
                view.detected_hardware = Some(devices.into());
                if view.last_hardware_connection.as_ref().is_some_and(|(target, _)| target.backend != "netdaq") {
                    view.last_hardware_connection = None;
                }
            });
        }
        if let Some(current) = &mut host {
            let mut remove = false;
            // Recheck control requests even when acquisition keeps the pipe full.
            for _ in 0..8 {
                let Ok(message) = current.output.try_recv() else { break };
                let result: Result<()> = (|| {
                    match message {
                        HostMessage::Event(Event::Ready) => {
                            if let Some(command) = pending.take().filter(|_| current.closing.is_none()) {
                                current.send(&command)?;
                            }
                        }
                        HostMessage::Event(Event::Configured { actual_sample_rate, replay_channels }) => {
                            if current.closing.is_some() { return Ok(()); }
                            if !actual_sample_rate.is_finite() || actual_sample_rate <= 0.0 {
                                return Err(Error::Backend("Device returned an invalid actual sample rate".into()));
                            }
                            if let Some(value) = &mut processing {
                                value.configure_source(actual_sample_rate, replay_channels)?;
                                update(&state, |view| view.session = value.session.clone());
                            }
                            current.send(&Command::Start)?;
                        }
                        HostMessage::Event(Event::Started) if current.closing.is_none() => update(&state, |view| {
                            current.observe_connection(view, true);
                            view.hardware_stop_uncertain = false;
                            view.running = true; view.busy = offline.is_some(); view.status = "采集中".into();
                        }),
                        HostMessage::Frame(frame) => {
                            if let Some(processing) = &mut processing {
                                if processing.consume(frame, &state, &mut usb_baselines, rolling_preview)? && current.closing.is_none() {
                                    match current.close() {
                                        Ok(()) => update(&state, |view| {
                                            view.acquisition_can_stop = false;
                                            view.busy = true;
                                            view.status = "平均已完成，正在停止…".into();
                                        }),
                                        // A paced replay can close its input while its EOF events are still queued.
                                        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::BrokenPipe => (),
                                        Err(error) => return Err(error),
                                    }
                                }
                            }
                        }
                        HostMessage::Event(Event::Devices { devices }) => {
                            update(&state, |view| {
                                if view.last_hardware_connection.as_ref().is_some_and(|(target, _)| target.backend != "netdaq") {
                                    view.last_hardware_connection = None;
                                }
                                view.devices = devices;
                                view.status = "设备查询完成".into();
                            });
                            current.close()?;
                        }
                        HostMessage::Event(Event::NetDaqProbed { report }) => {
                            if current.closing.is_some() { return Ok(()); }
                            update(&state, |view| {
                                current.observe_connection(view, true);
                                view.status = format!("NetDAQ 设备描述  {}", report.descriptor_hex);
                                view.netdaq_probe = Some(Arc::new(report));
                            });
                            current.send(&Command::Close)?;
                            current.closing = Some(Instant::now());
                        }
                        HostMessage::Event(Event::UsbProbed { report }) => {
                            if current.closing.is_none() {
                                update(&state, |view| {
                                    if let Some(report) = report {
                                        current.observe_connection(view, true);
                                        view.usb_probe = Some(Arc::new(report));
                                        view.status = "USB 只读探测完成".into();
                                    }
                                });
                                current.send(&Command::Close)?;
                                current.closing = Some(Instant::now());
                            }
                        }
                        HostMessage::Event(Event::Stopped) => {
                            update(&state, |view| {
                                view.acquisition_can_stop = false;
                                view.running = false;
                                view.busy = true;
                            });
                            if let Some(value) = &mut processing { value.finish(None)?; }
                            update(&state, |view| {
                                if view.error.is_none() { view.status = "已停止".into(); }
                            });
                        }
                        HostMessage::Event(Event::Closed) => { remove = true; }
                        HostMessage::Event(Event::Error { message, device_state_uncertain }) => {
                            update(&state, |view| {
                                view.acquisition_can_stop = false;
                                current.observe_connection(view, false);
                                view.hardware_stop_uncertain |= device_state_uncertain;
                            });
                            if processing.as_ref().is_some_and(|value| value.quality.backend() == "usb") { usb_baselines.clear(); }
                            if let Some(value) = &mut processing { value.finish(Some(&message))?; }
                            let message = if device_state_uncertain { format!("{message}\n设备停止状态未确认，请检查设备后再开始。") } else { message };
                            fail_host(&state, message, processing.is_some());
                            if current.close().is_err() {
                                remove = true;
                            }
                        }
                        HostMessage::Error(message) => {
                            if current.closing.is_none() {
                                update(&state, |view| {
                                    view.acquisition_can_stop = false;
                                    current.observe_connection(view, false);
                                });
                                if processing.as_ref().is_some_and(|value| value.quality.backend() == "usb") { usb_baselines.clear(); }
                                if let Some(value) = &mut processing { value.finish(Some(&message))?; }
                                fail_host(&state, message, processing.is_some());
                            }
                            remove = true;
                        }
                        _ => {}
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    update(&state, |view| {
                        view.acquisition_can_stop = false;
                        current.observe_connection(view, false);
                    });
                    if processing.as_ref().is_some_and(|value| value.quality.backend() == "usb") { usb_baselines.clear(); }
                    fail_host(&state, &error, processing.is_some());
                    if let Some(value) = &mut processing { let _ = value.finish(Some(&error.to_string())); }
                    if current.close().is_err() {
                        remove = true;
                    }
                }
            }
            if let Some(started) = current.closing {
                let usb_query = manual_query && current.hardware.as_ref().is_some_and(|target| target.backend == "usb");
                let timeout = if usb_query { Duration::from_secs(22) } else { Duration::from_secs(5) };
                if started.elapsed() > timeout {
                    if usb_query {
                        update(&state, |view| view.status = "正在等待 USB 驱动释放查询接口…".into());
                        current.closing = Some(Instant::now());
                        continue;
                    }
                    if processing.as_ref().is_some_and(|value| value.quality.backend() == "usb") { usb_baselines.clear(); }
                    let message = "设备宿主未确认关闭，界面保持响应。请检查设备状态；记录已标记不完整。";
                    fail_host(&state, message, processing.is_some());
                    if let Some(value) = &mut processing { let _ = value.finish(Some("Acquisition host did not stop in time")); }
                    // Do not kill a process while an old USB driver may still own its buffers.
                    update(&state, |view| {
                        current.observe_connection(view, false);
                        view.hardware_stop_uncertain |= current.hardware.is_some();
                        view.acquisition_can_stop = false;
                        view.running = false;
                    });
                    current.closing = Some(Instant::now());
                }
            }
            if remove {
                let _=current.process.try_wait();
                let acquired = processing.is_some();
                let quality = if let Some(mut value) = processing.take() {
                    let incomplete = state.lock().unwrap_or_else(|e|e.into_inner()).running;
                    let _ = value.finish(if incomplete { Some("Acquisition host exited unexpectedly") } else { None });
                    value.quality.report(value.started.elapsed().as_secs_f64()).map(Arc::new)
                } else { None };
                host = None; pending = None;
                update(&state, |view| {
                    if quality.is_some() { view.acquisition_quality = quality; }
                    if acquired {
                        if let Some(progress) = &mut view.average_progress { progress.finish(); }
                    }
                    view.acquisition_can_stop = false;
                    view.running = false; view.busy = offline.is_some();
                    if manual_query { view.device_query_revision += 1; }
                });
                manual_query = false;
            }else if current.closing.is_none(){
                if let Some(value)=&mut processing{value.tick(&state);}
            }
        }
        if shutdown && host.is_none() && offline.is_none() { break; }
    }
}

fn mimo_operation(request:MimoRequest,workspace:&Arc<Mutex<vna_core::workspace::Workspace>>,
    state:&Arc<Mutex<Snapshot>>,snapshot:&Snapshot,cancel:&AtomicBool)->Result<()> {
    use vna_core::coupling::{self,Direction};
    if cancel.load(Ordering::Relaxed){return Ok(());}
    let mut candidate=workspace.lock().unwrap_or_else(|e|e.into_inner()).clone();
    let mut model=snapshot.mimo_model.clone();
    let mut result=snapshot.mimo_result.clone();
    let mut changed=false;
    let mut progress=|current,total|update(state,|view|view.status=format!("耦合计算 {current}/{total}…"));
    let recording = snapshot.datasets.iter().find(|entry| {
        Some(entry.id) == snapshot.active_dataset && entry.requires_recording_spectra(&entry.options)
    });
    let status=match request {
        MimoRequest::Estimate{inputs,outputs,options}=>{
            let analysis=snapshot.analysis.as_ref().ok_or_else(||Error::Invalid("请先打开数据并完成离线处理".into()))?;
            let estimated = if let Some(entry) = recording {
                let (reader, range) = recording_spectra_source(entry, &analysis.options, cancel)?;
                coupling::estimate_recording(analysis, &entry.dataset, range, &inputs, &outputs, &options,
                    recording_samples(reader, cancel), cancel, &mut progress)?
            } else {
                coupling::estimate(analysis, &inputs, &outputs, &options, cancel, &mut progress)?
            };
            coupling::transfer_curves(&estimated,&mut candidate)?;
            result = estimated.estimate.as_ref().map(|estimate|
                Arc::new(coupling::Evaluation::measured_output(estimate.output_psd.clone())));
            model=Some(Arc::new(estimated));changed=true;"联合传递矩阵已加入工作区".into()
        }
        MimoRequest::Assemble { title, input_units, output_units, ids, path, options } => {
            let assembled = MimoAssembly { title, input_units, output_units, ids, path, options }
                .build(&candidate, cancel, &mut progress)?;
            let bins = assembled.transfer()?.frequencies.len();
            let phase_note = if assembled.has_complete_phase() { "" } else { " · 仅支持独立 PSD 运算" };
            model = Some(Arc::new(assembled));
            result = None;
            format!("FRF 耦合模型已建立，共 {bins} 个频点{phase_note}")
        }
        request @ (MimoRequest::Evaluate { .. } | MimoRequest::AssembleAndEvaluate { .. }) => {
            let (target, direction, floor) = match request {
                MimoRequest::Evaluate { target, direction, floor } => (target, direction, floor),
                MimoRequest::AssembleAndEvaluate { assembly, target, direction, floor } => {
                    model = Some(Arc::new(assembly.build(&candidate, cancel, &mut progress)?));
                    (target, direction, floor)
                }
                _ => unreachable!("the enclosing branch accepts only MIMO evaluation requests"),
            };
            let model=model.as_ref().ok_or_else(||Error::Invalid("请先估计或打开耦合模型".into()))?;
            if direction == Direction::Inverse && !model.has_complete_phase()
                && !matches!(&target, MimoTarget::ImportedPsd { .. })
            {
                return Err(Error::Invalid("完整相关矩阵反推需要包含相位的传递矩阵".into()));
            }
            let mut source_files = Vec::new();
            let (computed, parents) = match target {
                MimoTarget::Channels(channels) => {
                    let analysis = snapshot.analysis.as_ref()
                        .ok_or_else(|| Error::Invalid("请先打开目标数据".into()))?;
                    let evaluation = if let Some(entry) = recording {
                        let (reader, range) = recording_spectra_source(entry, &analysis.options, cancel)?;
                        coupling::evaluate_recording(model, analysis, &entry.dataset, range, &channels, direction,
                            floor, recording_samples(reader, cancel), cancel, &mut progress)?
                    } else {
                        coupling::evaluate(model, analysis, &channels, direction, floor, cancel, &mut progress)?
                    };
                    (evaluation, vec![])
                }
                target @ (MimoTarget::Psd(_) | MimoTarget::ImportedPsd { .. }) => {
                    let (sources, settings) = match target {
                        MimoTarget::Psd(sources) => (sources, None),
                        MimoTarget::ImportedPsd { sources, settings } => (sources, Some(settings)),
                        _ => unreachable!(),
                    };
                    let units = if direction == Direction::Forward { &model.input_units } else { &model.output_units };
                    if sources.len() != units.len() || sources.iter().enumerate().any(|(index, source)| {
                        !matches!(source, MimoPsdSource::Vc(_)) && sources[..index].contains(source)
                    }) {
                        return Err(Error::Invalid("请选择与模型轴顺序对应且互不重复的 PSD 通道或曲线".into()));
                    }
                    let mut prepared = Vec::with_capacity(sources.len());
                    let mut parents = Vec::new();
                    for (&source, unit) in sources.iter().zip(units) {
                        let curve = match source {
                            MimoPsdSource::Dataset { id, channel } => {
                                let settings = settings.as_ref().ok_or_else(|| Error::Invalid("缺少目标 PSD 的主处理参数".into()))?;
                                let entry = snapshot.datasets.iter().find(|entry| entry.id == id)
                                    .ok_or_else(|| Error::Invalid("目标 PSD 数据集已关闭".into()))?;
                                let curve = mimo_dataset::curve(snapshot, entry, channel, unit, settings, cancel)?;
                                parents.extend(curve.provenance.parent_ids.iter().copied());
                                source_files.extend(curve.provenance.source_files.iter().cloned());
                                Some(curve)
                            }
                            MimoPsdSource::Workspace(id) => { parents.push(id); None }
                            MimoPsdSource::Vc(_) => None,
                        };
                        prepared.push(curve);
                    }
                    let inputs = sources.iter().zip(&prepared).map(|(source, curve)| match *source {
                        MimoPsdSource::Vc(level) => Ok(coupling::PsdInput::Vc(level)),
                        MimoPsdSource::Workspace(id) => candidate.curve(id).map(coupling::PsdInput::Curve)
                            .map_err(|_| Error::Invalid("目标 PSD 曲线已不存在".into())),
                        MimoPsdSource::Dataset { .. } => curve.as_ref().map(coupling::PsdInput::DatasetCurve)
                            .ok_or_else(|| Error::Invalid("目标 PSD 通道已不存在".into())),
                    }).collect::<Result<Vec<_>>>()?;
                    let automatic = direction == Direction::Inverse && settings.is_some();
                    let correlated = if automatic && model.has_complete_phase() {
                        match (settings.as_ref(), sources.as_slice(), prepared.as_slice()) {
                            (Some(settings), [
                                MimoPsdSource::Dataset { id, channel: x },
                                MimoPsdSource::Dataset { id: y_id, channel: y },
                                MimoPsdSource::Dataset { id: z_id, channel: z },
                            ], [Some(a), Some(b), Some(c)]) if id == y_id && id == z_id => {
                                let entry = snapshot.datasets.iter().find(|entry| entry.id == *id)
                                    .ok_or_else(|| Error::Invalid("目标 PSD 数据集已关闭".into()))?;
                                mimo_dataset::correlated(snapshot, entry, model, [*x, *y, *z], [a, b, c],
                                    settings, floor, cancel, &mut progress)?
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let computed = if let Some((evaluation, ids)) = correlated {
                        parents.extend(ids);
                        evaluation
                    } else {
                        let direction = if automatic { Direction::InverseIndependent } else { direction };
                        coupling::evaluate_psd(model, &inputs, direction, floor, cancel, &mut progress)?
                    };
                    parents.dedup();
                    source_files.dedup();
                    (computed, parents)
                }
                MimoTarget::ArchivedChannels(indices) => {
                    let entry = snapshot.datasets.iter().find(|entry| Some(entry.id) == snapshot.active_dataset)
                        .ok_or_else(|| Error::Invalid("请先打开含实测互谱的测量文件".into()))?;
                    let gains = crate::plot_data::ArchivedGains::new(entry);
                    let channels = indices.iter().map(|&index| {
                        let name = entry.archived_channels().get(index)
                            .ok_or_else(|| Error::Invalid("存档通道不在当前数据集中".into()))?;
                        let number = entry.archived_channel_number(index)
                            .ok_or_else(|| Error::Invalid("存档通道编号无效".into()))?;
                        Ok(coupling::ArchivedChannel { number, name: entry.channel_label(name), gain: gains.channel(name) })
                    }).collect::<Result<Vec<_>>>()?;
                    let curves: Vec<_> = entry.archived_spectra.iter().filter_map(|&id| candidate.curve(id).ok()).collect();
                    let result = coupling::evaluate_archived(model, &channels, &curves, direction, floor, cancel, &mut progress)?;
                    (result, curves.iter().map(|curve| curve.id).collect())
                }
            };
            let mut curves = coupling::evaluation_curves(model, &computed, &parents, cancel)?;
            for curve in &mut curves {
                for path in &source_files {
                    if !curve.provenance.source_files.contains(path) {
                        curve.provenance.source_files.push(path.clone());
                    }
                }
            }
            candidate.add_curves(curves)?;
            let frequency = &computed.spectrum.frequencies;
            let label = match computed.direction {
                Some(Direction::Forward) => "正向预测",
                Some(Direction::Inverse) if computed.archived_channels.is_some() => "实测互谱反推及校核",
                Some(Direction::Inverse) => "完整互谱反推及校核",
                _ => "独立输入反推及校核",
            };
            let band = format!("{label}已加入工作区 · {:.4}–{:.4} Hz · {} 点",
                frequency[0], frequency.last().unwrap(), frequency.len());
            result=Some(Arc::new(computed));changed=true;band
        }
        MimoRequest::Synthesize { group, sample_rate, count, seed } => {
            let model = model.as_ref().ok_or_else(|| Error::Invalid("请先建立耦合模型".into()))?;
            let result = result.as_ref().ok_or_else(|| Error::Invalid("请先计算 PSD 矩阵".into()))?;
            if !result.can_synthesize(model, group) {
                return Err(Error::Invalid("重建响应时程需要包含相位的完整传递矩阵".into()));
            }
            let spectrum = result.matrix(group).ok_or_else(|| Error::Invalid("当前结果没有重建响应矩阵".into()))?;
            let (names, units) = result.axes(model, group);
            let values = vna_core::mimo::synthesize(spectrum, sample_rate, count, seed, cancel, &mut progress)?;
            if values.len() != names.len() || names.len() != units.len() {
                return Err(Error::Invalid("PSD 矩阵与结果通道不匹配".into()));
            }
            let time: Vec<_> = (0..count).map(|index| index as f64 / sample_rate).collect();
            let label = match (group, result.verification.is_some()) {
                (coupling::MatrixGroup::Reconstructed, _) => "重建响应",
                (_, true) => "反推输入",
                _ => "输出",
            };
            let curves = values.into_iter().zip(names.iter().zip(units)).map(|(y, (name, unit))| {
                use vna_core::{ground::RealCurve, traces::TraceKind, workspace::{CurveData, Provenance, WorkspaceCurve}};
                WorkspaceCurve {
                    id: 0, name: format!("MIMO {label}合成时程 · {name}"), trace: TraceKind::Time, unit: unit.clone(),
                    data: CurveData::real(RealCurve { x: time.clone(), y }),
                    provenance: Provenance {
                        description: "MIMO PSD 矩阵合成时程".into(),
                        metadata: [("synthetic".into(), true.into()), ("sample_rate_hz".into(), sample_rate.into()),
                            ("seed".into(), seed.into())].into(),
                        ..Default::default()
                    },
                    nonpositive_clipped: false,
                }
            }).collect();
            candidate.add_curves(curves)?;
            changed = true;
            format!("已生成 {} 条时程，每条 {count} 点", names.len())
        }
        MimoRequest::Open{path}=>{
            let file=std::fs::File::open(path)?;
            if file.metadata()?.len()>512*1024*1024 {return Err(Error::Invalid("耦合模型文件超过 512 MiB".into()));}
            let loaded:coupling::Model=serde_json::from_reader(std::io::BufReader::new(file))?;
            loaded.validate()?;
            coupling::transfer_curves(&loaded,&mut candidate)?;
            model=Some(Arc::new(loaded));result=None;changed=true;"耦合模型已打开".into()
        }
        MimoRequest::Save{path}=>{
            let model=model.as_ref().ok_or_else(||Error::Invalid("没有可保存的耦合模型".into()))?;
            vna_formats::session::atomic_write(&path,|file|{serde_json::to_writer(file,model.as_ref())?;Ok(())})?;
            "耦合模型已保存".into()
        }
        MimoRequest::SaveResult{path}=>{
            let result=result.as_ref().ok_or_else(||Error::Invalid("没有可导出的完整矩阵".into()))?;
            let model = model.as_ref().ok_or_else(|| Error::Invalid("当前结果缺少耦合模型".into()))?;
            #[derive(serde::Serialize)]
            struct Export<'a> {
                #[serde(flatten)]
                result: &'a coupling::Evaluation,
                model_title: &'a str,
                input_names: &'a [String],
                input_units: &'a [String],
                output_names: &'a [String],
                output_units: &'a [String],
                transfer_phase_complete: bool,
            }
            let export = Export { result, model_title: &model.title, input_names: &model.input_names,
                input_units: &model.input_units, output_names: &model.output_names, output_units: &model.output_units,
                transfer_phase_complete: model.has_complete_phase() };
            vna_formats::session::atomic_write(&path, |file| { serde_json::to_writer(file, &export)?; Ok(()) })?;
            if model.has_complete_phase() { "完整复数 PSD 矩阵已导出" }
            else { "独立 PSD 结果已导出" }.into()
        }
        MimoRequest::ExportPsd { path, group, axis, display } => {
            let result = result.as_ref().ok_or_else(|| Error::Invalid("没有可导出的 PSD 结果".into()))?;
            let model = model.as_ref().ok_or_else(|| Error::Invalid("当前结果缺少耦合模型".into()))?;
            let options = crate::mimo_display::PlotOptions {
                mode: crate::mimo_display::ResultMode::Psd,
                scope: crate::mimo_display::ResultScope::Axis(group, axis), display,
            };
            let plot = crate::mimo_display::PlotData::calculate(model, result, options, cancel)?;
            crate::mimo_display::write(&path, &plot, cancel)?;
            "当前 PSD 曲线已导出".into()
        }
    };
    if cancel.load(Ordering::Relaxed){return Ok(());}
    let undo=candidate.can_undo();let redo=candidate.can_redo();
    let document=Arc::clone(&candidate.document);
    if changed{*workspace.lock().unwrap_or_else(|e|e.into_inner())=candidate;}
    update(state,|view|{
        if changed{view.workspace=document;view.workspace_can_undo=undo;view.workspace_can_redo=redo;}
        if !result.as_ref().is_some_and(|result| view.mimo_plot.as_ref().is_some_and(|plot| plot.belongs_to(result))) {
            view.mimo_plot = None;
        }
        view.mimo_model=model;view.mimo_result=result;view.status=status;
    });
    Ok(())
}

fn apply_workspace_db_profile(
    candidate: &mut vna_core::workspace::Workspace, command: vna_core::workspace::Command,
    snapshot: &Snapshot, cancel: &AtomicBool,
) -> Result<Option<Arc<BTreeMap<u64, vna_core::workspace::DerivationPsdBasis>>>> {
    let Some(id) = candidate.execute(command)? else { return Ok(None) };
    if candidate.curve(id)?.trace != vna_core::traces::TraceKind::Frf || snapshot.last_derivation_ids.is_empty() {
        return Ok(None);
    }
    let mut bases = (*snapshot.derivation_psd).clone();
    let measured_input = |document: &_, input: &_| {
        crate::workspace_display::measured_derivation_input(document, input, &snapshot.datasets)
    };
    candidate.refresh_transfer_results(id, &snapshot.last_derivation_ids, &mut bases,
        &measured_input, || cancel.load(Ordering::Relaxed))?;
    Ok(Some(Arc::new(bases)))
}

fn prepare_batch_datasets(
    snapshot: &Snapshot,
    targets: &[vna_core::workspace::DerivationTarget],
    settings: &crate::workspace_input::BatchSettings,
    source: Option<crate::workspace_input::DerivationSource>,
    automatic_coherence: bool,
    state: &Arc<Mutex<Snapshot>>,
    cancel: &AtomicBool,
) -> Result<(Snapshot, BTreeMap<u64, String>)> {
    use vna_core::{ground::Quantity, workspace::DerivationTarget};
    let mut prepared = snapshot.clone();
    let mut errors = BTreeMap::new();
    let reference = snapshot.dataset.as_deref().filter(|data| !data.values.is_empty());
    let mut cached: usize = snapshot.datasets.iter()
        .flat_map(|entry| &entry.dataset.values).map(Vec::len).sum();
    for entry in &mut prepared.datasets {
        let transfer = source.is_some_and(|source| source.uses_time_dataset(entry.id));
        let coherence = automatic_coherence && source.is_some_and(|source| source.coherence_needs_time(snapshot, entry));
        let target = targets.iter().any(|target| {
            matches!(target, DerivationTarget::Dataset { dataset, .. } if *dataset == entry.id)
        });
        if entry.dataset.values.is_empty() || !(transfer || target || coherence) || cancel.load(Ordering::Relaxed) {
            continue;
        }
        let reference = reference.unwrap_or(&entry.dataset);
        let mut options = crate::workspace_input::options_for_selected_source(
            &settings.analysis, reference, entry, false,
        );
        options.quantity = Quantity::Original;
        if options == entry.options && !entry.needs_recording_spectra(&options) {
            continue;
        }
        let mut next = entry.clone();
        let result = reanalyze_selection(&mut next, options, state, cancel).and_then(|()| {
            let previous: usize = entry.dataset.values.iter().map(Vec::len).sum();
            let current: usize = next.dataset.values.iter().map(Vec::len).sum();
            let total = cached.saturating_sub(previous) + current;
            if total > 16_000_000 {
                return Err(Error::Invalid("所选记录区间超过当前工程容量".into()));
            }
            cached = total;
            Ok(())
        });
        match result {
            Ok(()) => *entry = next,
            Err(error) if transfer => return Err(error),
            Err(error) => { errors.insert(entry.id, error.to_string()); }
        }
    }
    Ok((prepared, errors))
}

fn same_derivation_source(
    existing: &vna_core::workspace::WorkspaceCurve,
    source: &vna_core::workspace::WorkspaceCurve,
) -> bool {
    existing.trace == source.trace && existing.unit == source.unit
        && existing.provenance.source_files == source.provenance.source_files
        && existing.provenance.analysis_options == source.provenance.analysis_options
        && existing.provenance.metadata == source.provenance.metadata
        && existing.data == source.data
}

fn workspace_operation(request:WorkspaceRequest,workspace:&Arc<Mutex<vna_core::workspace::Workspace>>,
    state:&Arc<Mutex<Snapshot>>,snapshot:&Snapshot,cancel:&AtomicBool,stop_after_target:Option<&AtomicBool>)->Result<()>{
    use vna_core::workspace::{Workspace,Command};
    if cancel.load(Ordering::Relaxed){return Ok(());}
    let mut original=workspace.lock().unwrap_or_else(|e|e.into_inner());
    let mut candidate=original.clone();
    let mut replace_document=false;
    let mut derived_ids = None;
    let mut calculated_batch = None;
    let mut batch_settings = None;
    let mut selected_batch_targets = None;
    let mut derivation_psd = None;
    let mut restored_recipe = None;
    let mut profile_receipt = None;
    let mut power_receipt = None;
    let mut power_result_status = None;
    let mut input_receipt = None;
    let status=match request{
        WorkspaceRequest::AddAnalysis{channel,trace}=>{
            let result=snapshot.analysis.as_deref().ok_or_else(||Error::Invalid("请先载入离线数据并完成计算".into()))?;
            candidate.add_analysis(result,channel,trace)?;"分析曲线已加入工作区"
        }
        WorkspaceRequest::AddDatasetCurve { dataset, source } => {
            let entry = snapshot.datasets.iter().find(|entry| entry.id == dataset)
                .ok_or_else(|| Error::Invalid("选中的数据源已关闭".into()))?;
            let mut curve = match source {
                DatasetCurveSource::Analyzed { channel, trace } => {
                    let result = entry.analysis.as_deref().ok_or_else(|| Error::Invalid("此数据源没有时域分析结果".into()))?;
                    let mut curve = Workspace::analysis_curve(result, channel, trace)?;
                    let name = &result.channels[channel].name;
                    curve.name = format!("{} · {} · {}", result.title, entry.channel_label(name), crate::controls::trace_label(trace));
                    curve.provenance.metadata.insert("analysis_dataset".into(), entry.id.into());
                    curve.provenance.metadata.insert("analysis_channel".into(), name.as_str().into());
                    curve
                }
                DatasetCurveSource::Archived { id } => {
                    let source = candidate.curve(id)?;
                    if !entry.owns_archive_curve(source) {
                        return Err(Error::Invalid("所选存档谱不属于当前数据源".into()));
                    }
                    let mut curve = source.clone();
                    crate::plot_data::ArchivedGains::new(entry).apply(&mut curve)?;
                    curve.provenance.parent_ids = vec![id];
                    curve.provenance.analysis_options = Some(entry.options.clone());
                    curve
                }
            };
            curve.provenance.source_files = vec![entry.source.to_string_lossy().into_owned()];
            candidate.add_curves(vec![curve])?;
            "数据源曲线已加入工作区"
        }
        WorkspaceRequest::SelectDerivationSource { source, ready } => {
            let mut curve = crate::workspace_input::prepare(snapshot, source, false, cancel)?;
            curve.provenance.metadata.insert("workspace_dataset_transfer".into(), true.into());
            let status = "已选择传递率曲线";
            let existing = candidate.document.curves.iter()
                .find(|existing| same_derivation_source(existing, &curve)).map(|existing| existing.id);
            if let Some(id) = existing {
                update(state, |view| {
                    view.status = status.into();
                    let _ = ready.send((view.revision + 1, id));
                });
                return Ok(());
            }
            let id = candidate.add_curves(vec![curve])?[0];
            input_receipt = Some((ready, id));
            status
        }
        WorkspaceRequest::AddCurves(curves) => {
            candidate.add_curves(curves)?;
            "地面振动分析曲线已加入工作区"
        }
        WorkspaceRequest::OperatePower { sources: [left, right], current_results, display, operation, name, committed } => {
            let source = |source| -> Result<std::borrow::Cow<'_, vna_core::workspace::WorkspaceCurve>> {
                let missing = || Error::Invalid("请先为输入A和输入B选择有效曲线".into());
                Ok(match source {
                    WorkspacePowerSource::Workspace(id) => std::borrow::Cow::Borrowed(candidate.curve(id)?),
                    WorkspacePowerSource::CurrentResult(_) | WorkspacePowerSource::HeldResult(_) => {
                        std::borrow::Cow::Borrowed(current_results.iter()
                            .find_map(|(key, curve)| (*key == source).then_some(curve)).ok_or_else(missing)?)
                    }
                    WorkspacePowerSource::Dataset { id, channel } => {
                        let entry = snapshot.datasets.iter().find(|entry| entry.id == id).ok_or_else(missing)?;
                        let channel_name = entry.dataset.channel_names.get(channel).ok_or_else(missing)?;
                        let label = format!("{} · {}", entry.dataset.title, entry.channel_label(channel_name));
                        let curve = crate::recipe_import::dataset_series(snapshot, entry, channel, &label,
                            vna_core::traces::TraceKind::Psd, cancel)?.ok_or_else(missing)?;
                        let mut curve = crate::workspace_display::apply_power_display(curve, display)?
                            .ok_or_else(missing)?;
                        curve.id = 0;
                        std::borrow::Cow::Owned(curve)
                    }
                })
            };
            let left = source(left)?;
            let right = source(right)?;
            let mut result = operation.calculate(left.as_ref(), right.as_ref(), &name)?;
            let clipped = result.nonpositive_clipped;
            let names: std::collections::HashSet<_> = candidate.document.curves.iter()
                .map(|curve| curve.name.as_str()).collect();
            if names.contains(result.name.as_str()) {
                let base = &result.name;
                result.name = (2..).map(|index| format!("{base}#{index}"))
                    .find(|name| !names.contains(name.as_str())).unwrap_or_else(|| base.clone());
            }
            let id = candidate.add_curves(vec![result])?[0];
            let name = &candidate.curve(id)?.name;
            power_result_status = Some(if clipped {
                format!("已保存到工作区：{name}（相减结果含非正值，已截断到最小正值）")
            } else { format!("已保存到工作区：{name}") });
            derived_ids = Some(vec![id]);
            power_receipt = Some(committed);
            "工作区操作完成"
        }
        WorkspaceRequest::Execute(Command::DeriveBatch(batch))=>{
            calculated_batch = Some(batch.clone());
            let (ids, bases) = candidate.derive_batch_with_display(batch, &|document, input| {
                crate::workspace_display::measured_derivation_input(document, input, &snapshot.datasets)
            }, || cancel.load(Ordering::Relaxed))?;
            derived_ids = Some(ids);
            derivation_psd = Some(Arc::new(bases));
            "工作区批量派生完成"
        }
        request @ (WorkspaceRequest::RunBatch(_) | WorkspaceRequest::RunBatchWithSettings { .. }) => {
            use vna_core::workspace::DerivationTarget;
            let (mut batch, settings) = match request {
                WorkspaceRequest::RunBatch(batch) => (batch, None),
                WorkspaceRequest::RunBatchWithSettings { batch, settings } => (batch, Some(settings)),
                _ => unreachable!(),
            };
            selected_batch_targets = Some(batch.targets.clone());
            let mut recipe_labels = BTreeMap::new();
            if settings.is_some() {
                for target in &mut batch.targets {
                    if let DerivationTarget::Curve(id) = *target {
                        if let Some((source, label)) = candidate.curve(id).ok()
                            .and_then(|curve| crate::recipe_import::live_target(snapshot, curve))
                        {
                            recipe_labels.insert((source.dataset, source.channel), label.to_owned());
                            *target = DerivationTarget::Dataset { dataset: source.dataset, channel: source.channel };
                        }
                    }
                }
            }
            let automatic_coherence = batch.options.automatic_coherence
                && batch.coherence_id.is_none() && batch.trace == vna_core::traces::TraceKind::Psd;
            let source = settings.as_ref().and_then(|settings| settings.transfer).or_else(|| {
                if !automatic_coherence { return None; }
                snapshot.source_for_transfer_curve(candidate.curve(batch.transfer).ok()?)
            });
            let prepared = settings.as_ref().map(|settings| {
                prepare_batch_datasets(snapshot, &batch.targets, settings, source, automatic_coherence, state, cancel)
            }).transpose()?;
            if cancel.load(Ordering::Relaxed) { return Ok(()); }
            let inputs = prepared.as_ref().map_or(snapshot, |(prepared, _)| prepared);
            if batch.transfer == 0 {
                batch.transfer = candidate.execute(crate::workspace_input::manual_transfer_command())?
                    .ok_or_else(|| Error::Invalid("无法创建手工传递率".into()))?;
            }
            if let Some(source) = source {
                use crate::workspace_input::DerivationSource;
                use vna_core::transfer_coherence::PROFILE_KEY;
                let failed_coherence_input = match (&prepared, source) {
                    (Some((_, errors)), DerivationSource::StoredTransfer { dataset, .. }) => errors.contains_key(&dataset),
                    _ => false,
                };
                let mut transfer = crate::workspace_input::prepare(
                    inputs, source, automatic_coherence && !failed_coherence_input, cancel,
                )?;
                transfer.provenance.metadata.insert("workspace_dataset_transfer".into(), true.into());
                let previous = candidate.curve(batch.transfer)?;
                let original = previous.db_profile_source()?;
                let same_coherence = previous.provenance.metadata.get(PROFILE_KEY) == transfer.provenance.metadata.get(PROFILE_KEY);
                let same = same_derivation_source(previous, &transfer)
                    || same_coherence && original.as_ref().is_some_and(|data| {
                        *data == transfer.data && previous.unit == transfer.unit
                            && previous.provenance.analysis_options == transfer.provenance.analysis_options
                    });
                if !same {
                    let control = previous.db_control_points();
                    let id = candidate.add_curves(vec![transfer])?[0];
                    if let Some(control) = control {
                        candidate.execute(Command::ApplyDbProfile { id, control })?;
                    }
                    batch.transfer = id;
                }
            }
            let (batch, ids, bases) = candidate.derive_selected_batch(batch, &|document, input| {
                crate::workspace_display::measured_derivation_input(document, input, &inputs.datasets)
            }, |dataset, channel, trace| {
                if let Some(error) = prepared.as_ref().and_then(|(_, errors)| errors.get(&dataset)) {
                    return Err(Error::Invalid(error.clone()));
                }
                let mut curve = crate::workspace_input::prepare_input(
                    inputs, crate::workspace_input::DatasetInput { dataset, channel }, trace, cancel,
                )?;
                if let Some(label) = recipe_labels.get(&(dataset, channel)) {
                    curve.provenance.metadata.insert("python_series_label".into(), label.as_str().into());
                }
                Ok(curve)
            }, || cancel.load(Ordering::Relaxed) || stop_after_target.is_some_and(|flag| flag.load(Ordering::Relaxed)),
            &mut |index, status| {
                update(state, |view| {
                    if let Some(report) = &mut view.derivation_report {
                        let report = Arc::make_mut(report);
                        if status == BatchStep::Running && !report.cancel_requested {
                            view.status = format!("正在批量换算 {}/{}…", index + 1, report.rows.len());
                        }
                        if let Some(row) = report.rows.get_mut(index) {
                            row.status = status;
                        }
                    }
                });
            })?;
            if ids.is_empty() {
                return Ok(());
            }
            calculated_batch = Some(batch);
            batch_settings = settings;
            derived_ids = Some(ids);
            derivation_psd = Some(Arc::new(bases));
            "工作区批量派生完成"
        }
        WorkspaceRequest::EditDbProfile { id, control, expected, committed } => {
            if !Arc::ptr_eq(&snapshot.workspace, &expected) {
                return Err(Error::Invalid("工作区已变化，请重新编辑曲线".into()));
            }
            let command = match control {
                Some(control) => Command::ApplyDbProfile { id, control },
                None => Command::ResetDbProfile { id },
            };
            derivation_psd = apply_workspace_db_profile(&mut candidate, command, snapshot, cancel)?;
            profile_receipt = Some(committed);
            "曲线编辑已应用"
        }
        WorkspaceRequest::Execute(command @ (Command::ApplyDbProfile { .. } | Command::ResetDbProfile { .. })) => {
            derivation_psd = apply_workspace_db_profile(&mut candidate, command, snapshot, cancel)?;
            "曲线编辑已应用"
        }
        WorkspaceRequest::Execute(command @ (Command::Undo | Command::Redo)) => {
            candidate.execute(command)?;
            if !snapshot.last_derivation_ids.is_empty() {
                let mut bases = (*snapshot.derivation_psd).clone();
                candidate.restore_derivation_bases(&snapshot.workspace, &snapshot.last_derivation_ids, &mut bases)?;
                derivation_psd = Some(Arc::new(bases));
            }
            "工作区历史已恢复"
        }
        WorkspaceRequest::Execute(command) => {
            let derivation = matches!(&command, Command::DerivePower { .. } | Command::DeriveTime { .. } | Command::Synthesize { .. });
            let id = candidate.execute(command)?;
            if derivation { derived_ids = Some(id.into_iter().collect()); }
            "工作区操作完成"
        }
        WorkspaceRequest::Open{path}=>{candidate=Workspace::from_document(vna_formats::workspace::load(&path)?)?;replace_document=true;"工作区已打开"}
        WorkspaceRequest::OpenRecipe { path } => {
            let prepared = vna_formats::workspace::DerivationRecipe::prepare(&path, &candidate.document,
                |label, trace| crate::recipe_import::series(snapshot, label, trace, cancel))?;
            if !prepared.curves.is_empty() { candidate.add_curves(prepared.curves)?; }
            let recipe = prepared.recipe;
            recipe.transfer.resolve(&candidate.document, vna_core::traces::TraceKind::Frf)?;
            recipe.resolve_targets(&candidate.document)?;
            if let Some(coherence) = &recipe.coherence {
                coherence.resolve(&candidate.document, vna_core::traces::TraceKind::Coherence)?;
            }
            restored_recipe = Some(Arc::new(recipe));
            "已加载处理配方，请检查数据映射后计算"
        }
        WorkspaceRequest::Save{path}=>{
            vna_formats::workspace::save(&path, &candidate.document)?;
            update(state, |view| view.status = "工作区已保存".into());
            return Ok(());
        }
        WorkspaceRequest::ImportCurve{path}=>{
            if path.extension().and_then(|v|v.to_str()).map_or(false,|v|v.eq_ignore_ascii_case("xlsx")){
                let imported=vna_formats::external_import::load(&path,&Default::default(),cancel)?;
                if imported.curves.is_empty(){return Err(Error::Invalid("此工作簿是时域数据，请使用打开数据或表格导入".into()));}
                candidate.add_curves(imported.curves)?;
            }else{
                let curve=vna_formats::workspace::import_curve(&path)?;
                candidate.execute(Command::Add{curve})?;
            }"曲线已导入"
        }
        WorkspaceRequest::ExportCurve{id,path}=>{
            vna_formats::workspace::export_curve(&path, &candidate.portable_curve(id)?)?;
            update(state, |view| view.status = "曲线已导出".into());
            return Ok(());
        }
        WorkspaceRequest::ExportCurves { ids, directory } => {
            if !(1..=128).contains(&ids.len()) {
                return Err(Error::Invalid("请选择 1 到 128 条曲线进行导出".into()));
            }
            let curves = ids.iter().map(|id| candidate.portable_curve(*id)).collect::<Result<Vec<_>>>()?;
            let path = vna_formats::workspace::export_curves(&directory, &curves,
                || cancel.load(Ordering::Relaxed), |count| update(state, |view|
                    view.status = format!("正在导出曲线 {count}/{}…", curves.len())))?;
            update(state, |view| view.status = format!("已导出 {} 条曲线及处理元数据：{}", curves.len(), path.display()));
            return Ok(());
        }
        WorkspaceRequest::Plot{ids,slot}=>{
            let first=candidate.curve(*ids.first().ok_or_else(||Error::Invalid("请选择要绘制的曲线".into()))?)?;
            for id in &ids{
                let curve=candidate.curve(*id)?;
                if curve.trace!=first.trace||curve.unit!=first.unit{
                    return Err(Error::Invalid("同一绘图区域叠加的曲线需具有相同类型和单位".into()));
                }
            }
            update(state, |view| {
                view.set_workspace_plot(slot, ids);
                view.status = "工作区曲线已绘制".into();
            });
            return Ok(());
        }
        WorkspaceRequest::ClearPlot{slot}=>{
            update(state, |view| view.set_workspace_plot(slot, Vec::new()));
            return Ok(());
        }
    };
    if cancel.load(Ordering::Relaxed){return Ok(());}
    candidate.document.validate()?;
    let document=Arc::clone(&candidate.document);
    let undo=candidate.can_undo();let redo=candidate.can_redo();
    *original=candidate;
    update(state,|view|{
        view.workspace=document;view.workspace_can_undo=undo;view.workspace_can_redo=redo;
        view.workspace_result_plot = None;
        view.restored_derivation_recipe = restored_recipe;
        if replace_document {
            view.workspace_generation = view.workspace_generation.wrapping_add(1);
            view.workspace_upper.clear();
            view.workspace_lower.clear();
            view.workspace_third.clear();
            view.last_derivation_ids.clear();
            view.derivation_report = None;
            view.derivation_psd = Default::default();
            for entry in &mut view.datasets {
                entry.attached_lower.clear();
                entry.vna_curves.clear();
                entry.archived_spectra.clear();
                entry.source_curve_ids.clear();
                if let Some(imported) = &mut entry.imported {
                    for curve in &mut Arc::make_mut(imported).curves { curve.id = 0; }
                }
            }
            for entry in &mut view.tables {
                entry.plot = Default::default();
                for curve in &mut Arc::make_mut(&mut entry.imported.0).curves { curve.id = 0; }
            }
            view.imported = view.datasets.iter().find(|entry| view.active_dataset == Some(entry.id))
                .and_then(|entry| entry.imported.clone())
                .or_else(|| view.tables.iter().find(|entry| view.active_table == Some(entry.id)).map(|entry| entry.imported.0.clone()));
        }
        if let Some(ids) = derived_ids {
            view.last_derivation_ids = ids;
            view.derivation_psd = derivation_psd.unwrap_or_default();
            view.calculated_batch = calculated_batch.map(|batch| Arc::new(
                crate::workspace_export::CalculatedBatch::new(view, batch, selected_batch_targets, batch_settings)));
        } else if view.last_derivation_ids.iter().any(|id| !view.workspace.curves.iter().any(|curve| curve.id == *id)) {
            view.last_derivation_ids.clear();
            view.derivation_psd = Default::default();
        } else if let Some(bases) = derivation_psd {
            view.derivation_psd = bases;
        }
        view.workspace_upper.retain(|id|view.workspace.curves.iter().any(|c|c.id==*id));
        view.workspace_lower.retain(|id|view.workspace.curves.iter().any(|c|c.id==*id));
        view.workspace_third.retain(|id|view.workspace.curves.iter().any(|c|c.id==*id));
        for log in [&mut view.log_upper, &mut view.log_lower, &mut view.log_third] {
            if replace_document||log.as_ref().map_or(false,|p|p.curves.iter().any(|curve|
                !view.workspace.curves.iter().any(|raw|raw.id==curve.id))){*log=None;}
        }
        if replace_document || view.log_page.as_ref().is_some_and(|plot| plot.curves.iter().any(|curve| {
            !view.workspace.curves.iter().any(|raw| raw.id == curve.data.id)
                || !view.workspace.log_sources.contains_key(&curve.selection.0)
        })) {
            view.log_page = None;
        }
        view.status=power_result_status.unwrap_or_else(|| status.into());
        if let Some(receipt) = power_receipt {
            // Publish the receipt under the same lock as the result.
            let _ = receipt.send(view.revision + 1);
        }
        if let Some((receipt, id)) = input_receipt {
            let _ = receipt.send((view.revision + 1, id));
        }
    });
    if let Some(receipt) = profile_receipt {
        let _ = receipt.send(());
    }
    Ok(())
}

fn analyze_offline(dataset: &Dataset, options: &AnalysisOptions, state: &Arc<Mutex<Snapshot>>, cancel: &AtomicBool) -> Result<AnalysisResult> {
    analysis::analyze_cancellable(dataset, options, cancel, &mut |current, total| {
        update(state, |view|view.status = format!("正在计算 {current}/{total} 通道…"));
    })
}

fn load_many(
    paths: Vec<PathBuf>, state: &Arc<Mutex<Snapshot>>,
    workspace: &Arc<Mutex<vna_core::workspace::Workspace>>, cancel: &Arc<AtomicBool>,
    host_files: bool, kind: Option<AnalysisKind>,
) -> Result<()> {
    if !(1..=MAX_DATA_SOURCES).contains(&paths.len()) {
        return Err(Error::Invalid(format!("每批支持 1 到 {MAX_DATA_SOURCES} 个数据源")));
    }
    let mut report = LoadReport { total: paths.len(), ..Default::default() };
    update(state, |view| {
        view.status = report.summary();
        view.load_report = Some(Arc::new(report.clone()));
    });
    let mut paths = paths.into_iter();
    while let Some(path) = paths.next() {
        if cancel.load(Ordering::Relaxed) {
            report.skipped.push(path);
            report.skipped.extend(paths);
            break;
        }
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        update(state, |view| view.status = format!("{} · {name} · 已成功 {} 个", report.summary(), report.outcomes.len()));
        let previous_ids = {
            let view = state.lock().unwrap_or_else(|error| error.into_inner());
            (view.next_table_id, view.next_dataset_id)
        };
        let is_session = path.extension().is_some_and(|extension| {
            ["vnaproject", "vnamodal", "vnamimo"].iter().any(|value| extension.eq_ignore_ascii_case(value))
        });
        let result = if is_session {
            Err(Error::Invalid("请单独打开工程、模态会话或三轴耦合模型".into()))
        } else if host_files {
            let options = vna_formats::external_import::Options { host_analysis: true, ..Default::default() };
            import_table(&path, &options, state, workspace, cancel)
        } else {
            load_source(&path, state, workspace, cancel, false, kind)
        };
        if cancel.load(Ordering::Relaxed) {
            let committed = {
                let view = state.lock().unwrap_or_else(|error| error.into_inner());
                previous_ids != (view.next_table_id, view.next_dataset_id)
            };
            if !committed {
                report.skipped.push(path);
                report.skipped.extend(paths);
                break;
            }
        }
        let failed = result.is_err();
        report.outcomes.push(LoadOutcome { path, result: result.map_err(|error| error.to_string()) });
        if failed {
            report.skipped.extend(paths);
            report.stopped_on_error = !report.skipped.is_empty();
            break;
        }
        if report.outcomes.len() < report.total {
            update(state, |view| {
                view.status = report.summary();
                view.load_report = Some(Arc::new(report.clone()));
            });
        }
    }
    report.finished = true;
    update(state, |view| {
        view.status = report.summary();
        view.load_report = Some(Arc::new(report));
    });
    Ok(())
}

fn report_single_load(path: PathBuf, state: &Arc<Mutex<Snapshot>>, cancel: &AtomicBool, result: Result<()>) {
    let mut report = LoadReport { total: 1, finished: true, ..Default::default() };
    let mut error = None;
    if cancel.load(Ordering::Relaxed) {
        report.skipped.push(path);
    } else {
        let result = result.map_err(|cause| cause.to_string());
        error = result.as_ref().err().cloned();
        report.outcomes.push(LoadOutcome { path, result });
    }
    update(state, |view| {
        if let Some(error) = error {
            view.status = report.summary();
            record_error(view, error);
        }
        view.load_report = Some(Arc::new(report));
    });
}

fn load_folder(
    path: &Path, state: &Arc<Mutex<Snapshot>>, workspace: &Arc<Mutex<vna_core::workspace::Workspace>>,
    cancel: &Arc<AtomicBool>,
) -> Result<()> {
    if path.join("manifest.json").is_file() {
        return load(path, state, workspace, cancel);
    }
    let mut inputs = Vec::new();
    let mut has_dasp = false;
    for entry in std::fs::read_dir(path)? {
        if cancel.load(Ordering::Relaxed) { return Ok(()); }
        let entry = entry?;
        if !entry.file_type()?.is_file() { continue; }
        let source = entry.path();
        if vna_formats::dasp::is_recording_parameter(&source) {
            has_dasp = true;
        } else if source.file_name().is_some_and(|name| name.eq_ignore_ascii_case("readme.txt")) {
            continue;
        } else {
            let extension = source.extension().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase();
            if matches!(extension.as_str(), "vna" | "mat" | "h5" | "hdf5" | "npz" | "csv" | "txt"
                | "dat" | "sdm" | "xlsx" | "xls" | "xlsb" | "ods" | "rpt" | "para" | "json")
                || matches!(extension.as_str(), "zip" | "gz") && vna_formats::recording::is_standalone(&source).unwrap_or(false)
            {
                inputs.push(source);
            }
        }
        if inputs.len() + usize::from(has_dasp) > MAX_DATA_SOURCES {
            return Err(Error::Invalid(format!("目录含有超过 {MAX_DATA_SOURCES} 个数据源，请分批选择文件")));
        }
    }
    if has_dasp { inputs.push(path.into()); }
    if inputs.is_empty() {
        return Err(Error::Invalid("目录内没有可导入的数据或连续记录".into()));
    }
    if has_dasp && inputs.len() == 1 {
        return load(path, state, workspace, cancel);
    }
    inputs.sort();
    load_many(inputs, state, workspace, cancel, false, Some(AnalysisKind::Auto))
}

fn load(path: &Path, state: &Arc<Mutex<Snapshot>>,workspace:&Arc<Mutex<vna_core::workspace::Workspace>>, cancel: &Arc<AtomicBool>) -> Result<()> {
    load_source(path, state, workspace, cancel, false, None)
}

fn load_source(path: &Path, state: &Arc<Mutex<Snapshot>>, workspace: &Arc<Mutex<vna_core::workspace::Workspace>>,
    cancel: &Arc<AtomicBool>, restore_acquisition: bool, kind: Option<AnalysisKind>) -> Result<()> {
    if path.extension().and_then(|v|v.to_str()).map_or(false,|v|v.eq_ignore_ascii_case("vnaproject")){
        return project::load(path,state,workspace,cancel.clone());
    }
    if path.extension().and_then(|v|v.to_str()).map_or(false,|v|v.eq_ignore_ascii_case("vnamodal")){
        return modal_session::load(path, &[], state, workspace, cancel);
    }
    use vna_formats::mat::AnalysisSource;
    let (source, acquisition) = if restore_acquisition && path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("vna") || extension.eq_ignore_ascii_case("mat")
    }) {
        vna_formats::mat::load_for_test(path, 1000., cancel)?
    } else {
        (read_data_source(path, state, cancel, kind)?, None)
    };
    match source {
        AnalysisSource::Dataset(dataset) =>
            publish_dataset(Arc::new(dataset), path, state, cancel, None, None, None),
        AnalysisSource::Legacy(dataset, curves, recorded) =>
            publish_dataset(Arc::new(dataset), path, state, cancel, None, Some((workspace, curves, recorded)), acquisition),
        AnalysisSource::Cangfu(imported) =>
            publish_import(path, imported, state, workspace, cancel),
    }
}

fn read_data_source(path: &Path, state: &Arc<Mutex<Snapshot>>, cancel: &AtomicBool, kind: Option<AnalysisKind>) -> Result<vna_formats::mat::AnalysisSource> {
    use vna_formats::mat::AnalysisSource;
    if vna_formats::recording::is_recording_source(path)? {
        return vna_formats::recording::load_recording_preview(path, cancel,
            &mut |current, total| update(state, |view| view.status = format!("读取记录 {current}/{total} 点…")))
            .map(AnalysisSource::Dataset);
    }
    let extension = path.extension().and_then(|v| v.to_str()).unwrap_or("").to_ascii_lowercase();
    let table_kind = match extension.as_str() {
        "mat" if matches!(kind, Some(AnalysisKind::Psd | AnalysisKind::Transfer)) => kind,
        "csv" | "dat" | "txt" => kind,
        _ => None,
    };
    if let Some(analysis_kind) = table_kind {
        let options = vna_formats::external_import::Options { analysis_kind: Some(analysis_kind), ..Default::default() };
        return vna_formats::external_import::load(path, &options, cancel).map(AnalysisSource::Cangfu);
    }
    match extension.as_str() {
        "csv" | "txt" | "dat" | "rpt" | "para" | "sdm" | "xlsx" | "xls" | "xlsb" | "ods" =>
            vna_formats::external_import::load(path, &Default::default(), cancel).map(AnalysisSource::Cangfu),
        "mat" | "vna" => vna_formats::mat::load_for_analysis(path, 1000., cancel),
        "json" => vna_formats::session::read_for_analysis(path, cancel),
        "h5" | "hdf5" => {
            let (dataset, curves) = vna_formats::hdf5::read(path, cancel)?;
            Ok(AnalysisSource::Legacy(dataset, curves, None))
        }
        _ => vna_formats::load_dataset(path, 1000.).map(AnalysisSource::Dataset),
    }
}
fn import_table(path:&Path,options:&vna_formats::external_import::Options,state:&Arc<Mutex<Snapshot>>,
    workspace:&Arc<Mutex<vna_core::workspace::Workspace>>,cancel:&AtomicBool)->Result<()>{
    if options.host_analysis {
        check_host_import_memory(0)?;
    }
    let imported=vna_formats::external_import::load(path,options,cancel)?;
    publish_import(path, imported, state, workspace, cancel)
}

#[cfg(windows)]
fn check_host_import_memory(copy_bytes: usize) -> Result<()> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    const RESERVE_BYTES: u64 = 384 * 1024 * 1024;
    let mut memory: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    memory.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut memory) } != 0 {
        let available = memory.ullAvailPhys.min(memory.ullAvailPageFile);
        if available < (copy_bytes as u64).saturating_add(RESERVE_BYTES) {
            return Err(Error::Invalid(format!(
                "当前可用内存约 {} MiB，继续导入可能耗尽内存。请关闭不使用的数据源，或分批加载。",
                available / (1024 * 1024)
            )));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn check_host_import_memory(_: usize) -> Result<()> { Ok(()) }

fn adjust_sdm(mut entry: DatasetEntry, sampling: vna_formats::sdm::Sampling, state: &Arc<Mutex<Snapshot>>,
    workspace: &Arc<Mutex<vna_core::workspace::Workspace>>, cancel: &AtomicBool) -> Result<()> {
    use vna_formats::external_import::{self, Options};
    let original = entry.imported.as_ref().ok_or_else(|| Error::Invalid("当前数据集没有 SDM 存档表".into()))?;
    let options = Options { sdm_sampling: Some(sampling), ..original.options.clone().unwrap_or_default() };
    let mut imported = external_import::from_table(&entry.source, original.table.clone(), &options, cancel)?;
    let mut dataset = entry.dataset.as_ref().clone();
    dataset.sample_rate = sampling.effective_rate()?;
    dataset.metadata.insert("source_metadata".into(), serde_json::to_value(&imported.table.metadata)?);
    let dataset = Arc::new(dataset);
    imported.dataset = Some(dataset.clone());

    let mut candidate = workspace.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut replacements = Vec::new();
    if imported.curves.len() != original.curves.len() {
        return Err(Error::Invalid("SDM 附带频谱数量发生变化".into()));
    }
    for (previous, adjusted) in original.curves.iter().zip(&mut imported.curves) {
        let id = if previous.id != 0 {
            candidate.curve(previous.id).ok().filter(|curve| {
                curve.trace == previous.trace && curve.provenance.source_files == previous.provenance.source_files
                    && curve.provenance.metadata.get("import_kind") == previous.provenance.metadata.get("import_kind")
            }).map(|curve| curve.id)
        } else {
            let matching: Vec<_> = candidate.document.curves.iter().filter(|curve| {
                curve.trace == previous.trace && curve.data.axis() == previous.data.axis()
                    && curve.name == previous.name && curve.provenance.source_files == previous.provenance.source_files
            }).map(|curve| curve.id).collect();
            match matching.as_slice() {
                [id] => Some(*id),
                [] => None,
                _ => return Err(Error::Invalid("存在重复 SDM 频谱，无法匹配存档曲线".into())),
            }
        };
        if let Some(id) = id {
            adjusted.id = id;
            replacements.push((id, adjusted.clone()));
        }
    }
    candidate.adjust_source_frequency_axes(&replacements)?;
    let mut session = entry.session.clone();
    session.acquisition.sample_rate = dataset.sample_rate;
    let (analysis, frame, measurement, session) = prepare_dataset(
        &dataset, &entry.options, Some(session), state, cancel)?;
    entry.dataset = dataset;
    entry.analysis = Some(Arc::new(analysis));
    entry.frame = Some(Arc::new(frame));
    entry.measurement = Some(Arc::new(measurement));
    entry.session = session;
    entry.imported = Some(Arc::new(imported));
    if cancel.load(Ordering::Relaxed) { return Ok(()); }
    let document = Arc::clone(&candidate.document);
    *workspace.lock().unwrap_or_else(|e| e.into_inner()) = candidate;
    update(state, |view| {
        view.workspace = document;
        if let Some(saved) = view.datasets.iter_mut().find(|saved| saved.id == entry.id) {
            *saved = entry.clone();
        }
        if view.active_dataset == Some(entry.id) {
            let assignments = view.take_plot_assignments();
            activate_dataset(view, &entry);
            view.restore_plot_assignments(assignments);
        }
        view.status = format!("SDM 采样率已更新为 {:.6} Hz", entry.dataset.sample_rate);
    });
    Ok(())
}

fn publish_import(path: &Path, imported: vna_formats::external_import::Imported,
    state: &Arc<Mutex<Snapshot>>, workspace: &Arc<Mutex<vna_core::workspace::Workspace>>, cancel: &AtomicBool) -> Result<()> {
    if let Some(dataset)=&imported.dataset{
        let curves = imported.curves.clone();
        return publish_dataset(dataset.clone(),path,state,cancel,Some(Arc::new(imported)),Some((workspace, curves, None)),None);
    }
    if cancel.load(Ordering::Relaxed){return Ok(());}
    let is_host = imported.options.as_ref().is_some_and(|options| options.host_analysis);
    let mut entry = TableEntry {
        id: 0,
        source: path.to_path_buf(),
        imported: ProjectImport(Arc::new(imported)),
        notes: String::new(),
        readme: None,
        plot: Default::default(),
    };
    {
        let view = state.lock().unwrap_or_else(|e| e.into_inner());
        let cells = view.tables.iter().map(TableEntry::cell_count)
            .fold(entry.cell_count(), usize::saturating_add);
        if view.tables.len() >= MAX_DATA_SOURCES || view.next_table_id == u64::MAX {
            return Err(Error::Invalid(format!("最多打开 {MAX_DATA_SOURCES} 个原始表格，请关闭不使用的数据源")));
        }
        if cells > MAX_STANDALONE_TABLE_CELLS {
            return Err(Error::Invalid(format!(
                "导入此文件后原始表格共 {cells} 个单元格，超过 3200 万上限。请关闭不使用的数据源，或分批加载。"
            )));
        }
        entry.id = view.next_table_id;
    }
    let readme = vna_formats::text::read_condition_notes(path, false);
    entry.notes = readme.notes("").to_owned();
    entry.readme = Some(Arc::new(readme));
    let mut workspace = workspace.lock().unwrap_or_else(|error| error.into_inner());
    if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("已取消表格导入".into())); }
    if is_host {
        let copy_bytes = entry.imported.0.curves.iter().map(|curve| curve.sample_buffer_bytes())
            .fold(workspace.document.sample_buffer_bytes(), usize::saturating_add);
        check_host_import_memory(copy_bytes)?;
    }
    let ids = workspace.add_source_curves(entry.imported.0.curves.clone(), cancel)?;
    for (curve, id) in Arc::make_mut(&mut entry.imported.0).curves.iter_mut().zip(&ids) {
        curve.id = *id;
    }
    let first = &entry.imported.0.curves[0];
    let upper = matches!(first.trace, vna_core::traces::TraceKind::Time | vna_core::traces::TraceKind::Xy);
    entry.plot[usize::from(!upper)] = entry.imported.0.curves.iter()
        .filter(|curve| curve.trace == first.trace && curve.unit == first.unit).take(4).map(|curve| curve.id).collect();
    let document = Arc::clone(&workspace.document);
    let (undo, redo) = (workspace.can_undo(), workspace.can_redo());
    drop(workspace);
    update(state,|view|{
        view.workspace=document;view.workspace_can_undo=undo;view.workspace_can_redo=redo;
        if !is_host {
            activate_table(view, &entry);
        }
        let warnings = &entry.imported.0.warnings;
        view.status=format!("已导入 {} 条曲线{}",ids.len(),if warnings.is_empty(){String::new()}else{format!("；{}",warnings.join("；"))});
        view.tables.push(entry);
        view.next_table_id += 1;
    });Ok(())
}

fn close_host_files(
    state: &Arc<Mutex<Snapshot>>, workspace: &Arc<Mutex<vna_core::workspace::Workspace>>,
    tables: &[u64], datasets: &[u64], clear_plot: bool,
) {
    let is_host = |imported: &vna_formats::external_import::Imported| {
        imported.options.as_ref().is_some_and(|options| options.host_analysis)
    };
    let mut workspace = workspace.lock().unwrap_or_else(|error| error.into_inner());
    update(state, |view| {
        let (datasets_removed, tables_removed) = release_data_sources(view, &mut workspace,
            |entry| datasets.contains(&entry.id) && entry.imported.as_deref().is_some_and(is_host),
            |entry| tables.contains(&entry.id) && is_host(&entry.imported.0));
        let deleted = datasets_removed + tables_removed;
        if view.active_dataset.is_some_and(|id| !view.datasets.iter().any(|entry| entry.id == id))
            || view.active_table.is_some_and(|id| !view.tables.iter().any(|entry| entry.id == id))
        {
            let plots = view.take_plot_assignments();
            clear_data_selection(view);
            view.restore_plot_assignments(plots);
        }
        if clear_plot { view.log_page = None; }
        if datasets_removed != 0 { view.selected_transfer = None; }
        if clear_plot || deleted != 0 {
            view.error = None;
            view.load_report = None;
        }
        if deleted != 0 { view.status = format!("已关闭 {deleted} 个上位机数据源"); }
    });
}

fn release_data_sources(
    view: &mut Snapshot, workspace: &mut vna_core::workspace::Workspace,
    remove_dataset: impl Fn(&DatasetEntry) -> bool, remove_table: impl Fn(&TableEntry) -> bool,
) -> (usize, usize) {
    fn dataset_curves(entry: &DatasetEntry) -> impl Iterator<Item = u64> + '_ {
        entry.source_curve_ids.iter().chain(&entry.vna_curves).chain(&entry.archived_spectra)
            .chain(&entry.attached_lower).copied()
    }

    let mut ids = HashSet::new();
    let mut log_keys = HashSet::new();
    let original_id = |curve: &vna_core::workspace::WorkspaceCurve| {
        source_refresh::original_id(curve, &workspace.document)
    };
    let mut collect_import = |source: &vna_formats::external_import::Imported, ids: &mut HashSet<u64>| {
        for curve in &source.curves {
            ids.extend(original_id(curve));
            if let Some(key) = curve.provenance.metadata.get("log_source").and_then(serde_json::Value::as_str) {
                log_keys.insert(key.to_owned());
            }
        }
    };
    let before = (view.datasets.len(), view.tables.len());
    view.datasets.retain(|entry| {
        if !remove_dataset(entry) { return true; }
        ids.extend(dataset_curves(entry));
        if let Some(source) = &entry.imported { collect_import(source, &mut ids); }
        false
    });
    view.tables.retain(|entry| {
        if !remove_table(entry) { return true; }
        collect_import(&entry.imported.0, &mut ids);
        false
    });
    let removed = (before.0 - view.datasets.len(), before.1 - view.tables.len());
    if ids.is_empty() && log_keys.is_empty() { return removed; }
    for id in view.datasets.iter().flat_map(|entry| dataset_curves(entry)
        .chain(entry.imported.iter().flat_map(|source| source.curves.iter().filter_map(original_id))))
        .chain(view.tables.iter().flat_map(|entry| entry.imported.0.curves.iter().filter_map(original_id)))
    {
        ids.remove(&id);
    }
    workspace.close_source_curves(&ids, &log_keys);
    view.workspace = Arc::clone(&workspace.document);
    view.workspace_can_undo = workspace.can_undo();
    view.workspace_can_redo = workspace.can_redo();
    view.workspace_result_plot = None;
    for plot in [&mut view.workspace_upper, &mut view.workspace_lower, &mut view.workspace_third] {
        plot.retain(|id| !ids.contains(id));
    }
    for log in [&mut view.log_upper, &mut view.log_lower, &mut view.log_third] {
        if log.as_ref().is_some_and(|plot| plot.curves.iter().any(|curve| ids.contains(&curve.id))) {
            *log = None;
        }
    }
    if view.log_page.as_ref().is_some_and(|plot| plot.curves.iter()
        .any(|curve| ids.contains(&curve.data.id) || !view.workspace.log_sources.contains_key(&curve.selection.0)))
    {
        view.log_page = None;
    }
    removed
}

fn clear_data_selection(view: &mut Snapshot) {
    view.active_dataset = None;
    view.active_table = None;
    view.dataset = None;
    view.analysis = None;
    view.frame = None;
    view.measurement = None;
    view.imported = None;
    view.notes.clear();
    view.readme = None;
    view.test_notes_edited = false;
    view.test_condition_file = None;
    view.test_configuration_display = None;
    view.test_measurement_configuration = None;
    view.source_path = None;
    view.channels.clear();
    view.time = Arc::default();
    view.samples = 0;
    view.average_count = 0;
    view.session = SessionConfig::default();
    view.clear_plot_assignments();
    view.error = None;
}

fn activate_table(view: &mut Snapshot, entry: &TableEntry) {
    clear_data_selection(view);
    view.active_table = Some(entry.id);
    view.imported = Some(entry.imported.0.clone());
    view.notes.clone_from(&entry.notes);
    view.readme.clone_from(&entry.readme);
    view.session.title = entry.title();
    view.session.notes.clone_from(&entry.notes);
    let [upper, lower] = entry.plot.each_ref().map(|ids| {
        ids.iter().copied().filter(|id| view.workspace.curves.iter().any(|curve| curve.id == *id)).collect()
    });
    view.workspace_upper = upper;
    view.workspace_lower = lower;
    view.status = format!("当前表格：{}", view.session.title);
}

fn activate_dataset(view:&mut Snapshot,entry:&DatasetEntry){
    view.active_table = None;
    view.active_dataset=Some(entry.id);view.dataset=Some(entry.dataset.clone());view.analysis=entry.analysis.clone();
    view.frame=entry.frame.clone();view.measurement=entry.measurement.clone();view.session=entry.session.clone();
    view.imported=entry.imported.clone();view.notes=entry.notes.clone();view.readme=entry.readme.clone();
    view.test_notes_edited = false;
    view.test_condition_file = vna_formats::text::ReadmeEditor::supports(&entry.source)
        .then(|| entry.source.clone());
    view.test_configuration_display = None;
    view.test_measurement_configuration = None;
    view.source_path = Some(entry.source.clone());
    view.channels=entry.dataset.channel_names.clone();
    view.time = entry.frame.as_ref().map_or_else(Arc::default, |frame| Arc::new(frame.volts.clone()));
    view.samples = entry.analysis.as_ref().map_or(0, |analysis| analysis.source_samples as u64);
    view.average_count = entry.recorded_vna.as_ref().map(|archive| archive.average_count())
        .filter(|&count| count != 0)
        .or_else(|| entry.measurement.as_ref().map(|measurement| measurement.average_count))
        .unwrap_or(0);
    view.clear_plot_assignments();
    let attached = entry.attached_lower.iter().copied()
        .filter(|id|view.workspace.curves.iter().any(|curve|curve.id==*id)).collect::<Vec<_>>();
    if view.analysis_three_plots && attached.first().is_some_and(|id| {
        view.workspace.curves.iter().any(|curve| curve.id == *id && curve.trace == vna_core::traces::TraceKind::Frf)
    }) {
        view.workspace_third = attached;
    } else {
        view.workspace_lower = attached;
    }
    view.error=None;
    view.status=format!("当前数据集：{}",entry.dataset.title);
}

fn install_channel_edit(state: &Arc<Mutex<Snapshot>>, entry: DatasetEntry) {
    update(state, |view| {
        if view.active_dataset == Some(entry.id) {
            view.session.ai_channels.clone_from(&entry.session.ai_channels);
        }
        install_analysis_entry(view, entry);
        view.error = None;
        view.status = "已更新分析通道".into();
    });
}

fn install_analysis_entry(view: &mut Snapshot, entry: DatasetEntry) {
    if view.active_dataset == Some(entry.id) {
        view.analysis.clone_from(&entry.analysis);
        if !view.dataset.as_ref().is_some_and(|data| Arc::ptr_eq(data, &entry.dataset)) {
            view.dataset = Some(entry.dataset.clone());
            view.frame.clone_from(&entry.frame);
            view.measurement.clone_from(&entry.measurement);
            view.time = entry.frame.as_ref().map_or_else(Arc::default, |frame| Arc::new(frame.volts.clone()));
            view.samples = entry.analysis.as_ref().map_or(0, |result| result.source_samples as u64);
        }
    }
    if let Some(current) = view.datasets.iter_mut().find(|item| item.id == entry.id) {
        *current = entry;
    }
}

pub(super) fn recording_spectra_source(entry: &DatasetEntry, options: &AnalysisOptions, cancel: &AtomicBool)
    -> Result<(vna_formats::recording::RecordingReader, std::ops::Range<u64>)>
{
    let reader = vna_formats::recording::RecordingReader::open_cancellable(&entry.source, cancel)?;
    let metadata = &entry.dataset.metadata;
    let cached_start = metadata.get("recording_sample_start").and_then(serde_json::Value::as_u64).unwrap_or(0);
    let origin = metadata.get("recording_source_sample_start").and_then(serde_json::Value::as_u64)
        .unwrap_or(cached_start).saturating_sub(cached_start);
    let expected_count = metadata.get("total_samples").and_then(serde_json::Value::as_u64).unwrap_or(0);
    if reader.sample_rate != entry.dataset.sample_rate || reader.channels != entry.dataset.channel_names
        || reader.sample_origin() != origin || reader.total_samples < expected_count
    {
        return Err(Error::Invalid("记录源的采样或通道信息已变化，请重新导入".into()));
    }
    let range = if let Some(seconds) = options.time_window_seconds.filter(|_| !options.uses_full_recording()) {
        vna_formats::recording::sample_range_from_seconds(&entry.dataset, seconds)?
    } else if !options.uses_full_recording() {
        options.sample_start as u64..options.sample_end.map_or(reader.total_samples, |end| end as u64)
            .min(reader.total_samples)
    } else {
        0..reader.total_samples
    };
    Ok((reader, range))
}

pub(super) fn recording_samples(
    mut reader: vna_formats::recording::RecordingReader, cancel: &AtomicBool,
) -> impl FnMut(u64, usize) -> Result<Vec<Vec<f64>>> + '_ {
    let mut position = 0;
    move |start, count| {
        if start != position { reader.seek_sample_cancellable(start, cancel)?; }
        let frame = reader.read_cancellable(count, cancel)?;
        position = start + frame.as_ref().map_or(0, |frame| frame.volts[0].len()) as u64;
        Ok(frame.map_or_else(Vec::new, |frame| frame.volts))
    }
}

fn fill_recording_spectra(
    entry: &DatasetEntry, options: &AnalysisOptions, result: &mut AnalysisResult,
    (reader, range): (vna_formats::recording::RecordingReader, std::ops::Range<u64>),
    cancel: &AtomicBool, progress: &mut impl FnMut(u64, u64),
) -> Result<()> {
    analysis::update_recording_spectra(result, &entry.dataset, options, range,
        recording_samples(reader, cancel), cancel, progress)
}

pub(crate) fn recording_analysis(
    entry: &DatasetEntry, options: &AnalysisOptions, cancel: &AtomicBool,
) -> Result<AnalysisResult> {
    let source = recording_spectra_source(entry, options, cancel)?;
    let mut result = entry.analysis.as_deref().cloned()
        .ok_or_else(|| Error::Invalid("记录缺少分析通道".into()))?;
    fill_recording_spectra(entry, options, &mut result, source, cancel, &mut |_, _| {})?;
    result.options = options.clone();
    Ok(result)
}

fn recording_preview_options(options: &AnalysisOptions) -> AnalysisOptions {
    let mut preview = options.clone();
    preview.sample_start = 0;
    preview.sample_end = None;
    if preview.method == analysis::SpectralMethod::Periodogram {
        preview.method = analysis::SpectralMethod::Welch;
    }
    preview.correlations = false;
    preview
}

fn reanalyze_selection(
    entry: &mut DatasetEntry, mut options: AnalysisOptions,
    state: &Arc<Mutex<Snapshot>>, cancel: &AtomicBool,
) -> Result<()> {
    if entry.requires_recording_spectra(&options) {
        let source = recording_spectra_source(entry, &options, cancel)?;
        if entry.options == options && entry.analysis.as_ref().and_then(|result| result.recording_spectrum.as_ref())
            .is_some_and(|spectrum| spectrum.range == source.1)
        {
            return Ok(());
        }
        let cached_start = entry.dataset.metadata.get("recording_sample_start")
            .and_then(serde_json::Value::as_u64).unwrap_or(0);
        let explicit_cache = entry.dataset.metadata.get("recording_explicit_range")
            .and_then(serde_json::Value::as_bool) == Some(true);
        let preview_options = recording_preview_options(&options);
        let mut result = if cached_start != 0 || explicit_cache {
            let preview = vna_formats::recording::load_recording_preview(&entry.source, cancel,
                &mut |current, total| update(state, |view| view.status = format!("读取记录预览 {current}/{total} 点…")))?;
            let (analysis, frame, measurement, _) =
                prepare_dataset(&preview, &preview_options, Some(entry.session.clone()), state, cancel)?;
            entry.dataset = Arc::new(preview);
            entry.frame = Some(Arc::new(frame));
            entry.measurement = Some(Arc::new(measurement));
            analysis
        } else {
            analyze_offline(&entry.dataset, &preview_options, state, cancel)?
        };
        let mut last_report = Instant::now();
        update(state, |view| view.status = "正在计算连续记录频谱…".into());
        fill_recording_spectra(entry, &options, &mut result, source, cancel, &mut |current, total| {
                if last_report.elapsed() >= Duration::from_millis(100) || current == total {
                    update(state, |view| view.status = format!("计算连续记录频谱 {:.1}%…", 100. * current as f64 / total as f64));
                    last_report = Instant::now();
                }
            })?;
        result.options = options.clone();
        entry.options = options;
        entry.analysis = Some(Arc::new(result));
        return Ok(());
    }
    if let Some(seconds) = options.time_window_seconds.filter(|_| {
        entry.dataset.metadata.contains_key("recording_source")
    }) {
        let metadata = &entry.dataset.metadata;
        let cached_start = metadata.get("recording_sample_start").and_then(serde_json::Value::as_u64).unwrap_or(0);
        let cached_count = entry.dataset.values.first().map_or(0, Vec::len) as u64;
        let cached_end = cached_start.saturating_add(cached_count);
        let range = vna_formats::recording::sample_range_from_seconds(&entry.dataset, seconds)?;
        if range.end - range.start < 2 {
            return Err(Error::Invalid("所选时间区间至少需要两个样本".into()));
        }
        if range.start >= cached_start && range.end <= cached_end {
            options.sample_start = (range.start - cached_start) as usize;
            options.sample_end = (range.end < cached_end).then_some((range.end - cached_start) as usize);
        } else {
            let dataset = vna_formats::recording::load_recording_range(
                &entry.source, range.start, range.end, cancel,
                &mut |current, total| update(state, |view| view.status = format!("读取记录 {current}/{total} 点…")),
            )?;
            if dataset.channel_names != entry.dataset.channel_names || dataset.units != entry.dataset.units
                || dataset.sample_rate != entry.dataset.sample_rate
                || dataset.metadata.get("recording_start_unix_ns") != metadata.get("recording_start_unix_ns")
            {
                return Err(Error::Invalid("记录源的采样或通道信息已变化，请重新导入".into()));
            }
            options.sample_start = 0;
            options.sample_end = None;
            let (analysis, frame, measurement, _) =
                prepare_entry(&dataset, &options, Some(entry.session.clone()), state, cancel)?;
            entry.dataset = Arc::new(dataset);
            entry.analysis = analysis;
            entry.frame = frame;
            entry.measurement = measurement;
            entry.options = options;
            return Ok(());
        }
    }
    let result = analyze_offline(&entry.dataset, &options, state, cancel)?;
    entry.options = result.options.clone();
    entry.analysis = Some(Arc::new(result));
    Ok(())
}

fn publish_dataset(dataset:Arc<Dataset>,path:&Path,state:&Arc<Mutex<Snapshot>>,cancel:&AtomicBool,
    mut imported:Option<Arc<vna_formats::external_import::Imported>>,
    attachment:Option<CurveAttachment<'_>>,
    acquisition: Option<Result<vna_formats::legacy_vna::LegacyAcquisition>>)->Result<()> {
    if cancel.load(Ordering::Relaxed) { return Ok(()); }
    let size=dataset.values.iter().map(Vec::len).sum::<usize>();
    let recorded_vna = attachment.as_ref().and_then(|(_, _, recorded)| recorded.clone());
    let current=state.lock().unwrap_or_else(|e|e.into_inner());
    let cached=current.datasets.iter().map(|entry|entry.dataset.values.iter().map(Vec::len).sum::<usize>()).sum::<usize>();
    let archived = current.datasets.iter().filter_map(|entry| entry.recorded_vna.as_ref())
        .chain(recorded_vna.as_ref()).map(|entry| entry.bin_values()).fold(0, usize::saturating_add);
    if current.datasets.len() >= MAX_DATA_SOURCES {
        return Err(Error::Invalid(format!("最多打开 {MAX_DATA_SOURCES} 个数据集，请关闭不使用的数据源")));
    }
    if cached.saturating_add(size)>16_000_000||archived>16_000_000 {
        return Err(Error::Invalid("已载入的数据量较大，请先关闭不使用的数据集后再导入".into()));
    }
    drop(current);
    let staged=if let Some((workspace, curves, _))=attachment.filter(|(_, curves, _)| !curves.is_empty()){
        let mut candidate=workspace.lock().unwrap_or_else(|e|e.into_inner()).clone();
        let ids=candidate.add_curves(curves)?;
        if let Some(imported) = &mut imported {
            if imported.curves.len() == ids.len() {
                for (curve, id) in Arc::make_mut(imported).curves.iter_mut().zip(&ids) {
                    curve.id = *id;
                }
            }
        }
        Some((workspace,candidate,ids))
    }else{None};
    let workbench = state.lock().unwrap_or_else(|e| e.into_inner()).analysis_three_plots;
    let options = if workbench {
        AnalysisOptions::for_workbench_dataset(&dataset)?
    } else {
        AnalysisOptions::for_dataset(&dataset)?
    };
    let (analysis, frame, measurement, mut session) = prepare_entry(&dataset, &options, None, state, cancel)?;
    let recording = dataset.metadata.contains_key("recording_source");
    let readme = vna_formats::text::read_condition_notes(path, recording);
    let embedded_notes = dataset.metadata.get("notes").and_then(serde_json::Value::as_str).unwrap_or_default();
    let session_json = !recording && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
    let notes = if session_json { embedded_notes } else { readme.notes(embedded_notes) }.to_owned();
    session.notes.clone_from(&notes);
    if cancel.load(Ordering::Relaxed) { return Ok(()); }
    let staged=staged.map(|(workspace,candidate,ids)|{
        let document=Arc::clone(&candidate.document);
        let undo=candidate.can_undo();let redo=candidate.can_redo();
        let first=ids.iter().filter_map(|id|candidate.curve(*id).ok())
            .find(|curve|curve.trace==vna_core::traces::TraceKind::Frf)
            .or_else(||ids.first().and_then(|id|candidate.curve(*id).ok()));
        let lower=ids.iter().copied().filter(|id|candidate.curve(*id).map_or(false,|curve|
            first.map_or(false,|first|curve.trace==first.trace&&curve.unit==first.unit))).take(4).collect::<Vec<_>>();
        let vna_curves = ids.iter().copied().filter(|id| {
            document.curves.iter().any(|curve| curve.id == *id && curve.provenance.metadata.contains_key("vna_channel"))
        }).collect();
        let archived_spectra = ids.iter().copied().filter(|&id| candidate.curve(id).is_ok_and(|curve| {
            use vna_core::traces::TraceKind;
            let metadata = &curve.provenance.metadata;
            matches!(curve.trace, TraceKind::Psd | TraceKind::Autospectrum | TraceKind::CrossSpectrum)
                && (metadata.contains_key("vna_channel_number") || metadata.contains_key("archived_power_rbw_hz"))
        })).collect();
        *workspace.lock().unwrap_or_else(|e|e.into_inner())=candidate;
        (document,undo,redo,lower,vna_curves,archived_spectra,ids)
    });
    update(state, |view| {
        let mut attached_lower=vec![];
        let mut vna_curves = vec![];
        let mut archived_spectra = vec![];
        let mut source_curve_ids = vec![];
        if let Some((document,undo,redo,lower,stored,spectra,ids))=staged{
            view.workspace=document;view.workspace_can_undo=undo;view.workspace_can_redo=redo;
            attached_lower=lower;
            vna_curves=stored;
            archived_spectra=spectra;
            source_curve_ids = ids;
        }
        let entry=DatasetEntry{id:view.next_dataset_id,source:path.to_path_buf(),dataset,
            options,analysis,frame,measurement,session,imported,notes,
            readme: Some(Arc::new(readme)),attached_lower,vna_curves,archived_spectra,source_curve_ids,recorded_vna};
        let is_host = entry.imported.as_ref().is_some_and(|imp| {
            imp.options.as_ref().is_some_and(|options| options.host_analysis)
        });
        view.next_dataset_id=view.next_dataset_id.saturating_add(1);
        if !is_host {
            activate_dataset(view,&entry);
        }
        view.datasets.push(entry);
        let partial=view.dataset.as_ref().map_or(false,|dataset|dataset.metadata.get("partial_preview")
            .and_then(serde_json::Value::as_bool)==Some(true));
        let status = if partial { "已载入记录预览" } else if view.frame.is_none() { "已载入 VNA 存档谱（无原始时程）" } else { "已载入完整数组" };
        view.status = format!("{status}：{}",
            path.file_name().unwrap_or_default().to_string_lossy());
        match acquisition {
            Some(Ok(mut saved)) => {
                // Keep the recorded hardware setup distinct from the session used to process the offline data.
                saved.session.title.clone_from(&view.session.title);
                saved.session.notes.clone_from(&view.notes);
                view.test_measurement_configuration = Some(Arc::new(saved.session));
                if !saved.notices.is_empty() {
                    view.status.push_str(&format!("；{}", saved.notices.join("；")));
                }
            }
            Some(Err(error)) => view.status.push_str(&format!("；采集配置未恢复：{error}")),
            None => {}
        }
        if let Some(warning) = view.dataset.as_ref().and_then(|dataset| dataset.metadata.get("replay_warning"))
            .and_then(serde_json::Value::as_str) {
            view.status.push_str(&format!(" · {warning}"));
        }
        if let Some(imported)=&view.imported{
            if !imported.curves.is_empty(){view.status.push_str(&format!("；附带 {} 条实测频域曲线",imported.curves.len()));}
            if !imported.warnings.is_empty(){view.status.push_str(&format!("；{}",imported.warnings.join("；")));}
        }
    });
    Ok(())
}

fn prepare_dataset(dataset:&Dataset,options:&AnalysisOptions,saved_session:Option<SessionConfig>,
    state:&Arc<Mutex<Snapshot>>,cancel:&AtomicBool)->Result<(AnalysisResult,Frame,Measurement,SessionConfig)>{
    let analysis = analyze_offline(&dataset, &options, state, cancel)?;
    let count = dataset.values.first().map_or(0, Vec::len).min(4096);
    let frame = dataset.frame(0,0,count)?;
    let session = saved_session.unwrap_or_else(|| dataset_session(dataset, count));
    let measurement = Processor::new(session.clone(), true)?.process(&frame)?;
    Ok((analysis,frame,measurement,session))
}

type PreparedEntry = (Option<Arc<AnalysisResult>>, Option<Arc<Frame>>, Option<Arc<Measurement>>, SessionConfig);

fn prepare_entry(dataset: &Dataset, options: &AnalysisOptions, saved_session: Option<SessionConfig>,
    state: &Arc<Mutex<Snapshot>>, cancel: &AtomicBool) -> Result<PreparedEntry> {
    if dataset.values.is_empty() && !dataset.channel_names.is_empty() {
        let session = saved_session.unwrap_or_else(|| dataset_session(dataset, 2));
        session.validate()?;
        return Ok((None, None, None, session));
    }
    let (analysis, frame, measurement, session) = prepare_dataset(dataset, options, saved_session, state, cancel)?;
    Ok((Some(Arc::new(analysis)), Some(Arc::new(frame)), Some(Arc::new(measurement)), session))
}

fn dataset_session(dataset: &Dataset, count: usize) -> SessionConfig {
    let mut session = SessionConfig::default();
    session.title = dataset.title.clone();
    // Frequency-only imports can have no sampling clock. Their acquisition controls use defaults.
    if dataset.sample_rate != 0. || !dataset.values.is_empty() {
        session.acquisition.sample_rate = dataset.sample_rate;
    }
    session.acquisition.frame_size = count;
    session.ai_channels = dataset.channel_names.iter().enumerate().map(|(i,name)| vna_core::ChannelConfig {
        name: name.clone(), physical_name: format!("ai{i}"),
        label: dataset.metadata.get("dasp_channel_labels").and_then(|labels| labels[name].as_str())
            .unwrap_or_default().to_owned(),
        engineering_unit: dataset.units.get(i).cloned().unwrap_or_else(|| "V".into()),
        db_reference: vna_formats::legacy_vna::channel_db_reference(dataset, i).unwrap_or(1.),
        ..vna_core::ChannelConfig::default()
    }).collect();
    session.acquisition.reference_channel = session.ai_channels[0].name.clone();
    session
}

fn update_test_condition(view: &mut Snapshot, vna: &Path, readme: vna_formats::text::ConditionReadme, notes: Option<String>) {
    let readme = Arc::new(readme);
    if let Some(notes) = notes.as_ref().or(readme.condition.as_ref()) {
        view.notes.clone_from(notes);
        view.session.notes.clone_from(notes);
        view.test_notes_edited = false;
    }
    if let Some(entry) = view.datasets.iter_mut()
        .find(|entry| Some(entry.id) == view.active_dataset && entry.source == vna)
    {
        entry.readme = Some(readme.clone());
        entry.notes.clone_from(&view.notes);
        entry.session.notes.clone_from(&view.notes);
    }
    view.status = format!("已保存 {}", vna.with_file_name("readme.txt").display());
    view.test_condition_file = Some(vna.to_owned());
    view.readme = Some(readme);
    view.error = None;
}

fn open_test_configuration(path: &Path, state: &Arc<Mutex<Snapshot>>, cancel: &AtomicBool) -> Result<bool> {
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or_default();
    let (mut session, display) = if extension.eq_ignore_ascii_case("json") {
        let Some((session, display)) = vna_formats::session::read_configuration_only(path)? else { return Ok(false); };
        (session, display.map(Arc::new))
    } else if extension.eq_ignore_ascii_case("vna") || extension.eq_ignore_ascii_case("mat") {
        let Some(config) = vna_formats::legacy_vna::read_configuration_only(path)? else { return Ok(false); };
        (config.session, Some(Arc::new(config.display)))
    } else {
        return Ok(false);
    };
    let readme = (!extension.eq_ignore_ascii_case("json"))
        .then(|| Arc::new(vna_formats::text::read_condition_notes(path, false)));
    if let Some(readme) = &readme {
        session.notes = readme.notes(&session.notes).to_owned();
    }
    if cancel.load(Ordering::Relaxed) { return Ok(true); }
    update(state, |view| {
        clear_data_selection(view);
        view.notes.clone_from(&session.notes);
        view.session = session;
        view.readme = readme;
        view.test_configuration_display = display;
        view.test_condition_file = vna_formats::text::ReadmeEditor::supports(path).then(|| path.to_owned());
        view.source_path = Some(path.to_owned());
        view.status = format!("已加载采集配置：{}", path.display());
    });
    Ok(true)
}

fn save(path: &Path, state: &Arc<Mutex<Snapshot>>, product: Product,
    display: Option<&vna_formats::legacy_vna::LegacyDisplay>, notes: Option<String>,
    preview: Option<(vna_formats::text::ReadmeEditor, String, String)>,
    configuration: Option<SessionConfig>,
) -> Result<()> {
    let mut snapshot = state.lock().unwrap_or_else(|e|e.into_inner()).clone();
    let configuration_only = snapshot.dataset.is_none() && snapshot.frame.is_none();
    if let Some(session) = configuration {
        if !configuration_only {
            return Err(Error::Invalid("当前已有测量数据，请重新打开保存对话框".into()));
        }
        snapshot.session = session;
    }
    let edited = notes.is_some();
    if let Some(notes) = notes {
        snapshot.test_notes_edited = true;
        snapshot.session.notes.clone_from(&notes);
        snapshot.notes = notes;
    }
    let condition = if product == Product::Test && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("vna")) {
        let (notes, readme) = match &preview {
            Some((editor, text, fallback)) if !edited => (fallback.as_str(), Some((editor, text.as_str()))),
            Some((editor, text, _)) => (snapshot.notes.as_str(), Some((editor, text.as_str()))),
            None => (snapshot.notes.as_str(), None),
        };
        let condition = vna_formats::text::ConditionSave::prepare_with_preview(
            path, notes, snapshot.test_notes_edited, readme,
        )?;
        snapshot.session.notes.clone_from(&condition.notes);
        Some(condition)
    } else { None };
    let status = if product == Product::Test
        && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
    {
        if let Some(dataset) = snapshot.dataset.as_ref().filter(|dataset| dataset.values.is_empty()) {
            let archive = snapshot.datasets.iter().find(|entry| Some(entry.id) == snapshot.active_dataset)
                .and_then(|entry| entry.recorded_vna.as_deref())
                .ok_or_else(|| Error::Invalid("当前数据没有可保存的 VNA 存档谱".into()))?;
            let saved_display = if display.is_none() {
                dataset.metadata.get("legacy_display").map(|value| serde_json::from_value(value.clone())).transpose()?
            } else { None };
            vna_formats::session::write_spectral_session(path, &snapshot.session, dataset,
                archive, display.or(saved_display.as_ref()))?;
        } else if let Some(dataset) = &snapshot.dataset {
            let frame = dataset.frame(0, 0, dataset.values.first().map_or(0, Vec::len))?;
            let session = dataset_export_session(&snapshot.session, dataset, &frame)?;
            let measurement = if snapshot.frame.as_ref().is_some_and(|preview| {
                preview.channel_names == frame.channel_names
                    && preview.volts.first().map(Vec::len) == Some(session.acquisition.frame_size)
            }) {
                snapshot.measurement.clone()
            } else {
                None
            };
            let measurement = match measurement {
                Some(measurement) => measurement,
                None => Arc::new(Processor::new(session.clone(), false)?.process(&frame)?),
            };
            vna_formats::session::write_session_with_display(path, &session, Some(&frame), Some(&measurement), display)?;
        } else {
            vna_formats::session::write_session_with_display(
                path, &snapshot.session, snapshot.frame.as_deref(), snapshot.measurement.as_deref(), display,
            )?;
        }
        format!("已保存会话到 {}", path.display())
    } else if condition.is_some() && configuration_only {
        vna_formats::legacy_vna::write_configuration(path, &snapshot.session, display)?;
        format!("已保存会话到 {}", path.display())
    } else {
        save_payload(path, &snapshot, display)?
    };
    if let Some(condition) = condition {
        condition.finish()?;
        let readme = vna_formats::text::read_condition_notes(path, false);
        update(state, |view| {
            if configuration_only {
                view.session = snapshot.session.clone();
            }
            view.notes.clone_from(&snapshot.session.notes);
            view.session.notes = snapshot.session.notes;
            view.readme = Some(Arc::new(readme));
            view.test_notes_edited = false;
            view.test_condition_file = vna_formats::text::ReadmeEditor::supports(path)
                .then(|| path.to_owned());
            view.source_path = Some(path.to_owned());
            view.status = status;
        });
    } else {
        update(state, |view| {
            if product == Product::Test {
                view.source_path = Some(path.to_owned());
                if configuration_only {
                    view.session = snapshot.session.clone();
                    view.notes.clone_from(&snapshot.session.notes);
                }
            }
            if edited {
                view.notes = snapshot.notes;
                view.session.notes = snapshot.session.notes;
                view.test_notes_edited = snapshot.test_notes_edited;
            }
            view.status = status;
        });
    }
    Ok(())
}

fn restore_acquisition_settings(view: &mut Snapshot, settings: crate::acquisition_defaults::Settings,
    status: &str, notices: Vec<String>) {
    if view.frame.is_none() && view.dataset.is_none() && view.imported.is_none() {
        view.session = settings.session.clone();
        view.session.notes.clone_from(&view.notes);
    }
    view.backend.clone_from(&settings.backend);
    view.restored_acquisition_default = Some(Arc::new(settings));
    view.acquisition_import_notices = notices;
    view.status = status.into();
}

fn save_payload(path: &Path, snapshot: &Snapshot, display: Option<&vna_formats::legacy_vna::LegacyDisplay>) -> Result<String> {
    if let Some(dataset) = &snapshot.dataset {
        let recorded_vna = snapshot.datasets.iter().find(|entry| {
            Some(entry.id) == snapshot.active_dataset && Arc::ptr_eq(&entry.dataset, dataset)
        }).and_then(|entry| entry.recorded_vna.as_deref());
        if dataset.values.is_empty() {
            let is_vna = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vna"));
            let archive = recorded_vna.filter(|_| is_vna)
                .ok_or_else(|| Error::Invalid("当前 VNA 没有原始时程，请另存 VNA 或从图窗／工作区导出曲线".into()))?;
            let saved_display = if display.is_none() {
                dataset.metadata.get("legacy_display").map(|value| serde_json::from_value(value.clone())).transpose()?
            } else { None };
            vna_formats::legacy_vna::write_archived_spectra(path, &snapshot.session,
                display.or(saved_display.as_ref()), archive)?;
            return Ok(format!("已导出 VNA 存档谱：{}", path.display()));
        }
        let frame = dataset.frame(0, 0, dataset.values[0].len())?;
        match path.extension().and_then(|v|v.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
            "vna" | "h5" | "hdf5" => {
                let mut session = dataset_export_session(&snapshot.session, dataset, &frame)?;
                let is_vna = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("vna"));
                let recorded: Vec<vna_formats::legacy_vna::RecordedChannelSettings> = if is_vna {
                    dataset.metadata.get("legacy_recorded_channel_settings")
                        .map(|value| serde_json::from_value(value.clone())).transpose()?.unwrap_or_default()
                } else {
                    Vec::new()
                };
                for (index, name) in dataset.channel_names.iter().enumerate() {
                    let Some(channel) = session.ai_channels.iter_mut().find(|channel| &channel.name == name) else { continue };
                    if let Some(settings) = recorded.get(index) {
                        settings.apply_to_export(channel);
                    }
                }
                if is_vna {
                    if let Some(recorded) = recorded_vna {
                        let saved_display = if display.is_none() {
                            dataset.metadata.get("legacy_display").map(|value| serde_json::from_value(value.clone())).transpose()?
                        } else { None };
                        vna_formats::legacy_vna::write_recorded(path, &session, &frame,
                            display.or(saved_display.as_ref()), recorded)?;
                    } else {
                        vna_formats::legacy_vna::write_with_display(path, &session, &frame, None, display)?;
                    }
                } else {
                    vna_formats::hdf5::write(path, &session, &frame, None)?;
                }
            }
            "mat" => vna_formats::mat::write_dataset(path,dataset)?,
            "csv" => vna_formats::text::write_csv(path,&frame)?,
            "npz" => vna_formats::write_npz(path,&frame,None)?,
            "json" => vna_formats::session::atomic_write(path, |file| {
                serde_json::to_writer_pretty(file,dataset.as_ref())?; Ok(())
            })?,
            _ => return Err(Error::Invalid("原始数据导出支持 VNA、HDF5、MAT、CSV、NPZ 和 JSON".into())),
        }
        let partial=dataset.metadata.get("partial_preview").and_then(serde_json::Value::as_bool)==Some(true);
        return Ok(format!("{}：{}",
            if partial{"已导出预览区间"}else{"已导出完整原始数据"},path.display()));
    }
    save_frame_payload(path, snapshot, display)
}

fn dataset_export_session(session: &SessionConfig, dataset: &Dataset, frame: &Frame) -> Result<SessionConfig> {
    let mut session = session.clone();
    session.acquisition.sample_rate = frame.sample_rate;
    session.acquisition.frame_size = frame.volts[0].len();
    let calibrations: Vec<vna_core::analysis::Calibration> = dataset.metadata.get("channel_calibrations")
        .map(|value| serde_json::from_value(value.clone())).transpose()?.unwrap_or_default();
    for (name, calibration) in dataset.channel_names.iter().zip(&calibrations) {
        if let Some(channel) = session.ai_channels.iter_mut().find(|channel| &channel.name == name) {
            channel.sensitivity = calibration.factor;
            channel.per_eu_mode = "/Volt".into();
            channel.engineering_unit.clone_from(&calibration.unit);
        }
    }
    Ok(session)
}

fn save_frame_payload(path: &Path, snapshot: &Snapshot, display: Option<&vna_formats::legacy_vna::LegacyDisplay>) -> Result<String> {
    let frame = snapshot.frame.as_ref().ok_or_else(|| Error::Invalid("没有可保存的数据".into()))?;
    match path.extension().and_then(|v|v.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "vna" => vna_formats::legacy_vna::write_with_display(path, &snapshot.session, frame, snapshot.measurement.as_deref(), display)?,
        "h5" | "hdf5" => vna_formats::hdf5::write(path, &snapshot.session, frame, snapshot.measurement.as_deref())?,
        "csv" => vna_formats::text::write_csv(path,frame)?,
        "npz" => vna_formats::write_npz(path,frame,snapshot.measurement.as_deref())?,
        "mat" => vna_formats::mat::write_dataset(path,&vna_core::Dataset {
            title: snapshot.session.title.clone(), sample_rate: frame.sample_rate,
            channel_names: frame.channel_names.clone(), values: frame.volts.clone(),
            units: vec!["V".into();frame.channel_names.len()], metadata: frame.metadata.clone(),
        })?,
        "json" => vna_formats::session::write_session(path,&snapshot.session,Some(frame),snapshot.measurement.as_deref())?,
        _ => return Err(Error::Invalid("测量存档支持 VNA、HDF5、MAT、CSV、NPZ 和 JSON".into())),
    }
    Ok(format!("已保存：{}",path.display()))
}

#[cfg(test)]
mod host_import_tests {
    use super::*;

    #[test]
    fn host_batch_stops_on_failure_and_close_releases_sources_for_reloading() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first.csv");
        let missing = directory.path().join("missing.csv");
        let last = directory.path().join("last.csv");
        let shared = directory.path().join("shared.csv");
        for path in [&first, &last, &shared] {
            std::fs::write(path, "Time,ACC_H1\n0,5\n1,8\n").unwrap();
        }
        let state = Arc::new(Mutex::new(Snapshot::default()));
        let workspace = Arc::new(Mutex::new(vna_core::workspace::Workspace::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let options = vna_formats::external_import::Options {
            kind: vna_formats::external_import::Kind::Log, ..Default::default()
        };
        import_table(&shared, &options, &state, &workspace, &cancel).unwrap();
        load_many(vec![first.clone(), missing.clone(), last.clone()], &state, &workspace, &cancel, true, None).unwrap();
        let (ids, loaded_document) = {
            let view = state.lock().unwrap();
            let report = view.load_report.as_ref().unwrap();
            assert!(report.finished && report.stopped_on_error);
            assert!(report.outcomes[0].result.is_ok());
            assert_eq!(report.outcomes[1].path, missing);
            assert!(report.outcomes[1].result.is_err());
            assert_eq!(report.skipped, [last.clone()]);
            assert_eq!(view.tables.len(), 2);
            assert!(Arc::ptr_eq(&view.workspace, &workspace.lock().unwrap().document));
            (view.tables.iter().map(|entry| entry.id).collect::<Vec<_>>(), Arc::clone(&view.workspace))
        };
        close_host_files(&state, &workspace, &ids, &[], true);
        {
            let view = state.lock().unwrap();
            assert!(view.load_report.is_none());
            assert_eq!(view.tables.len(), 1);
            assert_eq!(view.tables[0].source, shared);
            assert_eq!(view.workspace.curves.len(), 1);
            assert_eq!(view.workspace.log_sources.len(), 1);
            assert_eq!(loaded_document.curves.len(), 2);
            assert!(Arc::ptr_eq(&view.workspace, &workspace.lock().unwrap().document));
        }
        let history = workspace.lock().unwrap().history();
        assert!(history.undo.iter().chain(&history.redo).all(|document| {
            document.curves.iter().all(|curve| curve.provenance.source_files
                == [shared.to_string_lossy().as_ref()])
        }));
        load_many(vec![first, last], &state, &workspace, &cancel, true, None).unwrap();
        let view = state.lock().unwrap();
        assert_eq!(view.tables.len(), 3);
        assert_eq!(view.workspace.log_sources.len(), 3);
        assert!(view.load_report.as_ref().unwrap().outcomes.iter().all(|item| item.result.is_ok()));
    }
}

#[cfg(test)]
mod acquisition_processing_tests {
    use super::*;

    #[test]
    fn failed_recording_ignores_queued_frames_and_keeps_its_original_error() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("recording");
        let mut session = SessionConfig::default();
        session.ai_channels.truncate(1);
        session.acquisition.frame_size = 16;
        let mut processing = Processing::new(session.clone(), Mode::Record, Some(path.clone()), "simulated".into()).unwrap();
        let state = Arc::new(Mutex::new(Snapshot::default()));
        let mut baselines = vna_core::dc_baselines::Memory::default();
        let frame = |index, name: &str| Frame {
            sample_rate: session.acquisition.sample_rate,
            channel_names: vec![name.into()],
            volts: vec![vec![index as f64; 16]],
            frame_index: index,
            start_unix_ns: 0,
            metadata: Default::default(),
        };
        processing.consume(frame(1, "ai0"), &state, &mut baselines, false).unwrap();
        let error = processing.consume(frame(2, "ai1"), &state, &mut baselines, false)
            .unwrap_err().to_string();
        assert!(error.contains("通道名称或顺序") && error.contains("ai0") && error.contains("ai1"));
        processing.finish(Some(&error)).unwrap();
        let revision = state.lock().unwrap().revision;

        assert!(!processing.consume(frame(3, "ai0"), &state, &mut baselines, false).unwrap());
        processing.finish(None).unwrap();
        assert_eq!(state.lock().unwrap().revision, revision);
        let manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(path.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["error"], error);
        assert_eq!(manifest["completed"], false);
        assert_eq!(manifest["total_samples"], 16);
        let mut reader = vna_formats::recording::RecordingReader::open(&path).unwrap();
        assert_eq!(reader.read(32).unwrap().unwrap().volts, vec![vec![1.; 16]]);
        assert!(reader.read(32).unwrap().is_none());
    }

    #[test]
    fn preview_refresh_keeps_complete_frames_by_default_and_can_roll_between_them() {
        for mode in [Mode::Instant, Mode::Average] {
            for rolling in [false, true] {
                let mut session = SessionConfig::default();
                session.ai_channels.truncate(1);
                session.acquisition.frame_size = 16;
                let sample_rate = session.acquisition.sample_rate;
                let mut processing = Processing::new(session, mode, None, "simulated".into()).unwrap();
                let state = Arc::new(Mutex::new(Snapshot::default()));
                let mut baselines = vna_core::dc_baselines::Memory::default();
                let mut feed = |index| {
                    let start = index * 8;
                    let frame = Frame {
                        sample_rate, channel_names: vec!["ai0".into()],
                        volts: vec![(start..start + 8).map(|n| f64::from(n) / 100.0).collect()],
                        frame_index: index as u64, start_unix_ns: 0, metadata: Default::default(),
                    };
                    assert!(!processing.consume(frame, &state, &mut baselines, rolling).unwrap());
                    state.lock().unwrap().clone()
                };
                let first_half = feed(0);
                assert!(first_half.frame.is_none());
                assert_eq!(first_half.time.first().map_or(0, Vec::len), if rolling { 8 } else { 0 });
                let first = feed(1);
                let partial = feed(2);
                assert!(Arc::ptr_eq(first.frame.as_ref().unwrap(), partial.frame.as_ref().unwrap()));
                assert_eq!(first.average_count, partial.average_count);
                assert_eq!(partial.time[0][0], if rolling { 0.08 } else { 0.0 });
                assert_eq!(partial.time[0][15], if rolling { 0.23 } else { 0.15 });
                if !rolling {
                    assert!(Arc::ptr_eq(&first.time, &partial.time));
                }
                let second = feed(3);
                assert_eq!(second.time[0], second.frame.as_ref().unwrap().volts[0]);
                assert_eq!(second.time[0][0], 0.16);
                assert_eq!(second.samples, 32);
                assert_eq!(second.average_count, if mode == Mode::Average { 2 } else { 0 });
            }
        }
    }
}

#[cfg(test)]
mod acquisition_baseline_tests {
    use super::*;
    use serde_json::json;

    fn source(index: u64, offset: u64, values: Vec<f64>, zeros: u64, complete: bool) -> Frame {
        Frame {
            sample_rate: 1000.0, channel_names: vec!["ai0".into()], volts: vec![values],
            frame_index: index, start_unix_ns: 0, metadata: [
                ("backend".into(), json!("usb")),
                ("sample_start_index".into(), json!(offset)),
                ("usb_dc_identities".into(), json!({"ai0": ["USB device", "profile", 0, "bias"]})),
                ("usb_adc_rails".into(), json!({"ai0": [-10.0, 10.0]})),
                ("startup_zero_prefix".into(), json!({
                    "policy": vna_core::dc_stream::STARTUP_ZERO_POLICY,
                    "channels": ["ai0", "ai1", "ai2", "ai3"], "samples": zeros, "complete": complete,
                })),
            ].into(),
        }
    }

    #[test]
    fn usb_restart_uses_the_remembered_baseline_and_keeps_all_samples() {
        let mut session = SessionConfig::default();
        session.ai_channels.truncate(1);
        session.ai_channels[0].coupling = "bias".into();
        session.acquisition.sample_rate = 1000.0;
        session.acquisition.frame_size = 16;
        vna_core::dc_baselines::apply_usb_defaults(&mut session);
        let fresh_processing = || Processing::new(session.clone(), Mode::Instant, None, "usb".into()).unwrap();
        let state = Arc::new(Mutex::new(Snapshot::default()));
        let mut memory = vna_core::dc_baselines::Memory::default();
        let mut first = fresh_processing();
        first.consume(source(0, 0, vec![0.0; 9], 9, false), &state, &mut memory, false).unwrap();
        for index in 0..10 {
            first.consume(source(index + 1, 9 + 100 * index, vec![3.0; 100], 9, true),
                &state, &mut memory, false).unwrap();
        }
        assert_eq!(first.samples, 1009);
        assert_eq!(first.quality.report(1.0).unwrap().channels["ai0"].processed_voltage.as_ref().unwrap().rms_v, 0.0);

        let restart = |memory: &mut vna_core::dc_baselines::Memory| {
            let mut run = fresh_processing();
            run.consume(source(0, 0, vec![0.0; 9], 9, false), &state, memory, false).unwrap();
            let mut second = vec![0.0, 0.0];
            second.extend([3.25; 14]);
            run.consume(source(1, 9, second, 11, true), &state, memory, false).unwrap();
            let snapshot = state.lock().unwrap();
            assert_eq!(snapshot.samples, 25);
            let captured = snapshot.frame.as_ref().unwrap();
            assert_eq!(captured.volts[0][..11], [0.0; 11]);
            assert_eq!(captured.metadata["startup_zero_prefix"]["channels"], json!(["ai0", "ai1", "ai2", "ai3"]));
            assert!(captured.metadata.get("usb_dc_identities").is_none());
            captured.clone()
        };

        let remembered = restart(&mut memory);
        assert_eq!(remembered.metadata["dc_removal"]["channels"]["ai0"]["initial_baseline_v"], 3.0);
        assert!(remembered.volts[0][11] > 0.24);
        memory.clear();
        let cleared = restart(&mut memory);
        assert_eq!(cleared.metadata["dc_removal"]["channels"]["ai0"]["initialization"], "first_sample_steady_state");
        assert_eq!(cleared.volts[0][11], 0.0);
    }
}
