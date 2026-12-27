//! Exposure and tone mapping settings: how bright to make the image and which tone
//! curve to use.
//!
//! The scene is drawn into a 16-bit float ("HDR", high dynamic range) texture, where
//! a colour channel can be any brightness, for example 0.01 in a dark corner and 20 in
//! direct sun. A screen can only show 0 to 1. A tone curve squeezes the first range into
//! the second. The GPU side of this lives in `renderer.rs` and `tonemap.wgsl`. This file
//! has no wgpu types, so later raw Vulkan and DX12 backends can reuse it.

/// The curve that turns an HDR colour into one the screen can show.
/// `tonemap.wgsl` picks the curve by the number from `as_u32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneCurve {
    /// Cut everything above 1 off (clamp). Bright areas turn flat white.
    None,
    /// `c / (1 + c)`: simple, never reaches white, and makes everything a bit darker.
    Reinhard,
    /// A curve fitted to the film-like ACES look: more contrast, highlights roll off
    /// to white, bright colours lose some saturation.
    AcesFitted,
    /// AgX: a softer curve that turns very bright colours towards white smoothly,
    /// instead of shifting their hue.
    AgX,
}

impl ToneCurve {
    /// The next curve, in the order the T key cycles them: none, Reinhard, ACES,
    /// AgX, then none again.
    pub fn next(self) -> ToneCurve {
        match self {
            ToneCurve::None => ToneCurve::Reinhard,
            ToneCurve::Reinhard => ToneCurve::AcesFitted,
            ToneCurve::AcesFitted => ToneCurve::AgX,
            ToneCurve::AgX => ToneCurve::None,
        }
    }

    /// The name `--tonemap` takes and the window title shows.
    pub fn name(self) -> &'static str {
        match self {
            ToneCurve::None => "none",
            ToneCurve::Reinhard => "reinhard",
            ToneCurve::AcesFitted => "aces",
            ToneCurve::AgX => "agx",
        }
    }

    /// Reads a name as `name` writes it. `None` (Rust's `Option::None`, not the curve)
    /// for anything else.
    pub fn parse(text: &str) -> Option<ToneCurve> {
        match text {
            "none" => Some(ToneCurve::None),
            "reinhard" => Some(ToneCurve::Reinhard),
            "aces" => Some(ToneCurve::AcesFitted),
            "agx" => Some(ToneCurve::AgX),
            _ => None,
        }
    }

    /// The number the shader's `switch` uses for this curve. Must match `tonemap.wgsl`.
    pub fn as_u32(self) -> u32 {
        match self {
            ToneCurve::None => 0,
            ToneCurve::Reinhard => 1,
            ToneCurve::AcesFitted => 2,
            ToneCurve::AgX => 3,
        }
    }

    /// The curve on the CPU, a copy of `tonemap.wgsl` (keep the two in step): linear
    /// HDR colour in, linear colour from 0 to 1 out. `--reference` tone maps with it,
    /// and `imgcheck tonemap` includes this file.
    #[allow(clippy::excessive_precision)]
    pub fn apply(self, c: [f32; 3]) -> [f32; 3] {
        match self {
            ToneCurve::None => c.map(|x| x.clamp(0.0, 1.0)),
            ToneCurve::Reinhard => c.map(|x| x / (1.0 + x)),
            ToneCurve::AcesFitted => {
                let v = mat3_mul(ACES_INPUT, c).map(|x| {
                    let a = x * (x + 0.0245786) - 0.000090537;
                    let b = x * (0.983729 * x + 0.4329510) + 0.238081;
                    a / b
                });
                mat3_mul(ACES_OUTPUT, v).map(|x| x.clamp(0.0, 1.0))
            }
            ToneCurve::AgX => {
                let v = mat3_mul(AGX_INSET, c).map(|x| {
                    let x = (x.max(1e-10).log2().clamp(AGX_MIN_EV, AGX_MAX_EV) - AGX_MIN_EV)
                        / (AGX_MAX_EV - AGX_MIN_EV);
                    let x2 = x * x;
                    let x4 = x2 * x2;
                    15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x
                        + 0.4298 * x2
                        + 0.1191 * x
                        - 0.00232
                });
                mat3_mul(AGX_OUTSET, v).map(|x| x.max(0.0).powf(2.2))
            }
        }
    }
}

