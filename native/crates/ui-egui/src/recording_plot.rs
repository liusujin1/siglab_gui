use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use egui::{Color32, Context, Rect, TextureHandle, TextureOptions};
use egui_plot::{PlotBounds, PlotTransform};
use vna_core::Result;

use crate::recording_raster::{self, Axes, Image, RecordingInfo, Sample, Trace, View};

#[derive(PartialEq)]
pub(crate) struct Source {
    pub path: PathBuf,
    pub dataset: u64,
    pub channels: Vec<String>,
    pub range: Option<Range<u64>>,
    pub samples: Option<u64>,
}

struct Job<T> {
    result: Receiver<std::result::Result<T, String>>,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU32>,
}

impl<T: Send + 'static> Job<T> {
    fn start(work: impl FnOnce(&AtomicBool, &AtomicU32) -> Result<T> + Send + 'static) -> Self {
        let (sender, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU32::new(0));
        let worker_cancel = cancel.clone();
        let worker_progress = progress.clone();
        std::thread::spawn(move || {
            let _ = sender
                .send(work(&worker_cancel, &worker_progress).map_err(|error| error.to_string()));
        });
        Self {
            result,
            cancel,
            progress,
        }
    }

    fn poll(&self) -> Option<std::result::Result<T, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("时程读取任务已退出".into())),
        }
    }

    fn fraction(&self) -> f32 {
        self.progress.load(Ordering::Relaxed) as f32 / 1000.
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Opening {
    job: Option<Job<RecordingInfo>>,
    info: Option<Arc<RecordingInfo>>,
    error: Option<String>,
}

#[derive(Clone, PartialEq)]
struct FrameRequest {
    view: View,
    axes: Axes,
    traces: Vec<Trace>,
}

struct Rendered {
    request: FrameRequest,
    image: Arc<Image>,
    texture: Option<TextureHandle>,
    texture_size: [usize; 2],
    colors: Vec<Option<Color32>>,
}

impl Clone for Rendered {
    fn clone(&self) -> Self {
        Self {
            request: self.request.clone(),
            image: self.image.clone(),
            texture: None,
            texture_size: [0; 2],
            colors: Vec::new(),
        }
    }
}

impl Rendered {
    fn new(request: FrameRequest, image: Image) -> Self {
        Self {
            request,
            image: Arc::new(image),
            texture: None,
            texture_size: [0; 2],
            colors: Vec::new(),
        }
    }

    fn texture(&mut self, ctx: &Context, size: [usize; 2], colors: &[Option<Color32>]) -> egui::TextureId {
        let source_size = self.image.size();
        let size = [size[0].min(source_size[0]), size[1].min(source_size[1])];
        if self.texture_size != size || self.colors != colors {
            let image = self.image.paint(colors, size);
            self.colors = colors.to_vec();
            if let Some(texture) = &mut self.texture {
                texture.set(image, TextureOptions::NEAREST);
            } else {
                self.texture =
                    Some(ctx.load_texture("recording waveform", image, TextureOptions::NEAREST));
            }
            self.texture_size = size;
        }
        self.texture.as_ref().unwrap().id()
    }
}

fn visible_image(
    image: PlotBounds, transform: &PlotTransform, clip: Rect,
) -> Option<(Rect, Rect)> {
    let [left, bottom] = image.min();
    let [right, top] = image.max();
    let visible = clip.intersect(*transform.frame());
    if !visible.is_positive() {
        return None;
    }
    let visible_min = transform.value_from_position(visible.left_bottom());
    let visible_max = transform.value_from_position(visible.right_top());
    let x = left.max(visible_min.x)..right.min(visible_max.x);
    let y = bottom.max(visible_min.y)..top.min(visible_max.y);
    if x.is_empty() || y.is_empty() {
        return None;
    }
    let rect = Rect::from_min_max(
        egui::pos2(transform.position_from_point_x(x.start), transform.position_from_point_y(y.end)),
        egui::pos2(transform.position_from_point_x(x.end), transform.position_from_point_y(y.start)),
    ).intersect(visible);
    let u = |value| ((value - left) / (right - left)) as f32;
    let v = |value| ((top - value) / (top - bottom)) as f32;
    let uv = Rect::from_min_max(egui::pos2(u(x.start), v(y.end)), egui::pos2(u(x.end), v(y.start)));
    rect.is_positive().then_some((rect, uv))
}

#[derive(Clone, Copy)]
pub(crate) enum PickTarget {
    Plot {
        clicked: bool,
        dragged: bool,
        revision: Option<u64>,
    },
    Annotation {
        index: usize,
    },
}

struct PointRequest {
    target: PickTarget,
    axes: Axes,
    traces: Vec<Trace>,
    point: [f64; 2],
    scale: [f64; 2],
}

#[derive(Clone)]
pub(crate) struct RecordingPlot {
    layers: Vec<Layer>,
    export: Option<usize>,
}

pub(crate) struct PlotInfo {
    time: [[f64; 2]; 2],
    pub extents: Vec<recording_raster::ChannelExtent>,
}

impl PlotInfo {
    pub fn time_extent(&self, logarithmic: bool) -> [f64; 2] {
        self.time[usize::from(logarithmic)]
    }
}

impl RecordingPlot {
    pub fn new(sources: Vec<Source>) -> Self {
        Self { layers: sources.into_iter().map(Layer::new).collect(), export: None }
    }

    pub fn matches(&self, sources: &[Source]) -> bool {
        self.layers.len() == sources.len() &&
            self.layers.iter().zip(sources).all(|(layer, source)| layer.source.as_ref() == source)
    }

    fn layers(&self) -> impl Iterator<Item = (usize, &Layer)> {
        self.layers.iter().scan(0, |offset, layer| {
            let start = *offset;
            *offset += layer.source.channels.len();
            Some((start, layer))
        })
    }

    fn layers_mut(&mut self) -> impl Iterator<Item = (usize, &mut Layer)> {
        self.layers.iter_mut().scan(0, |offset, layer| {
            let start = *offset;
            *offset += layer.source.channels.len();
            Some((start, layer))
        })
    }

    pub fn channel(&self, key: &str, available: &[String]) -> Option<usize> {
        self.layers().find_map(|(offset, layer)| layer.channel(key, available).map(|channel| offset + channel))
    }

    fn export_index(&self, key: Option<&str>) -> usize {
        key.and_then(|key| self.layers.iter().position(|layer| layer.channel(key, &[]).is_some())).unwrap_or(0)
    }

    pub fn export_source(&self, key: Option<&str>) -> (&Path, Option<Range<u64>>) {
        let source = &self.layers[self.export_index(key)].source;
        (&source.path, source.range.clone())
    }

    pub fn request_export(&mut self, key: Option<&str>) {
        self.export = Some(self.export_index(key));
    }

    pub fn export_requested(&self) -> bool {
        self.export.is_some()
    }

    pub fn take_export(&mut self) -> Option<(PathBuf, Option<Range<u64>>)> {
        let source = &self.layers[self.export.take()?].source;
        Some((source.path.clone(), source.range.clone()))
    }

    pub fn info(&self) -> Option<PlotInfo> {
        let mut time = [[f64::INFINITY, f64::NEG_INFINITY]; 2];
        let mut extents = Vec::new();
        for layer in &self.layers {
            let info = layer.info()?;
            for (index, extent) in time.iter_mut().enumerate() {
                let [min, max] = info.time_extent(index == 1);
                *extent = [extent[0].min(min), extent[1].max(max)];
            }
            extents.extend_from_slice(&info.extents);
        }
        Some(PlotInfo { time, extents })
    }

    pub fn opening_error(&self) -> Option<String> {
        self.layers.iter().find_map(Layer::opening_error)
    }

    pub fn prepare(&mut self, ctx: &Context) {
        for layer in &mut self.layers {
            layer.prepare(ctx);
        }
    }

    pub fn status(&self) -> Option<String> {
        self.layers.iter().find_map(Layer::status)
    }

    pub fn image(
        &mut self, ctx: &Context, transform: &PlotTransform, clip: Rect,
        axes: Axes, traces: &[Trace], colors: &[Option<Color32>],
    ) -> Option<egui::Shape> {
        let mut shapes: Vec<_> = self.layers_mut().filter_map(|(offset, layer)| {
            let (indices, traces): (Vec<_>, Vec<_>) = layer_traces(traces, offset, layer.source.channels.len()).unzip();
            let colors = indices.into_iter().map(|index| colors[index]).collect::<Vec<_>>();
            layer.image(ctx, transform, clip, axes, &traces, &colors)
        }).collect();
        match shapes.len() {
            0 => None,
            1 => shapes.pop(),
            _ => Some(egui::Shape::Vec(shapes)),
        }
    }

    pub fn update_view(&mut self, ctx: &Context, transform: &PlotTransform, axes: Axes, traces: Vec<Trace>) {
        for (offset, layer) in self.layers_mut() {
            let traces = layer_traces(&traces, offset, layer.source.channels.len()).map(|(_, trace)| trace).collect();
            layer.update_view(ctx, transform, axes, traces);
        }
    }

    pub fn request_pick(
        &mut self, ctx: &Context, target: PickTarget, axes: Axes, traces: Vec<Trace>,
        transform: &PlotTransform, pointer: egui::Pos2,
    ) {
        let time = axes.time(transform.value_from_position(pointer).x);
        let nearest = self.layers().enumerate().filter_map(|(index, (offset, layer))| {
            layer_traces(&traces, offset, layer.source.channels.len()).next()?;
            let [left, right] = layer.info()?.time_extent(axes.logs[0]);
            Some((index, (left - time).max(time - right).max(0.)))
        }).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(index, _)| index);
        for (index, (offset, layer)) in self.layers_mut().enumerate() {
            if nearest == Some(index) {
                let traces = layer_traces(&traces, offset, layer.source.channels.len()).map(|(_, trace)| trace).collect();
                layer.request_pick(ctx, target, axes, traces, transform, pointer);
            } else {
                layer.pick = None;
                layer.pending_pick = None;
            }
        }
    }

    pub fn poll_pick(&mut self, ctx: &Context) -> Option<(PickTarget, Sample)> {
        self.layers_mut().find_map(|(offset, layer)| {
            let (target, mut sample) = layer.poll_pick(ctx)?;
            sample.channel += offset;
            if offset != 0 && !sample.values.is_empty() {
                let mut values = vec![f64::NAN; offset];
                values.append(&mut sample.values);
                sample.values = values;
            }
            Some((target, sample))
        })
    }
}

