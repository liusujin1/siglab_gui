use std::borrow::Cow;
use std::f64::consts::TAU;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use vna_core::{Error, Result};

use super::ModalShapeScene;

const WIDTH: u16 = 900;
const HEIGHT: u16 = 650;
const DELAY_CS: u16 = 8;
const PALETTE: [u8; 24] = [
    255, 255, 255, 156, 163, 175, 120, 130, 145, 31, 119, 180, 215, 38, 61, 16, 32, 51, 237, 243,
    250, 29, 114, 201,
];

pub(crate) fn write(
    path: &Path,
    scene: &ModalShapeScene,
    count: usize,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize),
) -> Result<()> {
    scene.shape.validate()?;
    if !(8..=96).contains(&count) {
        return Err(Error::Invalid("GIF 帧数无效".into()));
    }
    let (sin_az, cos_az) = scene.camera.azimuth.to_radians().sin_cos();
    let (sin_el, cos_el) = scene.camera.elevation.to_radians().sin_cos();
    let project = |[x, y, z]: [f64; 3]| {
        [
            -x * sin_az + y * cos_az,
            -x * cos_az * sin_el - y * sin_az * sin_el + z * cos_el,
        ]
    };
    let mut projected = Vec::with_capacity(count);
    let mut low = [f64::INFINITY; 2];
    let mut high = [f64::NEG_INFINITY; 2];
    let mut bound = |point: [f64; 2]| -> Result<[f64; 2]> {
        for (axis, value) in point.into_iter().enumerate() {
            if !value.is_finite() {
                return Err(Error::Invalid("GIF 振型投影超出范围".into()));
            }
            low[axis] = low[axis].min(value);
            high[axis] = high[axis].max(value);
        }
        Ok(point)
    };
    for point in &scene.shape.points {
        bound(project(point.coordinates))?;
    }
    for index in 0..count {
        check_cancel(cancel)?;
        let phase = TAU * index as f64 / count as f64;
        let points = scene.shape.positions(phase, scene.amplitude)?;
        projected.push(
            points
                .into_iter()
                .map(project)
                .map(&mut bound)
                .collect::<Result<Vec<_>>>()?,
        );
    }

    let screen = [f64::from(WIDTH), f64::from(HEIGHT)];
    let mut span = [0.; 2];
    for axis in 0..2 {
        if low[axis] == high[axis] {
            low[axis] = -1.;
            high[axis] = 1.;
        }
        let padding = 0.12 * (high[axis] - low[axis]).max(1e-9);
        low[axis] -= padding;
        high[axis] += padding;
        span[axis] = (high[axis] - low[axis]).max(1e-9);
    }
    let scale = ((screen[0] - 76.) / span[0]).min((screen[1] - 76.) / span[1]);
    if !scale.is_finite() || scale <= 0. {
        return Err(Error::Invalid("GIF 振型坐标范围无效".into()));
    }
    let offset: [f64; 2] =
        std::array::from_fn(|axis| (screen[axis] - span[axis] * scale) / 2. - low[axis] * scale);
    if offset.iter().any(|value| !value.is_finite()) {
        return Err(Error::Invalid("GIF 振型坐标范围无效".into()));
    }
    let to_pixel = |[x, y]: [f64; 2]| {
        [
            (x * scale + offset[0]).clamp(-6., screen[0] + 6.) as i32,
            (screen[1] - (y * scale + offset[1])).clamp(-6., screen[1] + 6.) as i32,
        ]
    };

    let default_lines;
    let lines = if scene.shape.lines.is_empty() {
        default_lines = (1..scene.shape.points.len())
            .map(|i| [i - 1, i])
            .collect::<Vec<_>>();
        &default_lines
    } else {
        &scene.shape.lines
    };
    let encoding_error = |err: gif::EncodingError| Error::Invalid(format!("GIF 编码失败：{err}"));
    vna_formats::session::atomic_write(path, |file| {
        let mut encoder =
            gif::Encoder::new(file, WIDTH, HEIGHT, &PALETTE).map_err(encoding_error)?;
        encoder
            .set_repeat(gif::Repeat::Infinite)
            .map_err(encoding_error)?;
        for (index, points) in projected.into_iter().enumerate() {
            check_cancel(cancel)?;
            let points = points.into_iter().map(to_pixel).collect::<Vec<_>>();
            let buffer = paint_frame(&points, lines);
            encoder
                .write_frame(&gif::Frame {
                    width: WIDTH,
                    height: HEIGHT,
                    delay: DELAY_CS,
                    buffer: Cow::Owned(buffer),
                    ..Default::default()
                })
                .map_err(encoding_error)?;
            progress(index + 1);
        }
        encoder.into_inner()?;
        check_cancel(cancel)
    })
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid("GIF 导出已取消".into()));
    }
    Ok(())
}