// The matrices of tonemap.wgsl, column by column as WGSL's `mat3x3` takes them,
// with all the digits the shader has.
#[allow(clippy::excessive_precision)]
const ACES_INPUT: [[f32; 3]; 3] = [
    [0.59719, 0.07600, 0.02840],
    [0.35458, 0.90834, 0.13383],
    [0.04823, 0.01566, 0.83777],
];
#[allow(clippy::excessive_precision)]
const ACES_OUTPUT: [[f32; 3]; 3] = [
    [1.60475, -0.10208, -0.00327],
    [-0.53108, 1.10813, -0.07276],
    [-0.07367, -0.00605, 1.07602],
];
#[allow(clippy::excessive_precision)]
const AGX_INSET: [[f32; 3]; 3] = [
    [0.842479062253094, 0.0423282422610123, 0.0423756549057051],
    [0.0784335999999992, 0.878468636469772, 0.0784336],
    [0.0792237451477643, 0.0791661274605434, 0.879142973793104],
];
#[allow(clippy::excessive_precision)]
const AGX_OUTSET: [[f32; 3]; 3] = [
    [1.19687900512017, -0.0528968517574562, -0.0529716355144438],
    [-0.0980208811401368, 1.15190312990417, -0.0980434501171241],
    [-0.0990297440797205, -0.0989611768448433, 1.15107367264116],
];
const AGX_MIN_EV: f32 = -12.47393;
const AGX_MAX_EV: f32 = 4.026069;

/// `m * v` for a matrix stored as columns, as WGSL multiplies.
fn mat3_mul(m: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|row| m[0][row] * v[0] + m[1][row] * v[1] + m[2][row] * v[2])
}

/// A linear value from 0 to 1 as an 8-bit sRGB code, as an `Rgba8UnormSrgb`
/// texture stores it.
pub fn srgb_encode(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round() as u8
}

/// How the camera's absolute exposure (EV100) is set. Lights are multiplied by
/// `brdf::exposure(ev100)` before they are uploaded, so it acts in the main pass.
/// Each -1 doubles the light, as on a real camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ev100 {
    /// Metered from the frame (`exposure.rs`, `--exposure-mode auto`).
    Auto,
    /// Fixed (`--ev100`, or `--exposure-mode manual` for the default).
    Manual(f32),
}

impl Ev100 {
    /// The manual value, or the default EV100: where auto exposure starts metering
    /// from, and what `--reference`, which has no auto exposure, uses.
    pub fn fixed_or_default(self) -> f32 {
        match self {
            Ev100::Auto => crate::brdf::DEFAULT_EV100,
            Ev100::Manual(ev100) => ev100,
        }
    }
}

/// How bright the image is and which curve maps it to the screen. `Copy` because it
/// is three small values: passing it around copies it, with no borrowing to think
/// about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub curve: ToneCurve,
    /// The camera's absolute exposure: metered or fixed.
    pub ev100: Ev100,
    /// Exposure compensation in "stops" on top of `ev100`, applied by the tone
    /// mapping pass. Each +1 doubles the light before the curve, each -1 halves it.
    /// 0 leaves it as it is.
    pub exposure_ev: f32,
}

impl Tone {
    /// What the tone mapping pass makes of a pre-exposed HDR colour: the
    /// compensation, then the curve. Linear, from 0 to 1.
    pub fn map(&self, c: [f32; 3]) -> [f32; 3] {
        let k = self.exposure_ev.exp2();
        self.curve.apply(c.map(|x| x * k))
    }
}

