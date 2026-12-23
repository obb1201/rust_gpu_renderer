//! Real light units and the BRDF, on the CPU, with no wgpu types.
//!
//! Lights use real units, as in UE5 and Filament: the sun's illuminance is in lux,
//! other light is radiance in nits (cd/m²), and the camera has an absolute exposure
//! in EV100. Real values span a huge range (a sunlit white wall is about 30,000
//! nits) and overflow a 16-bit float (at most 65,504) once added up, so the
//! renderer multiplies every light by `exposure(ev100)` before it uploads it
//! ("pre-exposure", Filament "Pre-exposed lights"). The HDR target then holds values
//! near 1, and the tone mapping pass applies only `--exposure`, the compensation.
//!
//! The BRDF functions at the bottom copy the ones in `shader.wgsl`, so tests can
//! check the maths against hand-computed values and a furnace integral. Keep the
//! two in step.

use crate::math::Vec3;

/// The default absolute exposure: the "sunny 16" value for a sunlit scene.
pub const DEFAULT_EV100: f32 = 15.0;

/// The radiance in nits of the flat sky that stands in when the default sky photo
/// is missing. A rough clear-sky value, an estimate.
pub const AMBIENT_NITS: f32 = 5000.0;

/// The multiplier that turns light in real units into the values the HDR target
/// holds, for a camera at `ev100` (Filament, "Physically based camera"): the
/// largest luminance the camera records without clipping is `1.2 * 2^ev100` nits,
/// and that maps to 1.
pub fn exposure(ev100: f32) -> f32 {
    1.0 / (1.2 * ev100.exp2())
}

/// The sun: a directional light infinitely far away.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sun {
    /// From the surface toward the sun, in world space, length 1.
    pub direction: Vec3,
    /// Linear red, green and blue: white (1, 1, 1) for `--sun`, the photo's sun
    /// colour with luminance 1 for a sun cut out of the sky (each channel near 1).
    pub color: [f32; 3],
    /// The illuminance on a surface facing the sun, in lux.
    pub illuminance: f32,
}

impl Sun {
    /// The default sun's compass direction, in degrees, in the camera's yaw
    /// convention. 0 looks along -z, 90 along +x. At the golden pose
    /// (`--camera 1,-0.35,0,-90,5`), which looks along -x down Sponza's atrium, this
    /// sun stands above the far end, 10 degrees to the right. A ray cast against
    /// Sponza showed that only a sun along the atrium's long axis reaches its floor
    /// through the roof opening; 10 degrees off the axis keeps most of that floor
    /// patch and also lights the left arcade. The sky photo is turned so its sun
    /// stands here too, unless `--env-rotate` says otherwise.
    pub const DEFAULT_AZIMUTH: f32 = 280.0;
    /// The default sun's height above the horizon, in degrees: the sun in the
    /// default sky photo (Poly Haven's `kloofendal_48d_partly_cloudy`, measured
    /// at 47.9). Used when that photo is missing.
    pub const DEFAULT_ELEVATION: f32 = 48.0;
    /// The default illuminance: a clear-day sun.
    pub const DEFAULT_LUX: f32 = 100_000.0;

    /// A white sun at `azimuth` and `elevation` degrees, with `lux` illuminance.
    /// The azimuth follows the camera's yaw, so a camera with yaw `azimuth` and
    /// pitch `elevation` looks straight at the sun.
    pub fn new(azimuth: f32, elevation: f32, lux: f32) -> Sun {
        Sun {
            direction: direction(azimuth, elevation),
            color: [1.0; 3],
            illuminance: lux,
        }
    }

    /// The colour times the illuminance times `exposure`: what the shader gets.
    pub fn pre_exposed(&self, exposure: f32) -> [f32; 3] {
        self.color.map(|c| c * self.illuminance * exposure)
    }
}

/// The direction (length 1) at `azimuth` and `elevation` degrees, in the camera's
/// yaw and pitch convention: azimuth 0 is along -z, 90 along +x, and elevation 90
/// straight up.
pub fn direction(azimuth: f32, elevation: f32) -> Vec3 {
    let (sin_az, cos_az) = azimuth.to_radians().sin_cos();
    let (sin_el, cos_el) = elevation.to_radians().sin_cos();
    Vec3::new(cos_el * sin_az, sin_el, -cos_el * cos_az)
}