fn layer_traces(traces: &[Trace], offset: usize, count: usize) -> impl Iterator<Item = (usize, Trace)> + '_ {
    traces.iter().enumerate().filter_map(move |(index, trace)| {
        let channel = trace.channel.checked_sub(offset).filter(|channel| *channel < count)?;
        Some((index, Trace { channel, ..trace.clone() }))
    })
}

struct Layer {
    source: Arc<Source>,
    opening: Arc<Mutex<Opening>>,
    overview: Option<Rendered>,
    detail: Option<Rendered>,
    rendering: Option<(FrameRequest, Job<Image>)>,
    requested: Option<(FrameRequest, Instant)>,
    failed_request: Option<FrameRequest>,
    pick: Option<(PickTarget, Job<Sample>)>,
    pending_pick: Option<PointRequest>,
    error: Option<String>,
}

impl Clone for Layer {
    fn clone(&self) -> Self {
        let mut copy = Self::from_source(self.source.clone(), self.opening.clone());
        copy.overview = self.overview.clone();
        copy.detail = self.detail.clone();
        copy
    }
}

impl Layer {
    fn new(source: Source) -> Self {
        Self::from_source(Arc::new(source), Arc::default())
    }

    fn from_source(source: Arc<Source>, opening: Arc<Mutex<Opening>>) -> Self {
        Self {
            source,
            opening,
            overview: None,
            detail: None,
            rendering: None,
            requested: None,
            failed_request: None,
            pick: None,
            pending_pick: None,
            error: None,
        }
    }

