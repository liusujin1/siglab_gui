pub(super) struct Colors {
    pub line: [u8; 3],
    pub text: [u8; 3],
    pub fill: [u8; 4],
    pub border: [u8; 3],
}

impl Colors {
    pub fn cursor(background: [u8; 3]) -> Self {
        let [r, g, b] = background.map(f64::from);
        if (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255. > 0.55 {
            Self {
                line: [15, 76, 129],
                text: [7, 24, 39],
                fill: [255, 226, 89, 235],
                border: [7, 24, 39],
            }
        } else {
            Self {
                line: [255, 241, 118],
                text: [17, 17, 17],
                fill: [255, 245, 157, 230],
                border: [246, 241, 223],
            }
        }
    }

    pub const ANNOTATION: Self = Self {
        line: [17, 17, 17],
        text: [17, 17, 17],
        fill: [255, 245, 157, 230],
        border: [17, 17, 17],
    };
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