/// The azimuth (0 to 360) and elevation of a direction of length 1, in degrees:
/// the inverse of `direction`.
pub fn azimuth_elevation(d: Vec3) -> (f32, f32) {
    let azimuth = d.x.atan2(-d.z).to_degrees().rem_euclid(360.0);
    let elevation = d.y.clamp(-1.0, 1.0).asin().to_degrees();
    (azimuth, elevation)
}

impl Default for Sun {
    fn default() -> Sun {
        Sun::new(
            Sun::DEFAULT_AZIMUTH,
            Sun::DEFAULT_ELEVATION,
            Sun::DEFAULT_LUX,
        )
    }
}

// --- A copy of the BRDF in shader.wgsl (glTF 2.0 Appendix B).

// The path tracer (`trace.rs`) shades with these functions, so it reflects light
// exactly as the shader does.

/// The smallest GGX alpha. glTF's Appendix B says never to use 0, where `D`
/// becomes a spike of infinite height.
pub const MIN_ALPHA: f32 = 0.002;

/// GGX alpha from perceptual roughness: `roughness²`, kept above `MIN_ALPHA`.
pub fn alpha(roughness: f32) -> f32 {
    (roughness * roughness).max(MIN_ALPHA)
}

/// The GGX normal distribution `D` (Appendix B.3.2).
pub fn d_ggx(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let f = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    a2 / (std::f32::consts::PI * f * f)
}

/// The height-correlated Smith visibility `V` (Appendix B.3.2), which already
/// holds the `1 / (4 N·L N·V)` of the microfacet BRDF.
pub fn v_smith(n_dot_v: f32, n_dot_l: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let gv = n_dot_l * (n_dot_v * n_dot_v * (1.0 - a2) + a2).sqrt();
    let gl = n_dot_v * (n_dot_l * n_dot_l * (1.0 - a2) + a2).sqrt();
    0.5 / (gv + gl)
}

/// `(1 - x)^5`, the weight in Schlick's Fresnel (Appendix B.3.4), kept at 0 above 1.
pub fn schlick_weight(x: f32) -> f32 {
    let m = (1.0 - x).max(0.0);
    let m2 = m * m;
    m2 * m2 * m
}

/// Schlick's Fresnel (Appendix B.3.4).
#[cfg(test)]
fn fresnel(f0: f32, v_dot_h: f32) -> f32 {
    f0 + (1.0 - f0) * (1.0 - v_dot_h).powi(5)
}

/// Point `i` of `n` of the Hammersley set: evenly spread points in the unit square.
pub fn hammersley(i: u32, n: u32) -> (f32, f32) {
    (i as f32 / n as f32, i.reverse_bits() as f32 / 2f32.powi(32))
}