    pub fn channel(&self, key: &str, available: &[String]) -> Option<usize> {
        let name = if let Some(key) = key.strip_prefix("data#") {
            let (id, key) = key.split_once("/ch/")?;
            if id.parse::<u64>().ok()? != self.source.dataset {
                return None;
            }
            key
        } else {
            available
                .get(key.strip_prefix("ch_")?.parse::<usize>().ok()?)?
                .as_str()
        };
        self.source
            .channels
            .iter()
            .position(|channel| channel == name)
    }

    pub fn info(&self) -> Option<Arc<RecordingInfo>> {
        self.opening.lock().unwrap().info.clone()
    }

    pub fn opening_error(&self) -> Option<String> {
        self.opening.lock().unwrap().error.clone()
    }

    pub fn prepare(&mut self, ctx: &Context) {
        let mut opening = self.opening.lock().unwrap();
        if let Some(result) = opening.job.as_ref().and_then(Job::poll) {
            opening.job = None;
            match result {
                Ok(info) => opening.info = Some(Arc::new(info)),
                Err(error) => opening.error = Some(error),
            }
        }
        if opening.info.is_none() && opening.error.is_none() && opening.job.is_none() {
            let source = self.source.clone();
            opening.job = Some(Job::start(move |cancel, progress| {
                recording_raster::read_extents(&source.path, &source.channels, source.range.clone(), cancel, progress)
            }));
        }
        if opening.job.is_some() || self.rendering.is_some() || self.pick.is_some() {
            ctx.request_repaint_after(Duration::from_millis(35));
        }
        let info = opening.info.clone();
        drop(opening);
        if let Some((request, cancelled, result)) =
            self.rendering.as_ref().and_then(|(request, job)| {
                job.poll()
                    .map(|result| (request.clone(), job.cancel.load(Ordering::Relaxed), result))
            })
        {
            self.rendering = None;
            if !cancelled {
                match result {
                    Ok(image) => {
                        let full_range = info.is_some_and(|info| {
                            let [min, max] = info.time_extent(request.axes.logs[0]);
                            request.axes.time(request.view.bounds.min()[0]) <= min
                                && request.axes.time(request.view.bounds.max()[0]) >= max
                        });
                        let rendered = Rendered::new(request, image);
                        if full_range {
                            self.overview = Some(rendered);
                        } else {
                            self.detail = Some(rendered);
                        }
                    }
                    Err(error) => {
                        self.error = Some(error);
                        self.failed_request = Some(request);
                    }
                }
            }
        }
    }

