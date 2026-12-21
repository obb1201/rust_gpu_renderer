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
}

/// How bright the image is and which curve maps it to the screen. `Copy` because it
/// is three small values: passing it around copies it, with no borrowing to think
/// about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub curve: ToneCurve,
    /// The camera's absolute exposure (EV100). Lights are multiplied by
    /// `brdf::exposure(ev100)` before they are uploaded, so it acts in the main pass.
    /// Each -1 doubles the light, as on a real camera.
    pub ev100: f32,
    /// Exposure compensation in "stops" on top of `ev100`, applied by the tone
    /// mapping pass. Each +1 doubles the light before the curve, each -1 halves it.
    /// 0 leaves it as it is.
    pub exposure_ev: f32,
}

impl Default for Tone {
    /// AgX, picked by eye from the four curves, the "sunny 16" exposure and no
    /// compensation.
    fn default() -> Tone {
        Tone {
            curve: ToneCurve::AgX,
            ev100: crate::brdf::DEFAULT_EV100,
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
    fn default_tone_is_agx_with_no_exposure_change() {
        let tone = Tone::default();
        assert_eq!(tone.curve, ToneCurve::AgX);
        assert_eq!(tone.ev100, 15.0);
        assert_eq!(tone.exposure_ev, 0.0);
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