/// DFG1 and DFG2 as `dfg_table` in environment.wgsl computes them, with `samples`
/// GGX samples: the share of uniform light the specular lobe reflects is
/// `mix(DFG1, DFG2, f0)`.
pub fn dfg(n_dot_v: f32, roughness: f32, samples: u32) -> (f32, f32) {
    let a = alpha(roughness);
    let v = Vec3::new((1.0 - n_dot_v * n_dot_v).sqrt(), 0.0, n_dot_v);
    let (mut dfg1, mut dfg2) = (0.0, 0.0);
    for i in 0..samples {
        let (u1, u2) = hammersley(i, samples);
        let phi = 2.0 * std::f32::consts::PI * u1;
        let cos_t = ((1.0 - u2) / (1.0 + (a * a - 1.0) * u2)).sqrt();
        let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
        let h = Vec3::new(sin_t * phi.cos(), sin_t * phi.sin(), cos_t);
        let v_dot_h = v.dot(h);
        let l = h * (2.0 * v_dot_h) - v;
        if l.z > 0.0 && v_dot_h > 0.0 {
            let g = v_smith(n_dot_v, l.z, a) * 4.0 * l.z * v_dot_h / h.z;
            dfg1 += g * (1.0 - v_dot_h).powi(5);
            dfg2 += g;
        }
    }
    (dfg1 / samples as f32, dfg2 / samples as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    fn close(a: f32, b: f32, tolerance: f32) -> bool {
        (a - b).abs() <= tolerance
    }

    // The expected values were worked out separately, in PowerShell, from the
    // formulas in glTF 2.0 Appendix B.
    #[test]
    fn d_v_and_fresnel_match_hand_computed_values() {
        for (got, want) in [
            (d_ggx(1.0, 0.5), 1.273_239_5),
            (d_ggx(0.8, 0.3), 0.164_275_07),
            (d_ggx(0.5, 0.7), 0.204_887_44),
            (v_smith(1.0, 1.0, 0.3), 0.25),
            (v_smith(0.5, 0.7, 0.4), 0.622_034),
            (v_smith(0.2, 0.9, 0.8), 0.542_832_9),
            (fresnel(0.04, 1.0), 0.04),
            (fresnel(0.04, 0.5), 0.07),
            (fresnel(0.04, 0.1), 0.606_870_4),
        ] {
            assert!(close(got, want, 1e-5), "got {got}, want {want}");
        }
    }

    #[test]
    fn alpha_is_roughness_squared_but_never_below_the_minimum() {
        assert_eq!(alpha(0.5), 0.25);
        assert_eq!(alpha(1.0), 1.0);
        assert_eq!(alpha(0.0), MIN_ALPHA);
    }

    /// The share of uniform white light (radiance 1) that a surface with base colour
    /// 1 reflects toward a viewer at `n_dot_v`, by Monte Carlo with `samples` light
    /// directions. The specular lobe samples GGX half vectors, the diffuse layer
    /// samples cosine-weighted directions, the same as the prototype's brute force.
    fn directional_albedo(n_dot_v: f32, roughness: f32, metal: bool, samples: u32) -> f32 {
        let a = alpha(roughness);
        // The normal is +z, and the viewer is in the x-z plane.
        let n = Vec3::new(0.0, 0.0, 1.0);
        let v = Vec3::new((1.0 - n_dot_v * n_dot_v).sqrt(), 0.0, n_dot_v);
        let mut sum = 0.0;
        for i in 0..samples {
            let (u1, u2) = hammersley(i, samples);
            let phi = 2.0 * PI * u1;
            let cos_t = ((1.0 - u2) / (1.0 + (a * a - 1.0) * u2)).sqrt();
            let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
            let h = Vec3::new(sin_t * phi.cos(), sin_t * phi.sin(), cos_t);
            let v_dot_h = v.dot(h);
            let l = h * (2.0 * v_dot_h) - v;
            let n_dot_l = n.dot(l);
            if n_dot_l > 0.0 && v_dot_h > 0.0 {
                // BRDF * cos / pdf, with pdf = D * N·H / (4 V·H).
                let weight = v_smith(n_dot_v, n_dot_l, a) * 4.0 * n_dot_l * v_dot_h / h.z;
                // A metal with base colour 1 has f0 = 1, so its Fresnel is 1.
                let f = if metal { 1.0 } else { fresnel(0.04, v_dot_h) };
                sum += f * weight;
            }
            if !metal {
                // Lambert * cos / pdf is the base colour, 1. glTF weights the
                // diffuse layer by 1 - F at this light direction's half vector.
                let (w1, w2) = ((u1 + 0.5453).fract(), (u2 + 0.2731).fract());
                let phi = 2.0 * PI * w1;
                let r = w2.sqrt();
                let l = Vec3::new(r * phi.cos(), r * phi.sin(), (1.0 - w2).max(0.0).sqrt());
                let h = (v + l).normalize();
                sum += 1.0 - fresnel(0.04, v.dot(h).max(0.0));
            }
        }
        sum / samples as f32
    }

    /// The mean over a sphere seen from far away, as in the prototype's furnace: the
    /// disc is sampled evenly out to 95% of its area, so `N·V = sqrt(1 - r²)` with
    /// `r²` even on 0..0.95.
    fn furnace_sphere_mean(roughness: f32, metal: bool) -> f32 {
        const RINGS: u32 = 64;
        let mut sum = 0.0;
        for k in 0..RINGS {
            let r2 = 0.95 * (k as f32 + 0.5) / RINGS as f32;
            sum += directional_albedo((1.0 - r2).sqrt(), roughness, metal, 1024);
        }
        sum / RINGS as f32
    }

    // The prototype's brute force of this BRDF gave a white dielectric 1.022 at
    // roughness 0 (glTF's Fresnel mix gains energy) and a white metal 0.394 at
    // roughness 1 (single scattering loses it).
    #[test]
    fn white_furnace_matches_the_prototype() {
        let dielectric = furnace_sphere_mean(0.0, false);
        let metal = furnace_sphere_mean(1.0, true);
        assert!(close(dielectric, 1.022, 0.005), "dielectric {dielectric}");
        assert!(close(metal, 0.394, 0.01), "metal {metal}");
    }

    /// The sky term of `shade` in shader.wgsl under a uniform sky of 1, for base
    /// colour 1: the split sum with energy compensation. `weighted` false leaves out
    /// the `1 - specular albedo` weighting of the diffuse layer.
    fn split_sum_furnace(n_dot_v: f32, roughness: f32, metal: bool, weighted: bool) -> f32 {
        let (dfg1, dfg2) = dfg(n_dot_v, roughness, 1024);
        let f0 = if metal { 1.0 } else { 0.04 };
        let energy = 1.0 + f0 * (1.0 / dfg2 - 1.0);
        let spec = dfg1 + f0 * (dfg2 - dfg1);
        let diffuse = match (metal, weighted) {
            (true, _) => 0.0,
            (false, true) => 1.0 - (dfg1 + 0.04 * (dfg2 - dfg1)),
            (false, false) => 1.0,
        };
        diffuse + spec * energy
    }

    /// The mean of `f(N·V)` over a sphere seen from far away, as `furnace_sphere_mean`.
    fn sphere_mean(f: impl Fn(f32) -> f32) -> f32 {
        const RINGS: u32 = 64;
        let total: f32 = (0..RINGS)
            .map(|k| f((1.0 - 0.95 * (k as f32 + 0.5) / RINGS as f32).sqrt()))
            .sum();
        total / RINGS as f32
    }

    // The plan's furnace limits: every dielectric within 1% of the sky, every metal
    // within 3%. Energy compensation brings the rough metal from 0.394 to 1, and
    // without the `1 - specular albedo` weighting the smooth dielectric gains 4%.
    #[test]
    fn split_sum_furnace_is_white_and_fails_without_the_weighting() {
        for roughness in [0.0, 0.2, 0.4, 0.6, 0.8, 1.0] {
            let metal = sphere_mean(|nv| split_sum_furnace(nv, roughness, true, true));
            let dielectric = sphere_mean(|nv| split_sum_furnace(nv, roughness, false, true));
            assert!(close(metal, 1.0, 1e-4), "metal {roughness}: {metal}");
            assert!(
                close(dielectric, 1.0, 0.01),
                "dielectric {roughness}: {dielectric}"
            );
        }
        let naive = sphere_mean(|nv| split_sum_furnace(nv, 0.0, false, false));
        assert!(naive > 1.03, "unweighted dielectric {naive}");
    }

    #[test]
    fn ev100_15_gives_the_sunny_16_exposure() {
        let e = exposure(15.0);
        assert!(close(e, 2.543e-5, 0.0005e-5), "{e}");
    }

    #[test]
    fn a_white_lambert_surface_facing_the_default_sun_is_near_1_after_pre_exposure() {
        let sun = Sun::default();
        // Lambert: base colour / π times the illuminance times N·L (1, facing it).
        let value = sun.pre_exposed(exposure(DEFAULT_EV100))[0] / PI;
        assert!(close(value, 0.8095, 1e-4), "{value}");
    }

    #[test]
    fn one_ev100_step_down_doubles_the_pre_exposed_light() {
        let sun = Sun::default();
        let at_15 = sun.pre_exposed(exposure(15.0))[0];
        let at_14 = sun.pre_exposed(exposure(14.0))[0];
        assert!(close(at_14 / at_15, 2.0, 1e-6));
    }

    #[test]
    fn sun_direction_follows_the_camera_yaw_and_pitch() {
        // Azimuth 0 is along -z, 90 along +x, and elevation 90 straight up.
        let ahead = Sun::new(0.0, 0.0, 1.0).direction;
        let right = Sun::new(90.0, 0.0, 1.0).direction;
        let up = Sun::new(30.0, 90.0, 1.0).direction;
        assert!((ahead - Vec3::new(0.0, 0.0, -1.0)).length() < 1e-6);
        assert!((right - Vec3::new(1.0, 0.0, 0.0)).length() < 1e-6);
        assert!((up - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-6);
        let sun = Sun::default();
        assert!(close(sun.direction.length(), 1.0, 1e-6));
        assert!(close(sun.direction.y, 48f32.to_radians().sin(), 1e-6));
    }
}
