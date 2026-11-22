pub(super) const WIDTH: f32 = 1.;
pub(super) const DASH: f32 = 12.;
pub(super) const GAP: f32 = 8.;

pub(super) fn rgb(rgb: [u8; 3], dark: bool) -> [u8; 3] {
    let [red, green, blue] = rgb.map(f64::from);
    let high = red.max(green).max(blue);
    let delta = high - red.min(green).min(blue);
    let hue = if delta == 0. {
        0.
    } else if high == red {
        ((green - blue) / delta).rem_euclid(6.)
    } else if high == green {
        (blue - red) / delta + 2.
    } else {
        (red - green) / delta + 4.
    };
    // QColor stores HSL hue in hundredths of a degree.
    let hue = ((hue * 6000.).round() / 36000. + 0.45).rem_euclid(1.);
    let lightness: f64 = if dark { 0.75 } else { 0.34 };
    let amplitude = 0.65 * lightness.min(1. - lightness);
    [0., 8., 4.].map(|offset| {
        let phase = (offset + hue * 12.).rem_euclid(12.);
        let shade = (phase - 3.).min(9. - phase).clamp(-1., 1.);
        ((lightness - amplitude * shade) * 255.).round() as u8
    })
}