    pub fn status(&self) -> Option<String> {
        let opening = self.opening.lock().unwrap();
        if let Some(error) = opening.error.as_ref().or(self.error.as_ref()) {
            Some(error.clone())
        } else if let Some(job) = &opening.job {
            Some(format!("正在读取完整记录… {:.0}%", job.fraction() * 100.))
        } else if let Some((_, job)) = &self.rendering {
            Some(format!("正在绘制原始记录… {:.0}%", job.fraction() * 100.))
        } else {
            None
        }
    }

    fn frame_size(ctx: &Context, frame: egui::Rect) -> [usize; 2] {
        let limit = ctx.input(|input| input.max_texture_side).clamp(1, 2048);
        [frame.width(), frame.height()]
            .map(|side| ((side * ctx.pixels_per_point()).ceil() as usize).clamp(1, limit))
    }

    pub fn image(
        &mut self,
        ctx: &Context,
        transform: &PlotTransform,
        clip: Rect,
        axes: Axes,
        traces: &[Trace],
        colors: &[Option<Color32>],
    ) -> Option<egui::Shape> {
        if traces.is_empty() || colors.iter().all(Option::is_none) {
            return None;
        }
        let bounds = *transform.bounds();
        let matches = |rendered: &&mut Rendered| {
            rendered.request.axes == axes && rendered.request.traces == traces
        };
        let size = Self::frame_size(ctx, *transform.frame());
        let detail_matches = self.detail.as_mut().filter(matches);
        let rendered = if detail_matches
            .as_ref()
            .is_some_and(|image| image.request.view.bounds == bounds)
        {
            detail_matches
        } else {
            self.overview.as_mut().filter(matches).or(detail_matches)
        };
        let image = rendered?;
        let (rect, uv) = visible_image(image.image.view.bounds, transform, clip)?;
        let size = if image.request.view.bounds == bounds {
                size
            } else {
                image.image.size()
            };
        let mut mesh = egui::Mesh::with_texture(image.texture(ctx, size, colors));
        mesh.add_rect_with_uv(rect, uv, Color32::WHITE);
        Some(egui::Shape::mesh(mesh))
    }