fn paint_frame(points: &[[i32; 2]], lines: &[[usize; 2]]) -> Vec<u8> {
    let mut frame = vec![0; usize::from(WIDTH) * usize::from(HEIGHT)];
    let mut put = |x: i32, y: i32, color| {
        if (0..i32::from(WIDTH)).contains(&x) && (0..i32::from(HEIGHT)).contains(&y) {
            frame[y as usize * usize::from(WIDTH) + x as usize] = color;
        }
    };
    for &[left, right] in lines {
        let [left, right] = [left.min(right), left.max(right)];
        let [mut x, mut y] = points[left];
        let [end_x, end_y] = points[right];
        let dx = (end_x - x).abs();
        let dy = -(end_y - y).abs();
        let (step_x, step_y) = ((end_x - x).signum(), (end_y - y).signum());
        let mut error = dx + dy;
        loop {
            put(x, y, 3);
            if [x, y] == [end_x, end_y] {
                break;
            }
            let twice_error = 2 * error;
            if twice_error >= dy {
                error += dy;
                x += step_x;
            }
            if twice_error <= dx {
                error += dx;
                y += step_y;
            }
        }
    }
    for &[x, y] in points {
        for row in -5..=5 {
            for column in -5..=5 {
                if row * row + column * column <= 25 {
                    put(x + column, y + row, 4);
                }
            }
        }
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_complex::Complex64;
    use vna_core::modal::shape::{Camera, Point, Shape};

    fn reference_scene(lines: Vec<[usize; 2]>, azimuth: f64, elevation: f64) -> ModalShapeScene {
        let rows = [
            ([-1.3, 0., 0.2], [(0.25, 0.1), (0.3, -0.2), (0., -0.4)]),
            ([0.11, 1.52, -0.14], [(0., 0.42), (-0.37, 0.), (0.6, 0.2)]),
            ([1.2, -0.33, 0.81], [(0., -0.21), (0.1, 0.3), (-0.23, 0.)]),
        ];
        let points = rows
            .into_iter()
            .enumerate()
            .map(|(i, (coordinates, displacement))| Point {
                label: format!("P{i}"),
                coordinates,
                displacement: displacement.map(|(re, im)| Complex64::new(re, im)),
            })
            .collect();
        let shape = Shape {
            points,
            lines,
            frequency_hz: 10.,
            preview_only: true,
        };
        let amplitude = 0.34 * shape.maximum_displacement() / shape.center_radius().1;
        let camera = Camera {
            azimuth,
            elevation,
            center: [1., 2., 3.],
            zoom: 2.,
            fov: 22.,
            ..Camera::fit(&shape)
        };
        ModalShapeScene {
            shape,
            camera,
            amplitude,
            original: true,
            labels: true,
        }
    }

    #[test]
    fn modal_gif_matches_python_frame_order_layout_and_delay() {
        // Position-weighted red pixel sums from Python's decoded GIF at the same gain.
        let cases: [(_, _, _, &[u64]); 2] = [
            (
                vec![[2, 0]],
                35.,
                24.,
                &[
                    15_290_058_480,
                    15_066_329_517,
                    15_009_079_893,
                    15_204_860_703,
                    15_547_050_370,
                    15_772_439_593,
                    15_774_630_372,
                    15_593_110_137,
                ],
            ),
            (
                vec![],
                -62.,
                40.,
                &[
                    19_619_489_072,
                    19_416_282_487,
                    19_436_977_011,
                    19_686_559_114,
                    20_081_724_332,
                    20_620_957_412,
                    21_031_270_347,
                    21_301_006_931,
                    21_332_416_208,
                    21_017_185_870,
                    20_514_919_920,
                    20_029_057_883,
                ],
            ),
        ];
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vibration.gif");
        for (lines, azimuth, elevation, expected) in cases {
            let scene = reference_scene(lines, azimuth, elevation);
            let mut progress = Vec::new();
            write(
                &path,
                &scene,
                expected.len(),
                &AtomicBool::new(false),
                |frame| progress.push(frame),
            )
            .unwrap();
            assert_eq!(progress, (1..=expected.len()).collect::<Vec<_>>());
            let mut image = gif::DecodeOptions::new()
                .read_info(std::fs::File::open(&path).unwrap())
                .unwrap();
            assert_eq!([image.width(), image.height()], [900, 650]);
            assert_eq!(image.global_palette(), Some(&PALETTE[..]));
            let mut actual = Vec::new();
            while let Some(frame) = image.read_next_frame().unwrap() {
                assert_eq!(frame.delay, 8);
                let checksum = frame
                    .buffer
                    .iter()
                    .enumerate()
                    .filter(|(_, pixel)| **pixel != 0)
                    .map(|(i, pixel)| (i as u64 + 1) * u64::from(PALETTE[usize::from(*pixel) * 3]))
                    .sum::<u64>();
                actual.push(checksum);
            }
            assert_eq!(image.repeat(), gif::Repeat::Infinite);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn modal_gif_cancellation_keeps_the_previous_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vibration.gif");
        std::fs::write(&path, b"previous file").unwrap();
        let cancel = AtomicBool::new(false);
        let scene = reference_scene(vec![], 35., 24.);
        let result = write(&path, &scene, 8, &cancel, |_| {
            cancel.store(true, Ordering::Relaxed);
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"previous file");
    }
}
