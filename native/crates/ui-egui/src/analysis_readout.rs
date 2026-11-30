pub(super) struct Colors {
    pub line: [u8; 3],
    pub text: [u8; 3],
    pub muted: [u8; 3],
    pub fill: [u8; 4],
    pub border: [u8; 3],
    pub shadow_alpha: u8,
}

impl Colors {
    fn is_light(background: [u8; 3]) -> bool {
        let [r, g, b] = background.map(f64::from);
        (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255. > 0.55
    }

    pub fn cursor(background: [u8; 3]) -> Self {
        if Self::is_light(background) {
            // Light translucent frosted glass card on white/light canvas
            Self {
                line: [37, 99, 235],
                text: [30, 41, 59],
                muted: [100, 116, 139],
                fill: [255, 255, 255, 214],
                border: [203, 213, 225],
                shadow_alpha: 18,
            }
        } else {
            // Crisp translucent slate card with sky-cyan crosshair on dark canvas
            Self {
                line: [56, 189, 248],
                text: [248, 250, 252],
                muted: [148, 163, 184],
                fill: [24, 34, 49, 224],
                border: [71, 85, 105],
                shadow_alpha: 40,
            }
        }
    }

    pub fn annotation(background: [u8; 3]) -> Self {
        if Self::is_light(background) {
            Self {
                line: [37, 99, 235],
                text: [30, 41, 59],
                muted: [100, 116, 139],
                fill: [255, 255, 255, 218],
                border: [148, 163, 184],
                shadow_alpha: 18,
            }
        } else {
            Self {
                line: [56, 189, 248],
                text: [241, 245, 249],
                muted: [148, 163, 184],
                fill: [24, 34, 49, 224],
                border: [71, 85, 105],
                shadow_alpha: 40,
            }
        }
    }
}

pub(super) fn anchor(point: [f64; 2], bounds: [[f64; 2]; 2]) -> [f32; 2] {
    let [x, y] = std::array::from_fn(|axis| {
        let [lower, upper] = bounds[axis];
        (point[axis] - lower) / (upper - lower).max(1e-20) > 0.72
    });
    quadrant_anchor([!x, !y])
}

pub(super) fn quadrant_anchor([right, above]: [bool; 2]) -> [f32; 2] {
    [
        if right { -0.05 } else { 1.05 },
        if above { 1.05 } else { -0.05 },
    ]
}