    pub fn update_view(
        &mut self,
        ctx: &Context,
        transform: &PlotTransform,
        axes: Axes,
        traces: Vec<Trace>,
    ) {
        let bounds = *transform.bounds();
        let Some(info) = self.info() else {
            return;
        };
        if traces.is_empty() || !bounds.is_valid() {
            return;
        }
        let [start, end] = info.time_extent(axes.logs[0]);
        let full_range = axes.time(bounds.min()[0]) <= start && axes.time(bounds.max()[0]) >= end;
        let size = if full_range {
            let limit = ctx.input(|input| input.max_texture_side).max(1);
            [2048, 1024].map(|side| side.min(limit))
        } else {
            Self::frame_size(ctx, *transform.frame())
        };
        let request = FrameRequest {
            view: View { bounds, size },
            axes,
            traces,
        };
        if self.requested.as_ref().map(|(request, _)| request) != Some(&request) {
            if let Some((_, job)) = &self.rendering {
                job.cancel.store(true, Ordering::Relaxed);
            }
            self.requested = Some((request.clone(), Instant::now()));
            self.error = None;
        }
        if self.rendering.is_some() || self.failed_request.as_ref() == Some(&request) {
            return;
        }
        if self
            .detail
            .iter()
            .chain(&self.overview)
            .any(|image| image.request == request)
        {
            return;
        }
        let elapsed = self.requested.as_ref().unwrap().1.elapsed();
        let debounce = Duration::from_millis(100);
        if elapsed < debounce {
            ctx.request_repaint_after(debounce - elapsed);
            return;
        }
        let source = self.source.clone();
        let work = request.clone();
        self.rendering = Some((
            request,
            Job::start(move |cancel, progress| {
                recording_raster::detail(
                    &source.path,
                    &info,
                    work.view,
                    work.axes,
                    &work.traces,
                    cancel,
                    progress,
                )
            }),
        ));
        ctx.request_repaint_after(Duration::from_millis(35));
    }

    pub fn request_pick(
        &mut self,
        ctx: &Context,
        target: PickTarget,
        axes: Axes,
        traces: Vec<Trace>,
        transform: &PlotTransform,
        pointer: egui::Pos2,
    ) {
        if traces.is_empty() || self.info().is_none() {
            return;
        }
        let point = transform.value_from_position(pointer);
        self.pending_pick = Some(PointRequest {
            target,
            axes,
            traces,
            point: [point.x, point.y],
            scale: transform.dvalue_dpos(),
        });
        self.start_pick(ctx);
    }

    fn start_pick(&mut self, ctx: &Context) {
        if self.pick.is_some() {
            return;
        }
        let Some(info) = self.info() else {
            return;
        };
        let Some(request) = self.pending_pick.take() else {
            return;
        };
        let source = self.source.clone();
        self.pick = Some((
            request.target,
            Job::start(move |cancel, _| {
                recording_raster::pick(
                    &source.path,
                    &info,
                    request.axes,
                    &request.traces,
                    request.point,
                    request.scale,
                    cancel,
                )
            }),
        ));
        ctx.request_repaint_after(Duration::from_millis(16));
    }

    pub fn poll_pick(&mut self, ctx: &Context) -> Option<(PickTarget, Sample)> {
        let (target, result) = self
            .pick
            .as_ref()
            .and_then(|(target, job)| job.poll().map(|result| (*target, result)))?;
        self.pick = None;
        self.start_pick(ctx);
        result.ok().map(|sample| (target, sample))
    }
}