impl Default for Tone {
    /// AgX, picked by eye from the four curves, auto exposure and no compensation.
    fn default() -> Tone {
        Tone {
            curve: ToneCurve::AgX,
            ev100: Ev100::Auto,
            exposure_ev: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [ToneCurve; 4] = [
        ToneCurve::None,
        ToneCurve::Reinhard,
        ToneCurve::AcesFitted,
        ToneCurve::AgX,
    ];

    #[test]
    fn next_cycles_through_every_curve_in_order() {
        assert_eq!(ToneCurve::None.next(), ToneCurve::Reinhard);
        assert_eq!(ToneCurve::Reinhard.next(), ToneCurve::AcesFitted);
        assert_eq!(ToneCurve::AcesFitted.next(), ToneCurve::AgX);
        assert_eq!(ToneCurve::AgX.next(), ToneCurve::None);
    }

    #[test]
    fn every_name_parses_back_to_its_curve() {
        for curve in ALL {
            assert_eq!(ToneCurve::parse(curve.name()), Some(curve));
        }
        assert_eq!(ToneCurve::parse("aces"), Some(ToneCurve::AcesFitted));
    }

    #[test]
    fn unknown_names_do_not_parse() {
        for text in ["", "ACES", "Reinhard", "filmic", "aces-fitted", " agx"] {
            assert_eq!(ToneCurve::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn shader_numbers_are_0_to_3_in_cycle_order() {
        let numbers: Vec<u32> = ALL.iter().map(|c| c.as_u32()).collect();
        assert_eq!(numbers, [0, 1, 2, 3]);
    }

    #[test]
    fn default_tone_is_agx_with_auto_exposure_and_no_compensation() {
        let tone = Tone::default();
        assert_eq!(tone.curve, ToneCurve::AgX);
        assert_eq!(tone.ev100, Ev100::Auto);
        assert_eq!(tone.ev100.fixed_or_default(), 15.0);
        assert_eq!(Ev100::Manual(12.5).fixed_or_default(), 12.5);
        assert_eq!(tone.exposure_ev, 0.0);
    }

    #[test]
    fn cpu_curves_give_the_known_values() {
        assert_eq!(ToneCurve::None.apply([-1.0, 0.25, 3.0]), [0.0, 0.25, 1.0]);
        assert_eq!(ToneCurve::Reinhard.apply([1.0, 0.0, 3.0]), [0.5, 0.0, 0.75]);
        // ACES and AgX map black near black, grey to mid grey and very bright to
        // (nearly) white, and every result stays in 0..1.
        for curve in [ToneCurve::AcesFitted, ToneCurve::AgX] {
            let black = curve.apply([0.0; 3]);
            let grey = curve.apply([0.18; 3]);
            let bright = curve.apply([1000.0; 3]);
            assert!(
                black.iter().all(|&x| (0.0..0.01).contains(&x)),
                "{curve:?} {black:?}"
            );
            assert!(
                grey.iter().all(|&x| (0.1..0.3).contains(&x)),
                "{curve:?} {grey:?}"
            );
            assert!(
                bright.iter().all(|&x| (0.9..=1.0).contains(&x)),
                "{curve:?} {bright:?}"
            );
        }
    }

    #[test]
    fn exposure_doubles_the_light_before_the_curve() {
        let tone = Tone {
            curve: ToneCurve::None,
            exposure_ev: 1.0,
            ..Tone::default()
        };
        assert_eq!(tone.map([0.25, 0.5, 0.75]), [0.5, 1.0, 1.0]);
    }

    #[test]
    fn srgb_encode_matches_the_srgb_curve() {
        assert_eq!(srgb_encode(0.0), 0);
        assert_eq!(srgb_encode(1.0), 255);
        assert_eq!(srgb_encode(2.0), 255);
        // Linear 0.5 is sRGB 0.7354, code 187.5 rounded.
        assert_eq!(srgb_encode(0.5), 188);
        assert_eq!(srgb_encode(0.002), 7);
    }

    #[test]
    fn t_key_visits_every_curve_from_the_default() {
        let mut curve = Tone::default().curve;
        let mut seen = Vec::new();
        for _ in 0..ALL.len() {
            curve = curve.next();
            seen.push(curve);
        }
        assert_eq!(
            seen,
            [
                ToneCurve::None,
                ToneCurve::Reinhard,
                ToneCurve::AcesFitted,
                ToneCurve::AgX
            ]
        );
    }
}
