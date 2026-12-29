mod bloom;
mod brdf;
mod camera;
mod capture;
mod environment;
mod exposure;
mod gltf;
mod gtao;
mod math;
mod mips;
mod obj;
mod parallel;
mod probes;
mod renderer;
mod scene;
mod shadow;
mod taa;
mod timing;
mod tonemap;
mod trace;
mod vertex;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use brdf::Sun;
use camera::{Camera, MoveInput};
use capture::Pan;
use environment::{EnvSource, Environment};
use math::Vec3;
use probes::{ProbeMode, ProbeSetup, ProbeVolume};
use renderer::{Effects, WindowRenderer};
use scene::Scene;
use tonemap::{Ev100, Tone, ToneCurve};
use winit::application::ApplicationHandler;
use winit::event::{
    DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

const USAGE: &str = "usage: rust_gpu_renderer [--capture <out.png> [--capture-hdr <out.hdr>] [--size WxH] [--pan N,yaw,side [--downsample D] [--pan-ages]] | --bench <frames> [--size WxH] [--no-heater] | --reference <out.png> [--spp N] [--size WxH]] [--scene <file.gltf|file.obj>] [--grid N] [--camera x,y,z,yaw,pitch] [--tonemap none|reinhard|aces|agx] [--exposure-mode auto|manual] [--ev100 EV] [--exposure EV] [--sun azimuth,elevation,lux] [--env <file.hdr>|uniform:<nits>] [--env-rotate degrees] [--sun-lux lux] [--probes off|plain|ddgi] [--probe-spacing S] [--probes-debug] [--ao on|off] [--aa taa|off] [--bloom K]";

// The longest frame time the camera moves by, in seconds. While the user drags the
// window or the PC stalls, one frame can take a second or more. Without this limit,
// a held W would then jump the camera far in one step.
const MAX_FRAME_SECONDS: f32 = 0.1;

// `env!` reads a value when the program compiles. CARGO_MANIFEST_DIR is the folder
// that holds Cargo.toml, so this path works whichever folder we run from.
const MODEL_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/teapot.obj");

// The largest `--grid N`. 32 x 32 is 1024 teapots, plenty for a debug flag.
const MAX_GRID: u32 = 32;

/// Everything read from the command line.
#[derive(Debug, PartialEq)]
struct Args {
    mode: Mode,
    /// `--grid N`: draw N x N copies of the model instead of one. Works in every mode.
    grid: Option<u32>,
    /// `--camera x,y,z,yaw,pitch`: where the camera starts. Works in every mode.
    camera: Camera,
    /// `--scene <path>`: the model or scene to draw. The teapot when not given.
    scene: SceneFile,
    /// `--tonemap`, `--ev100` and `--exposure`: the tone curve, the absolute
    /// exposure and the compensation to start with. Work in every mode. In the
    /// window, the T key changes the curve.
    tone: Tone,
    /// The sky and the sun. Work in every mode.
    sky: SkyArgs,
    /// The probe volume. Works with the window, `--capture` and `--bench`.
    probes: ProbeArgs,
    /// `--ao on|off`, `--aa taa|off` and `--bloom K`. Work with the window, `--capture`
    /// and `--bench`.
    effects: Effects,
}

/// The flags of the probe volume (probes.rs).
#[derive(Debug, PartialEq)]
struct ProbeArgs {
    /// `--probes off|plain|ddgi`. Anything but `off` bakes the probes at load.
    mode: ProbeMode,
    /// `--probe-spacing <units>`: the distance between probes.
    spacing: f32,
    /// `--probes-debug`: draw the diffuse sky and bounce light only.
    debug: bool,
}

impl Default for ProbeArgs {
    fn default() -> ProbeArgs {
        ProbeArgs {
            mode: ProbeMode::Ddgi,
            spacing: probes::DEFAULT_SPACING,
            debug: false,
        }
    }
}

/// The flags that choose the sky and the sun.
#[derive(Debug, PartialEq)]
struct SkyArgs {
    /// `--env <file.hdr>` or `--env uniform:<nits>`. `None`: the default sky,
    /// `environment::DEFAULT_SKY_PATH`.
    source: Option<EnvSource>,
    /// `--env-rotate <degrees>`: turns the sky. `None`: turned so its sun stands at
    /// `Sun::DEFAULT_AZIMUTH`.
    rotate: Option<f32>,
    /// `--sun-lux <lux>`: the sun's illuminance the sky photo is calibrated to.
    sun_lux: f32,
    /// `--sun azimuth,elevation,lux`: replaces the sun found in the sky.
    sun: Option<Sun>,
}

impl Default for SkyArgs {
    fn default() -> SkyArgs {
        SkyArgs {
            source: None,
            rotate: None,
            sun_lux: Sun::DEFAULT_LUX,
            sun: None,
        }
    }
}

/// A scene file to load, sorted by its file type when the arguments are read. So a
/// wrong file type is an argument error (exit code 2), found before anything loads.
#[derive(Debug, PartialEq)]
enum SceneFile {
    Obj(PathBuf),
    Gltf(PathBuf),
}

impl SceneFile {
    fn path(&self) -> &Path {
        match self {
            SceneFile::Obj(path) | SceneFile::Gltf(path) => path,
        }
    }
}

/// What the program should do, read from the command line.
#[derive(Debug, PartialEq)]
enum Mode {
    /// Open a window and draw the model (no arguments).
    Window,
    /// Draw one frame, without a window, into a PNG file (`--capture`), into a raw
    /// HDR file before tone mapping (`--capture-hdr`), or both. At least one is set.
    Capture {
        png: Option<PathBuf>,
        hdr: Option<PathBuf>,
        width: u32,
        height: u32,
        /// `--pan`: a sequence of frames, each saved beside `png`, instead of one.
        pan: Option<Pan>,
    },
    /// Render one frame with the CPU path tracer (`--reference`), without a GPU.
    Reference {
        out: PathBuf,
        width: u32,
        height: u32,
        spp: u32,
    },
    /// Draw many frames without a window and print how long they took.
    Bench {
        frames: u32,
        width: u32,
        height: u32,
        /// Run the GPU heater after each frame (`--no-heater` turns it off).
        heater: bool,
    },
}

/// Turns the command-line arguments (without the program name) into `Args`.
///
/// All checks on the arguments happen here, so the rest of the program can trust
/// the values. Returns a short message saying what is wrong if an argument is bad.
fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut png: Option<PathBuf> = None;
    let mut hdr: Option<PathBuf> = None;
    let mut reference: Option<PathBuf> = None;
    let mut spp: Option<u32> = None;
    let mut size: Option<(u32, u32)> = None;
    let mut frames: Option<u32> = None;
    let mut no_heater = false;
    let mut grid: Option<u32> = None;
    let mut camera = Camera::default_view();
    let mut scene = SceneFile::Obj(PathBuf::from(MODEL_PATH));
    let mut tone = Tone::default();
    // `--ev100` and `--exposure-mode`, combined into `tone.ev100` after the loop.
    let mut ev100: Option<f32> = None;
    let mut exposure_mode: Option<ExposureMode> = None;
    let mut sky = SkyArgs::default();
    let mut probes = ProbeArgs::default();
    // Whether any probe flag was given, which `--reference` does not take.
    let mut probe_flags = false;
    let mut effects = Effects::default();
    // Whether `--ao`, `--aa` or `--bloom` was given, which `--reference` does not take
    // either.
    let mut effect_flags = false;
    let mut pan: Option<Pan> = None;
    let mut downsample: Option<u32> = None;
    let mut pan_ages = false;

    // `iter()` walks the list one item at a time. A flag's value is the next item,
    // so we call `next()` again to take it.
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        // A value that starts with "--" is the next flag, not a value.
        let mut value = || {
            iter.next()
                .filter(|v| !v.starts_with("--"))
                .ok_or(format!("{flag} needs a value"))
        };
        if flag == "--probes-debug" {
            probes.debug = true;
            probe_flags = true;
            continue;
        }
        if flag == "--no-heater" {
            no_heater = true;
            continue;
        }
        if flag == "--pan-ages" {
            pan_ages = true;
            continue;
        }
        match flag.as_str() {
            "--capture" => png = Some(PathBuf::from(value()?)),
            "--capture-hdr" => hdr = Some(parse_path_with(value()?, "--capture-hdr", "hdr")?),
            "--reference" => reference = Some(parse_path_with(value()?, "--reference", "png")?),
            "--spp" => spp = Some(parse_spp(value()?)?),
            "--size" => size = Some(parse_size(value()?)?),
            "--bench" => frames = Some(parse_frames(value()?)?),
            "--grid" => grid = Some(parse_grid(value()?)?),
            "--camera" => camera = parse_camera(value()?)?,
            "--scene" => scene = parse_scene(value()?)?,
            "--tonemap" => tone.curve = parse_tonemap(value()?)?,
            "--exposure" => tone.exposure_ev = parse_exposure(value()?)?,
            "--ev100" => ev100 = Some(parse_ev100(value()?)?),
            "--exposure-mode" => exposure_mode = Some(parse_exposure_mode(value()?)?),
            "--sun" => sky.sun = Some(parse_sun(value()?)?),
            "--env" => sky.source = Some(parse_env(value()?)?),
            "--env-rotate" => sky.rotate = Some(parse_env_rotate(value()?)?),
            "--sun-lux" => sky.sun_lux = parse_sun_lux(value()?)?,
            "--probes" => {
                probes.mode = parse_probes(value()?)?;
                probe_flags = true;
            }
            "--probe-spacing" => {
                probes.spacing = parse_probe_spacing(value()?)?;
                probe_flags = true;
            }
            "--ao" => {
                effects.ao = parse_on_off(value()?, "--ao")?;
                effect_flags = true;
            }
            "--aa" => {
                effects.taa = parse_aa(value()?)?;
                effect_flags = true;
            }
            "--bloom" => {
                effects.bloom = parse_bloom(value()?)?;
                effect_flags = true;
            }
            "--pan" => pan = Some(parse_pan(value()?)?),
            "--downsample" => downsample = Some(parse_downsample(value()?)?),
            _ => return Err(format!("unknown argument '{flag}'")),
        }
    }

    let (width, height) = size.unwrap_or((800, 600));
    if spp.is_some() && reference.is_none() {
        return Err("--spp only works with --reference".to_string());
    }
    if probe_flags && reference.is_some() {
        return Err(
            "--probes, --probe-spacing and --probes-debug don't work with --reference".to_string(),
        );
    }
    if effect_flags && reference.is_some() {
        return Err("--ao, --aa and --bloom don't work with --reference".to_string());
    }
    if let Some(pan) = &mut pan {
        if png.is_none() || hdr.is_some() {
            return Err("--pan needs --capture and can't be used with --capture-hdr".to_string());
        }
        pan.downsample = downsample.unwrap_or(1);
        pan.ages = pan_ages;
        if width % pan.downsample != 0 || height % pan.downsample != 0 {
            return Err(format!(
                "--size {width}x{height} doesn't divide by --downsample {}",
                pan.downsample
            ));
        }
    } else if downsample.is_some() || pan_ages {
        return Err("--downsample and --pan-ages only work with --pan".to_string());
    }
    // `--ev100` alone means a manual exposure: scripts that set an EV100 (the furnace
    // test, for example) keep getting exactly that.
    tone.ev100 = match (exposure_mode, ev100) {
        (Some(ExposureMode::Auto), Some(_)) => {
            return Err(
                "--ev100 sets a manual exposure; it can't be used with --exposure-mode auto"
                    .to_string(),
            );
        }
        (Some(ExposureMode::Auto), None) | (None, None) => Ev100::Auto,
        (Some(ExposureMode::Manual), ev100) | (None, ev100 @ Some(_)) => {
            Ev100::Manual(ev100.unwrap_or(brdf::DEFAULT_EV100))
        }
    };
    if exposure_mode == Some(ExposureMode::Auto) && reference.is_some() {
        return Err("--reference has no auto exposure; it uses --ev100 (default 15)".to_string());
    }
    if no_heater && frames.is_none() {
        return Err("--no-heater only works with --bench".to_string());
    }
    let capture = png.is_some() || hdr.is_some();
    let modes = [capture, frames.is_some(), reference.is_some()];
    if modes.iter().filter(|&&on| on).count() > 1 {
        return Err(
            "--capture (or --capture-hdr), --bench and --reference can't be used together"
                .to_string(),
        );
    }
    let mode = if capture {
        Mode::Capture {
            png,
            hdr,
            width,
            height,
            pan,
        }
    } else if let Some(frames) = frames {
        Mode::Bench {
            frames,
            width,
            height,
            heater: !no_heater,
        }
    } else if let Some(out) = reference {
        Mode::Reference {
            out,
            width,
            height,
            spp: spp.unwrap_or(DEFAULT_SPP),
        }
    } else if size.is_some() {
        return Err("--size only works with --capture, --bench or --reference".to_string());
    } else {
        Mode::Window
    };
    Ok(Args {
        mode,
        grid,
        camera,
        scene,
        tone,
        sky,
        probes,
        effects,
    })
}

/// The range `--ev100` takes: from a dim night street (about -6) to past bright
/// snow (about 20), with room on both sides. Far outside it, `2^ev100` leaves f32.
const EV100_RANGE: std::ops::RangeInclusive<f32> = -10.0..=30.0;

/// Reads an absolute exposure (EV100) like "15" or "12.5".
fn parse_ev100(text: &str) -> Result<f32, String> {
    match text.parse::<f32>() {
        Ok(ev) if EV100_RANGE.contains(&ev) => Ok(ev),
        _ => Err(format!(
            "bad --ev100 '{text}', expected a number from {} to {} like 15",
            EV100_RANGE.start(),
            EV100_RANGE.end()
        )),
    }
}

/// `--exposure-mode`: metered from the frame, or fixed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ExposureMode {
    Auto,
    Manual,
}

/// Reads `auto` or `manual`.
fn parse_exposure_mode(text: &str) -> Result<ExposureMode, String> {
    match text {
        "auto" => Ok(ExposureMode::Auto),
        "manual" => Ok(ExposureMode::Manual),
        _ => Err(format!(
            "bad --exposure-mode '{text}', expected auto or manual"
        )),
    }
}

/// Reads a sun like "280,48,100000": azimuth and elevation in degrees (azimuth as
/// `--camera`'s yaw, elevation from -90 to 90), then the illuminance in lux (0 or more).
fn parse_sun(text: &str) -> Result<Sun, String> {
    let bad = || {
        format!(
            "bad --sun '{text}', expected azimuth,elevation,lux like 280,48,100000 (elevation from -90 to 90, lux 0 or more)"
        )
    };
    let numbers: Vec<f32> = text
        .split(',')
        .map(|part| match part.trim().parse::<f32>() {
            Ok(n) if n.is_finite() => Ok(n),
            _ => Err(bad()),
        })
        .collect::<Result<_, _>>()?;
    let [azimuth, elevation, lux] = numbers[..] else {
        return Err(bad());
    };
    if elevation.abs() > 90.0 || lux < 0.0 {
        return Err(bad());
    }
    Ok(Sun::new(azimuth, elevation, lux))
}

/// Reads a sky: a path to a `.hdr` file (in any case), or `uniform:<nits>` with 0
/// or more nits.
fn parse_env(text: &str) -> Result<EnvSource, String> {
    let bad =
        || format!("bad --env '{text}', expected a .hdr file or uniform:<nits> like uniform:5000");
    if let Some(nits) = text.strip_prefix("uniform:") {
        return match nits.parse::<f32>() {
            Ok(n) if n.is_finite() && n >= 0.0 => Ok(EnvSource::Uniform(n)),
            _ => Err(bad()),
        };
    }
    let path = PathBuf::from(text);
    match path.extension().map(|e| e.to_string_lossy().to_lowercase()) {
        Some(e) if e == "hdr" => Ok(EnvSource::Hdr(path)),
        _ => Err(bad()),
    }
}

/// Reads a sky rotation in degrees, any finite number.
fn parse_env_rotate(text: &str) -> Result<f32, String> {
    match text.parse::<f32>() {
        Ok(d) if d.is_finite() => Ok(d),
        _ => Err(format!(
            "bad --env-rotate '{text}', expected degrees like 90 or -45.5"
        )),
    }
}

/// Reads the illuminance the sky's sun is calibrated to, more than 0 lux.
fn parse_sun_lux(text: &str) -> Result<f32, String> {
    match text.parse::<f32>() {
        Ok(lux) if lux.is_finite() && lux > 0.0 => Ok(lux),
        _ => Err(format!(
            "bad --sun-lux '{text}', expected lux above 0 like 100000"
        )),
    }
}

/// Reads a tone curve name: none, reinhard, aces or agx.
fn parse_tonemap(text: &str) -> Result<ToneCurve, String> {
    ToneCurve::parse(text).ok_or(format!(
        "bad --tonemap '{text}', expected none, reinhard, aces or agx"
    ))
}

/// Reads an exposure in stops like "1.5" or "-2".
fn parse_exposure(text: &str) -> Result<f32, String> {
    match text.parse::<f32>() {
        // `parse` also accepts "inf" and "NaN", which would turn every pixel white,
        // black or NaN.
        Ok(ev) if ev.is_finite() => Ok(ev),
        _ => Err(format!(
            "bad --exposure '{text}', expected stops like 1.5 or -2"
        )),
    }
}

/// Sorts a scene path by its extension: `.gltf` or `.obj`, in any case.
fn parse_scene(text: &str) -> Result<SceneFile, String> {
    let path = PathBuf::from(text);
    // `extension` is the part after the last dot, if there is one. It is an `OsStr`
    // (a file name need not be valid text), so turn it into a `String` to compare.
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase());
    match extension.as_deref() {
        Some("gltf") => Ok(SceneFile::Gltf(path)),
        Some("obj") => Ok(SceneFile::Obj(path)),
        _ => Err(format!(
            "bad --scene '{text}', expected a .gltf or .obj file"
        )),
    }
}

/// Reads a camera pose like "6,1,0,90,-10": the position x, y, z, then yaw and pitch
/// in degrees. Pitch must be from -89 to 89 (see `camera::MAX_PITCH`).
fn parse_camera(text: &str) -> Result<Camera, String> {
    let bad = || {
        format!(
            "bad --camera '{text}', expected x,y,z,yaw,pitch like 0,2,6,0,-18 (pitch from -89 to 89)"
        )
    };
    // Read every part as a number. `collect` into a `Result` stops at the first part
    // that is not one. `parse` also accepts "inf" and "NaN", which make no sense here.
    let numbers: Vec<f32> = text
        .split(',')
        .map(|part| match part.trim().parse::<f32>() {
            Ok(n) if n.is_finite() => Ok(n),
            _ => Err(bad()),
        })
        .collect::<Result<_, _>>()?;
    // A slice pattern takes the list apart, and only matches exactly five numbers.
    let [x, y, z, yaw, pitch] = numbers[..] else {
        return Err(bad());
    };
    if pitch.abs() > 89.0 {
        return Err(bad());
    }
    Ok(Camera::new(
        Vec3::new(x, y, z),
        yaw.to_radians(),
        pitch.to_radians(),
    ))
}

/// Writes a camera pose the way `--camera` reads it: "x,y,z,yaw,pitch", angles in degrees.
fn camera_arg(camera: &Camera) -> String {
    let p = camera.position;
    format!(
        "{:.3},{:.3},{:.3},{:.2},{:.2}",
        p.x,
        p.y,
        p.z,
        camera.yaw.to_degrees(),
        camera.pitch.to_degrees()
    )
}

/// Reads an "on" or "off" value of `flag`.
fn parse_on_off(text: &str, flag: &str) -> Result<bool, String> {
    match text {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("bad {flag} value '{text}', expected on or off")),
    }
}

/// Reads `--aa`: "taa" (temporal anti-aliasing) or "off".
fn parse_aa(text: &str) -> Result<bool, String> {
    match text {
        "taa" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("bad --aa value '{text}', expected taa or off")),
    }
}

/// Reads `--bloom K`: how much of the blurred frame is mixed in, from 0 (off) to 1.
fn parse_bloom(text: &str) -> Result<f32, String> {
    match text.parse::<f32>() {
        Ok(k) if (0.0..=bloom::MAX_INTENSITY).contains(&k) => Ok(k),
        _ => Err(format!(
            "bad --bloom '{text}', expected 0 (off) to 1 like 0.04"
        )),
    }
}

/// The longest `--pan`: 10 s at 60 FPS.
const MAX_PAN_FRAMES: u32 = 600;

/// Reads `--pan N,yaw,side`: N frames (1 to 600), the turn per frame in degrees and
/// the move per frame along the camera's right, in scene units.
fn parse_pan(text: &str) -> Result<Pan, String> {
    let bad = || format!("bad --pan '{text}', expected N,yaw,side like 24,0.01,0");
    let [frames, yaw, side] = text.split(',').collect::<Vec<_>>()[..] else {
        return Err(bad());
    };
    let frames = frames
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=MAX_PAN_FRAMES).contains(n))
        .ok_or_else(bad)?;
    let number = |s: &str| {
        s.parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(bad)
    };
    Ok(Pan {
        frames,
        yaw_degrees: number(yaw)?,
        side: number(side)?,
        downsample: 1,
        ages: false,
    })
}

/// Reads `--downsample D`: 1 to 8.
fn parse_downsample(text: &str) -> Result<u32, String> {
    text.parse::<u32>()
        .ok()
        .filter(|d| (1..=8).contains(d))
        .ok_or(format!(
            "bad --downsample '{text}', expected a whole number from 1 to 8"
        ))
}

/// Reads `--probes`: "off", "plain" or "ddgi".
fn parse_probes(text: &str) -> Result<ProbeMode, String> {
    ProbeMode::parse(text).ok_or(format!(
        "bad --probes value '{text}', expected off, plain or ddgi"
    ))
}

/// Reads `--probe-spacing` in scene units, within `probes::SPACING_RANGE`.
fn parse_probe_spacing(text: &str) -> Result<f32, String> {
    let range = probes::SPACING_RANGE;
    text.parse::<f32>()
        .ok()
        .filter(|s| range.contains(s))
        .ok_or(format!(
            "bad --probe-spacing value '{text}', expected a distance from {} to {} scene units",
            range.start(),
            range.end()
        ))
}

/// Reads a grid size like "3". Must be from 1 to `MAX_GRID`.
fn parse_grid(text: &str) -> Result<u32, String> {
    match text.parse::<u32>() {
        Ok(n) if (1..=MAX_GRID).contains(&n) => Ok(n),
        _ => Err(format!(
            "bad --grid '{text}', expected a number from 1 to {MAX_GRID}"
        )),
    }
}

/// Samples per pixel of `--reference` without `--spp`: a quick, noisy look. The
/// phase 3 reference renders use 1024.
const DEFAULT_SPP: u32 = 64;

/// Reads a sample count like "1024". Must be at least 1.
fn parse_spp(text: &str) -> Result<u32, String> {
    match text.parse::<u32>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!(
            "bad --spp '{text}', expected samples per pixel like 1024"
        )),
    }
}

/// Reads an output path that must end in `.extension` (in any case).
fn parse_path_with(text: &str, flag: &str, extension: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(text);
    match path.extension() {
        Some(e) if e.eq_ignore_ascii_case(extension) => Ok(path),
        _ => Err(format!("bad {flag} '{text}', expected a .{extension} file")),
    }
}

/// Reads a frame count like "600". Must be at least 1.
fn parse_frames(text: &str) -> Result<u32, String> {
    match text.parse::<u32>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!(
            "bad --bench '{text}', expected a frame count like 600"
        )),
    }
}

/// Reads a size like "800x600".
fn parse_size(text: &str) -> Result<(u32, u32), String> {
    let bad = || format!("bad --size '{text}', expected WxH like 800x600");
    let (w, h) = text.split_once('x').ok_or_else(bad)?;
    let width: u32 = w.parse().map_err(|_| bad())?;
    let height: u32 = h.parse().map_err(|_| bad())?;
    // wgpu does not allow 0-sized textures.
    if width == 0 || height == 0 {
        return Err(bad());
    }
    Ok((width, height))
}

/// What the user is doing with the keyboard and mouse right now, in window mode.
///
/// winit tells us when a key goes down and when it comes up, not whether it is held.
/// So we remember each key's state here, and read it once per frame.
struct Controls {
    // Held keys: W/S forward and back, A/D left and right, Q/E down and up.
    w: bool,
    a: bool,
    s: bool,
    d: bool,
    q: bool,
    e: bool,
    shift: bool,
    /// The right mouse button is held: mouse moves turn the camera.
    looking: bool,
    /// Mouse movement while looking, added up since the last frame, in pixels.
    look_delta: (f32, f32),
    /// Move speed in units per second. The mouse wheel changes it.
    speed: f32,
}

impl Controls {
    fn new() -> Controls {
        Controls {
            w: false,
            a: false,
            s: false,
            d: false,
            q: false,
            e: false,
            shift: false,
            looking: false,
            look_delta: (0.0, 0.0),
            speed: camera::BASE_SPEED,
        }
    }

    /// Remembers that `key` went down (`pressed`) or up. Returns false for keys that
    /// don't control the camera, which are ignored.
    ///
    /// We use physical key codes: where the key sits on the keyboard, not the letter
    /// printed on it. So W, A, S, D stay in the same place on an AZERTY keyboard.
    fn set_key(&mut self, key: KeyCode, pressed: bool) -> bool {
        // `match` picks which field to change, then one line changes it.
        let held = match key {
            KeyCode::KeyW => &mut self.w,
            KeyCode::KeyA => &mut self.a,
            KeyCode::KeyS => &mut self.s,
            KeyCode::KeyD => &mut self.d,
            KeyCode::KeyQ => &mut self.q,
            KeyCode::KeyE => &mut self.e,
            KeyCode::ShiftLeft | KeyCode::ShiftRight => &mut self.shift,
            _ => return false,
        };
        *held = pressed;
        true
    }

    /// Forgets every held key and button, but keeps the speed. When the window loses
    /// focus, it no longer hears key-up events, so a key held at that moment would
    /// otherwise stay "held" forever and the camera would keep moving.
    fn release_all(&mut self) {
        *self = Controls {
            speed: self.speed,
            ..Controls::new()
        };
    }

    /// The move this frame, from the held keys. Opposite keys cancel out.
    fn move_input(&self) -> MoveInput {
        MoveInput {
            forward: axis(self.w, self.s),
            right: axis(self.d, self.a),
            up: axis(self.e, self.q),
            fast: self.shift,
        }
    }
}

/// 1 if only `plus` is held, -1 if only `minus` is held, 0 for both or neither.
fn axis(plus: bool, minus: bool) -> f32 {
    // `true as i32` is 1 and `false as i32` is 0.
    (plus as i32 - minus as i32) as f32
}

/// Our app state. winit calls the methods below when something happens
/// (the app starts, the window resizes, the window needs redrawing, ...).
///
/// `renderer` is an `Option` because we can't create the window until winit
/// calls `resumed`, so it starts out as `None`. The scene is loaded before that,
/// and waits here until the renderer can upload it.
///
/// The app owns the camera and the input, not the renderer: the renderer only draws
/// what it is told, so capture and bench can pass a camera without any input.
struct App {
    scene: Scene,
    renderer: Option<WindowRenderer>,
    camera: Camera,
    controls: Controls,
    /// When the last frame was drawn, to work out how long each frame took.
    last_frame: Instant,
    /// A move key or the look button was released: print the camera pose after the
    /// next update, so the user can copy it into `--camera`.
    print_pose: bool,
    /// The tone curve and exposure. The T key changes the curve.
    tone: Tone,
    /// The sky and its sun, uploaded when the window opens.
    env: Environment,
    /// The baked probes and their flags, uploaded when the window opens.
    probes: AppProbes,
    /// The effects drawn. The O key turns ambient occlusion on and off, the P key
    /// TAA, and the B key steps through bloom amounts.
    effects: Effects,
}

/// The probes the window app keeps until its renderer exists.
struct AppProbes {
    volume: Option<ProbeVolume>,
    mode: ProbeMode,
    debug: bool,
}

impl AppProbes {
    fn setup(&self) -> ProbeSetup<'_> {
        ProbeSetup {
            volume: self.volume.as_ref(),
            mode: self.mode,
            debug: self.debug,
        }
    }
}

impl App {
    /// Moves the camera by what the user did since the last frame, then draws.
    fn redraw(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(MAX_FRAME_SECONDS);
        self.last_frame = now;

        let look = std::mem::take(&mut self.controls.look_delta);
        self.camera
            .update(&self.controls.move_input(), look, dt, self.controls.speed);
        // Printed after the update, because mouse moves that arrived just before the
        // button was released are only applied now.
        if self.print_pose {
            println!("Camera: --camera {}", camera_arg(&self.camera));
            self.print_pose = false;
        }
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.render(&self.camera, dt);
        }
    }

    /// Starts or stops looking around with the mouse.
    fn set_looking(&mut self, on: bool) {
        if self.controls.looking && !on {
            self.print_pose = true;
        }
        self.controls.looking = on;
        if let Some(renderer) = &self.renderer {
            renderer.set_mouse_look(on);
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        // `resumed` can be called more than once (on mobile, for example), so only set up once.
        if self.renderer.is_some() {
            return;
        }

        let attributes = Window::default_attributes().with_title("Rust GPU Renderer");
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .expect("failed to create window"),
        );

        // `block_on` runs the async setup and waits for it to finish.
        let mut renderer = pollster::block_on(WindowRenderer::new(
            window.clone(),
            &self.scene,
            &self.env,
            self.probes.setup(),
        ));
        renderer.set_tone(self.tone);
        renderer.set_effects(self.effects);
        renderer.settle_exposure(&self.camera);
        self.renderer = Some(renderer);
        // Setup can take a while. Start the frame clock now, so the first frame
        // doesn't count that time.
        self.last_frame = Instant::now();
        window.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // `let ... else` returns early if there is no renderer yet.
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => renderer.resize(size.width, size.height),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::KeyboardInput { event, .. } => {
                // Keys with no known position (`PhysicalKey::Unidentified`) are ignored.
                if let PhysicalKey::Code(key) = event.physical_key {
                    let pressed = event.state == ElementState::Pressed;
                    // T picks the next tone curve. A held key sends repeated presses
                    // (`repeat`), which we skip, so one press is one step.
                    if key == KeyCode::KeyT && pressed && !event.repeat {
                        self.tone.curve = self.tone.curve.next();
                        println!("Tone curve: {}", self.tone.curve.name());
                        renderer.set_tone(self.tone);
                    }
                    // O turns ambient occlusion on and off, to compare the two.
                    if key == KeyCode::KeyO && pressed && !event.repeat {
                        self.effects.ao = !self.effects.ao;
                        let state = if self.effects.ao { "on" } else { "off" };
                        println!("Ambient occlusion: {state}");
                        renderer.set_effects(self.effects);
                    }
                    // P turns TAA on and off; turning it on starts a new history.
                    if key == KeyCode::KeyP && pressed && !event.repeat {
                        self.effects.taa = !self.effects.taa;
                        let state = if self.effects.taa { "taa" } else { "off" };
                        println!("Anti-aliasing: {state}");
                        renderer.set_effects(self.effects);
                    }
                    // B steps bloom through `bloom::STEPS`, to pick the amount by eye.
                    if key == KeyCode::KeyB && pressed && !event.repeat {
                        self.effects.bloom = bloom::next_step(self.effects.bloom);
                        println!("Bloom: {}", renderer::bloom_name(self.effects.bloom));
                        renderer.set_effects(self.effects);
                    }
                    if self.controls.set_key(key, pressed) && !pressed {
                        self.print_pose = true;
                    }
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Right,
                ..
            } => self.set_looking(state == ElementState::Pressed),
            // A normal mouse wheel reports whole "lines", one per notch. Touchpads that
            // report pixels (`PixelDelta`) are not handled yet.
            WindowEvent::MouseWheel {
                delta: MouseScrollDelta::LineDelta(_, notches),
                ..
            } => {
                self.controls.speed = camera::wheel_speed(self.controls.speed, notches);
                println!("Move speed: {:.2} units/s", self.controls.speed);
            }
            WindowEvent::Focused(false) => {
                self.controls.release_all();
                self.set_looking(false);
            }
            _ => {}
        }
    }

    /// Raw input from a device, not tied to a window. We use the mouse's raw movement
    /// to look around: unlike the cursor position, it doesn't stop at the edge of the
    /// screen and isn't changed by the system's pointer speed settings.
    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event
            && self.controls.looking
        {
            self.controls.look_delta.0 += dx as f32;
            self.controls.look_delta.1 += dy as f32;
        }
    }
}

/// Loads the scene file and prints its size. With `grid`, the scene's instances are
/// replaced by a grid of `grid` x `grid` copies of its first mesh.
fn load_scene(file: &SceneFile, grid: Option<u32>) -> Result<Scene, String> {
    let mut scene = match file {
        SceneFile::Obj(path) => obj::load(path)?,
        SceneFile::Gltf(path) => gltf::load(path)?,
    };
    // Totals over all meshes. Each mesh is counted once, however many instances use it.
    let meshes = scene.meshes.len();
    let vertices: usize = scene.meshes.iter().map(|m| m.vertices.len()).sum();
    let triangles: usize = scene.meshes.iter().map(|m| m.indices.len() / 3).sum();
    let mesh_word = if meshes == 1 { "mesh" } else { "meshes" };
    println!(
        "Loaded {}: {meshes} {mesh_word}, {vertices} vertices, {triangles} triangles",
        file.path().display()
    );

    if let Some(n) = grid {
        scene.set_grid(n);
        println!("Grid: {n} x {n} = {} instances", scene.instances.len());
    }
    Ok(scene)
}

/// Loads the sky that `sky` asks for, and puts `--sun` in place of its own sun. When
/// the default sky file is missing (not fetched yet), a uniform sky of
/// `brdf::AMBIENT_NITS` and the default sun stand in, with a warning.
fn load_environment(sky: &SkyArgs) -> Result<Environment, String> {
    let source = match &sky.source {
        Some(source) => source.clone(),
        None if Path::new(environment::DEFAULT_SKY_PATH).exists() => {
            EnvSource::Hdr(PathBuf::from(environment::DEFAULT_SKY_PATH))
        }
        None => {
            eprintln!(
                "warning: the default sky {} is missing (run scripts/fetch-assets.ps1); using a uniform {} nit sky and the default sun",
                environment::DEFAULT_SKY_PATH,
                brdf::AMBIENT_NITS
            );
            return Ok(Environment {
                sun: Some(Sun::default()),
                ..Environment::uniform(brdf::AMBIENT_NITS)
            });
        }
    };
    let mut env = environment::load(&source, sky.sun_lux, sky.rotate)?;
    if let Some(sun) = sky.sun {
        println!("Sun: replaced by --sun");
        env.sun = Some(sun);
    }
    Ok(env)
}

fn run_window(
    scene: Scene,
    env: Environment,
    camera: Camera,
    (tone, effects): (Tone, Effects),
    probes: AppProbes,
) {
    let event_loop = EventLoop::new().expect("failed to create event loop");
    let mut app = App {
        scene,
        renderer: None,
        camera,
        controls: Controls::new(),
        last_frame: Instant::now(),
        print_pose: false,
        tone,
        env,
        probes,
        effects,
    };
    event_loop.run_app(&mut app).expect("event loop failed");
}

fn run_capture(
    scene: &Scene,
    env: &Environment,
    probes: ProbeSetup,
    (png, hdr, pan): (Option<&Path>, Option<&Path>, Option<&Pan>),
    size: (u32, u32),
    camera: &Camera,
    look: (Tone, Effects),
) {
    let result = match (png, pan) {
        (Some(prefix), Some(pan)) => {
            capture::pan(scene, env, probes, prefix, pan, size, camera, look)
        }
        _ => capture::capture(scene, env, probes, (png, hdr), size, camera, look),
    };
    if let Err(e) = result {
        eprintln!("capture failed: {e}");
        std::process::exit(1);
    }
    if pan.is_none() {
        for path in [png, hdr].into_iter().flatten() {
            println!("Saved {} ({}x{})", path.display(), size.0, size.1);
        }
    }
}

fn run_reference(
    scene: &Scene,
    env: &Environment,
    out: &Path,
    size: (u32, u32),
    spp: u32,
    camera: &Camera,
    tone: Tone,
) {
    match capture::reference(scene, out, size, spp, camera, tone, env) {
        Ok(written) => {
            let names: Vec<String> = written.iter().map(|p| p.display().to_string()).collect();
            println!("Saved {} ({}x{})", names.join(", "), size.0, size.1);
        }
        Err(e) => {
            eprintln!("reference failed: {e}");
            std::process::exit(1);
        }
    }
}

fn run_bench(
    scene: &Scene,
    env: &Environment,
    probes: ProbeSetup,
    (frames, heater): (u32, bool),
    size: (u32, u32),
    camera: &Camera,
    look: (Tone, Effects),
) {
    if let Err(e) = capture::bench(scene, env, probes, (frames, heater), size, camera, look) {
        eprintln!("bench failed: {e}");
        std::process::exit(1);
    }
}

fn main() {
    // Prints wgpu warnings and errors. Set RUST_LOG=info for more detail.
    env_logger::init();

    // `skip(1)` drops the first item, which is the program's own path.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Args {
        mode,
        grid,
        camera,
        scene,
        tone,
        sky,
        probes,
        effects,
    } = match parse_args(&args) {
        Ok(args) => args,
        Err(e) => {
            // Exit code 2 is the usual code for "wrong command-line arguments".
            eprintln!("error: {e}. {USAGE}");
            std::process::exit(2);
        }
    };

    let scene = match load_scene(&scene, grid) {
        Ok(scene) => scene,
        Err(e) => {
            eprintln!("failed to load the scene: {e}");
            std::process::exit(1);
        }
    };
    let env = match load_environment(&sky) {
        Ok(env) => env,
        Err(e) => {
            eprintln!("failed to load the sky: {e}");
            std::process::exit(1);
        }
    };
    // The probes are baked before the GPU opens; the path tracer needs none.
    let reference = matches!(mode, Mode::Reference { .. });
    let volume = (probes.mode != ProbeMode::Off && !reference)
        .then(|| probes::bake_scene(&scene, &env, probes.spacing));
    let setup = ProbeSetup {
        volume: volume.as_ref(),
        mode: probes.mode,
        debug: probes.debug,
    };

    match mode {
        Mode::Window => {
            let app_probes = AppProbes {
                volume,
                mode: probes.mode,
                debug: probes.debug,
            };
            run_window(scene, env, camera, (tone, effects), app_probes)
        }
        Mode::Capture {
            png,
            hdr,
            width,
            height,
            pan,
        } => run_capture(
            &scene,
            &env,
            setup,
            (png.as_deref(), hdr.as_deref(), pan.as_ref()),
            (width, height),
            &camera,
            (tone, effects),
        ),
        Mode::Reference {
            out,
            width,
            height,
            spp,
        } => run_reference(&scene, &env, &out, (width, height), spp, &camera, tone),
        Mode::Bench {
            frames,
            width,
            height,
            heater,
        } => run_bench(
            &scene,
            &env,
            setup,
            (frames, heater),
            (width, height),
            &camera,
            (tone, effects),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Turns `["--a", "b"]` into the `Vec<String>` that `parse_args` takes.
    fn parse_all(args: &[&str]) -> Result<Args, String> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        parse_args(&args)
    }

    // Most tests only look at the mode.
    fn parse(args: &[&str]) -> Result<Mode, String> {
        parse_all(args).map(|a| a.mode)
    }

    // The scene drawn when `--scene` is not given.
    fn teapot() -> SceneFile {
        SceneFile::Obj(PathBuf::from(MODEL_PATH))
    }

    #[test]
    fn scene_is_sorted_by_extension_in_every_mode() {
        let scene = |args: &[&str]| parse_all(args).map(|a| a.scene);
        assert_eq!(
            scene(&["--scene", "a/Sponza.gltf"]),
            Ok(SceneFile::Gltf(PathBuf::from("a/Sponza.gltf")))
        );
        assert_eq!(
            scene(&["--capture", "x.png", "--scene", "b.OBJ"]),
            Ok(SceneFile::Obj(PathBuf::from("b.OBJ")))
        );
        assert_eq!(
            scene(&["--scene", "c.GLTF", "--bench", "10"]),
            Ok(SceneFile::Gltf(PathBuf::from("c.GLTF")))
        );
    }

    #[test]
    fn bad_scene_args_are_errors() {
        assert!(parse(&["--scene"]).is_err());
        assert!(parse(&["--scene", "model.glb"]).is_err());
        assert!(parse(&["--scene", "model"]).is_err());
        assert!(parse(&["--scene", "--grid", "2"]).is_err());
    }

    #[test]
    fn no_args_is_window_mode() {
        assert_eq!(
            parse_all(&[]),
            Ok(Args {
                mode: Mode::Window,
                grid: None,
                camera: Camera::default_view(),
                scene: teapot(),
                tone: Tone::default(),
                sky: SkyArgs::default(),
                probes: ProbeArgs::default(),
                effects: Effects::default(),
            })
        );
    }

    #[test]
    fn grid_works_in_every_mode() {
        assert_eq!(
            parse_all(&["--grid", "3"]),
            Ok(Args {
                mode: Mode::Window,
                grid: Some(3),
                camera: Camera::default_view(),
                scene: teapot(),
                tone: Tone::default(),
                sky: SkyArgs::default(),
                probes: ProbeArgs::default(),
                effects: Effects::default(),
            })
        );
        assert_eq!(
            parse_all(&["--capture", "a.png", "--grid", "1"]),
            Ok(Args {
                mode: Mode::Capture {
                    png: Some(PathBuf::from("a.png")),
                    hdr: None,
                    width: 800,
                    height: 600,
                    pan: None,
                },
                grid: Some(1),
                camera: Camera::default_view(),
                scene: teapot(),
                tone: Tone::default(),
                sky: SkyArgs::default(),
                probes: ProbeArgs::default(),
                effects: Effects::default(),
            })
        );
        assert_eq!(
            parse_all(&["--grid", "32", "--bench", "10"]),
            Ok(Args {
                mode: Mode::Bench {
                    frames: 10,
                    width: 800,
                    height: 600,
                    heater: true,
                },
                grid: Some(32),
                camera: Camera::default_view(),
                scene: teapot(),
                tone: Tone::default(),
                sky: SkyArgs::default(),
                probes: ProbeArgs::default(),
                effects: Effects::default(),
            })
        );
    }

    #[test]
    fn bad_grid_args_are_errors() {
        assert!(parse(&["--grid"]).is_err());
        assert!(parse(&["--grid", "0"]).is_err());
        assert!(parse(&["--grid", "33"]).is_err());
        assert!(parse(&["--grid", "-1"]).is_err());
        assert!(parse(&["--grid", "three"]).is_err());
        assert!(parse(&["--grid", "2.5"]).is_err());
        assert!(parse(&["--grid", "--capture", "a.png"]).is_err());
    }

    #[test]
    fn capture_uses_defaults() {
        assert_eq!(
            parse(&["--capture", "a.png"]),
            Ok(Mode::Capture {
                png: Some(PathBuf::from("a.png")),
                hdr: None,
                width: 800,
                height: 600,
                pan: None,
            })
        );
    }

    #[test]
    fn capture_reads_size_in_any_order() {
        assert_eq!(
            parse(&["--size", "320x200", "--capture", "a.png"]),
            Ok(Mode::Capture {
                png: Some(PathBuf::from("a.png")),
                hdr: None,
                width: 320,
                height: 200,
                pan: None,
            })
        );
    }

    #[test]
    fn time_is_an_unknown_flag() {
        // Nothing in the scene moves with time, so there is no clock to set.
        assert_eq!(
            parse(&["--capture", "a.png", "--time", "1"]),
            Err("unknown argument '--time'".to_string())
        );
    }

    #[test]
    fn bad_args_are_errors() {
        assert!(parse(&["--size", "800x600"]).is_err());
        assert!(parse(&["--capture"]).is_err());
        assert!(parse(&["--capture", "--size", "800x600"]).is_err());
        assert!(parse(&["--capture", "a.png", "--size", "800"]).is_err());
        assert!(parse(&["--capture", "a.png", "--size", "0x600"]).is_err());
        assert!(parse(&["--capture", "a.png", "--size", "axb"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
    }

    #[test]
    fn bench_uses_default_size() {
        assert_eq!(
            parse(&["--bench", "600"]),
            Ok(Mode::Bench {
                frames: 600,
                width: 800,
                height: 600,
                heater: true,
            })
        );
    }

    #[test]
    fn bench_reads_size_in_any_order() {
        assert_eq!(
            parse(&["--size", "2560x1440", "--bench", "10"]),
            Ok(Mode::Bench {
                frames: 10,
                width: 2560,
                height: 1440,
                heater: true,
            })
        );
    }

    #[test]
    fn no_heater_turns_the_bench_heater_off() {
        assert_eq!(
            parse(&["--no-heater", "--bench", "10"]),
            Ok(Mode::Bench {
                frames: 10,
                width: 800,
                height: 600,
                heater: false,
            })
        );
        assert!(parse(&["--no-heater"]).is_err());
        assert!(parse(&["--capture", "a.png", "--no-heater"]).is_err());
        assert!(parse(&["--reference", "r.png", "--no-heater"]).is_err());
    }

    #[test]
    fn bad_bench_args_are_errors() {
        assert!(parse(&["--bench"]).is_err());
        assert!(parse(&["--bench", "0"]).is_err());
        assert!(parse(&["--bench", "-5"]).is_err());
        assert!(parse(&["--bench", "ten"]).is_err());
        assert!(parse(&["--bench", "10", "--capture", "a.png"]).is_err());
        assert!(parse(&["--capture", "a.png", "--bench", "10"]).is_err());
    }

    #[test]
    fn capture_hdr_works_alone_or_with_capture() {
        assert_eq!(
            parse(&["--capture-hdr", "a.HDR", "--size", "640x360"]),
            Ok(Mode::Capture {
                png: None,
                hdr: Some(PathBuf::from("a.HDR")),
                width: 640,
                height: 360,
                pan: None,
            })
        );
        assert_eq!(
            parse(&["--capture", "a.png", "--capture-hdr", "a.hdr"]),
            Ok(Mode::Capture {
                png: Some(PathBuf::from("a.png")),
                hdr: Some(PathBuf::from("a.hdr")),
                width: 800,
                height: 600,
                pan: None,
            })
        );
    }

    #[test]
    fn reference_reads_its_samples_and_size() {
        assert_eq!(
            parse(&["--reference", "r.png", "--spp", "1024", "--size", "640x360"]),
            Ok(Mode::Reference {
                out: PathBuf::from("r.png"),
                width: 640,
                height: 360,
                spp: 1024,
            })
        );
        assert_eq!(
            parse(&["--reference", "r.png"]),
            Ok(Mode::Reference {
                out: PathBuf::from("r.png"),
                width: 800,
                height: 600,
                spp: DEFAULT_SPP,
            })
        );
    }

    #[test]
    fn bad_capture_hdr_and_reference_args_are_errors() {
        for args in [
            &["--capture-hdr"][..],
            &["--capture-hdr", "a.png"],
            &["--reference"],
            &["--reference", "r.hdr"],
            &["--reference", "r.png", "--spp", "0"],
            &["--reference", "r.png", "--spp", "many"],
            &["--spp", "16"],
            &["--capture", "a.png", "--spp", "16"],
            &["--reference", "r.png", "--capture", "a.png"],
            &["--reference", "r.png", "--capture-hdr", "a.hdr"],
            &["--reference", "r.png", "--bench", "10"],
            &["--capture-hdr", "a.hdr", "--bench", "10"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn probe_flags_work_in_every_mode_but_reference() {
        let probes = |args: &[&str]| parse_all(args).map(|a| a.probes);
        assert_eq!(probes(&[]), Ok(ProbeArgs::default()));
        assert_eq!(ProbeArgs::default().mode, ProbeMode::Ddgi);
        assert_eq!(
            probes(&[
                "--probes",
                "plain",
                "--probe-spacing",
                "0.2",
                "--probes-debug"
            ]),
            Ok(ProbeArgs {
                mode: ProbeMode::Plain,
                spacing: 0.2,
                debug: true,
            })
        );
        assert_eq!(
            probes(&["--capture", "a.png", "--probes", "off"]).map(|p| p.mode),
            Ok(ProbeMode::Off)
        );
        assert_eq!(
            probes(&["--probes-debug", "--bench", "10"]).map(|p| p.debug),
            Ok(true)
        );
        for args in [
            &["--probes"][..],
            &["--probes", "on"],
            &["--probe-spacing", "0"],
            &["--probe-spacing", "0.04"],
            &["--probe-spacing", "5"],
            &["--probe-spacing", "NaN"],
            &["--probe-spacing", "far"],
            &["--reference", "r.png", "--probes", "plain"],
            &["--reference", "r.png", "--probe-spacing", "0.2"],
            &["--reference", "r.png", "--probes-debug"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn ao_is_on_unless_turned_off_and_not_for_the_reference() {
        let ao = |args: &[&str]| parse_all(args).map(|a| a.effects.ao);
        assert_eq!(ao(&[]), Ok(true));
        assert_eq!(ao(&["--ao", "on"]), Ok(true));
        assert_eq!(ao(&["--capture", "a.png", "--ao", "off"]), Ok(false));
        assert_eq!(ao(&["--ao", "off", "--bench", "10"]), Ok(false));
        for args in [
            &["--ao"][..],
            &["--ao", "yes"],
            &["--ao", "--capture", "a.png"],
            &["--reference", "r.png", "--ao", "off"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn aa_is_taa_unless_turned_off_and_not_for_the_reference() {
        let aa = |args: &[&str]| parse_all(args).map(|a| a.effects.taa);
        assert_eq!(aa(&[]), Ok(true));
        assert_eq!(aa(&["--aa", "taa"]), Ok(true));
        assert_eq!(aa(&["--capture", "a.png", "--aa", "off"]), Ok(false));
        assert_eq!(aa(&["--aa", "off", "--bench", "10"]), Ok(false));
        for args in [
            &["--aa"][..],
            &["--aa", "on"],
            &["--aa", "--capture", "a.png"],
            &["--reference", "r.png", "--aa", "taa"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn bloom_takes_0_to_1_and_not_for_the_reference() {
        let bloom = |args: &[&str]| parse_all(args).map(|a| a.effects.bloom);
        assert_eq!(bloom(&[]), Ok(0.04));
        assert_eq!(bloom(&["--bloom", "0"]), Ok(0.0));
        assert_eq!(bloom(&["--capture", "a.png", "--bloom", "0.08"]), Ok(0.08));
        assert_eq!(bloom(&["--bloom", "1", "--bench", "10"]), Ok(1.0));
        for args in [
            &["--bloom"][..],
            &["--bloom", "-0.1"],
            &["--bloom", "1.5"],
            &["--bloom", "NaN"],
            &["--bloom", "--capture", "a.png"],
            &["--reference", "r.png", "--bloom", "0"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn pan_reads_its_path_and_needs_a_png_capture() {
        let pan = |args: &[&str]| match parse(args) {
            Ok(Mode::Capture { pan, .. }) => Ok(pan),
            other => Err(format!("{other:?}")),
        };
        assert_eq!(pan(&["--capture", "a.png"]), Ok(None));
        assert_eq!(
            pan(&["--capture", "a.png", "--pan", "24,0.01,-0.5"]),
            Ok(Some(Pan {
                frames: 24,
                yaw_degrees: 0.01,
                side: -0.5,
                downsample: 1,
                ages: false,
            }))
        );
        assert_eq!(
            pan(&[
                "--capture",
                "a.png",
                "--size",
                "1280x720",
                "--pan",
                "8,0,0.002",
                "--downsample",
                "2",
                "--pan-ages",
            ]),
            Ok(Some(Pan {
                frames: 8,
                yaw_degrees: 0.0,
                side: 0.002,
                downsample: 2,
                ages: true,
            }))
        );
        for args in [
            &["--pan", "24,0,0"][..],
            &["--bench", "10", "--pan", "24,0,0"],
            &[
                "--capture",
                "a.png",
                "--capture-hdr",
                "a.hdr",
                "--pan",
                "24,0,0",
            ],
            &["--capture", "a.png", "--pan", "0,0,0"],
            &["--capture", "a.png", "--pan", "601,0,0"],
            &["--capture", "a.png", "--pan", "24,0"],
            &["--capture", "a.png", "--pan", "24,nan,0"],
            &["--capture", "a.png", "--downsample", "2"],
            &["--capture", "a.png", "--pan-ages"],
            &["--capture", "a.png", "--pan", "24,0,0", "--downsample", "9"],
            &[
                "--capture",
                "a.png",
                "--size",
                "801x600",
                "--pan",
                "24,0,0",
                "--downsample",
                "2",
            ],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn camera_sets_the_start_pose_in_every_mode() {
        let expected = Camera::new(
            Vec3::new(6.0, 1.0, -0.5),
            90f32.to_radians(),
            (-10f32).to_radians(),
        );
        for args in [
            &["--camera", "6,1,-0.5,90,-10"][..],
            &["--capture", "a.png", "--camera", "6, 1, -0.5, 90, -10"][..],
            &["--camera", "6,1,-0.5,90,-10", "--bench", "10"][..],
        ] {
            assert_eq!(parse_all(args).map(|a| a.camera), Ok(expected));
        }
    }

    #[test]
    fn a_camera_value_may_start_with_a_minus() {
        let camera = parse_all(&["--camera", "-6,0,0,-90,0"]).unwrap().camera;
        assert_eq!(camera.position, Vec3::new(-6.0, 0.0, 0.0));
    }

    #[test]
    fn bad_camera_args_are_errors() {
        assert!(parse(&["--camera"]).is_err());
        assert!(parse(&["--camera", "1,2,3,4"]).is_err());
        assert!(parse(&["--camera", "1,2,3,4,5,6"]).is_err());
        assert!(parse(&["--camera", "1,2,3,4,x"]).is_err());
        assert!(parse(&["--camera", "1,2,3,4,"]).is_err());
        assert!(parse(&["--camera", "1,2,NaN,4,5"]).is_err());
        assert!(parse(&["--camera", "1,2,inf,4,5"]).is_err());
        assert!(parse(&["--camera", "0,0,0,0,90"]).is_err());
        assert!(parse(&["--camera", "0,0,0,0,-89.5"]).is_err());
        assert!(parse(&["--camera", "--grid", "2"]).is_err());
    }

    #[test]
    fn a_printed_camera_pose_reads_back_as_the_same_pose() {
        let camera = Camera::new(Vec3::new(1.25, -2.5, 3.0), 1.2, -0.4);
        let back = parse_camera(&camera_arg(&camera)).unwrap();
        assert!((back.position - camera.position).length() < 1e-3);
        // Angles are printed with 2 decimals in degrees.
        assert!((back.yaw - camera.yaw).abs() < 0.01f32.to_radians());
        assert!((back.pitch - camera.pitch).abs() < 0.01f32.to_radians());
    }

    #[test]
    fn tonemap_and_exposure_set_the_start_tone_in_every_mode() {
        let tone = |args: &[&str]| parse_all(args).map(|a| a.tone);
        assert_eq!(
            tone(&["--tonemap", "aces", "--exposure", "1.5"]),
            Ok(Tone {
                curve: ToneCurve::AcesFitted,
                exposure_ev: 1.5,
                ..Tone::default()
            })
        );
        assert_eq!(
            tone(&["--capture", "a.png", "--exposure", "-2", "--tonemap", "agx"]),
            Ok(Tone {
                curve: ToneCurve::AgX,
                exposure_ev: -2.0,
                ..Tone::default()
            })
        );
        assert_eq!(
            tone(&["--bench", "10", "--tonemap", "reinhard"]),
            Ok(Tone {
                curve: ToneCurve::Reinhard,
                exposure_ev: 0.0,
                ..Tone::default()
            })
        );
        assert_eq!(
            tone(&["--tonemap", "none"]),
            Ok(Tone {
                curve: ToneCurve::None,
                exposure_ev: 0.0,
                ..Tone::default()
            })
        );
        assert_eq!(
            tone(&["--tonemap", "agx", "--exposure", "0"]),
            Ok(Tone::default())
        );
    }

    #[test]
    fn bad_tonemap_and_exposure_args_are_errors() {
        assert!(parse(&["--tonemap"]).is_err());
        assert!(parse(&["--tonemap", "filmic"]).is_err());
        assert!(parse(&["--tonemap", "ACES"]).is_err());
        assert!(parse(&["--tonemap", "--exposure", "1"]).is_err());
        assert!(parse(&["--exposure"]).is_err());
        assert!(parse(&["--exposure", "bright"]).is_err());
        assert!(parse(&["--exposure", "NaN"]).is_err());
        assert!(parse(&["--exposure", "inf"]).is_err());
        assert!(parse(&["--exposure", "--tonemap", "agx"]).is_err());
    }

    #[test]
    fn ev100_sets_a_manual_exposure_in_every_mode() {
        let ev100 = |args: &[&str]| parse_all(args).map(|a| a.tone.ev100);
        assert_eq!(ev100(&[]), Ok(Ev100::Auto));
        assert_eq!(ev100(&["--ev100", "14"]), Ok(Ev100::Manual(14.0)));
        assert_eq!(
            ev100(&["--capture", "a.png", "--ev100", "-0.263"]),
            Ok(Ev100::Manual(-0.263))
        );
        assert_eq!(
            ev100(&["--ev100", "30", "--bench", "10"]),
            Ok(Ev100::Manual(30.0))
        );
        assert_eq!(
            ev100(&["--reference", "r.png", "--ev100", "12"]),
            Ok(Ev100::Manual(12.0))
        );
        // `--exposure` stays a separate compensation on top.
        let tone = parse_all(&["--ev100", "15", "--exposure", "1"])
            .unwrap()
            .tone;
        assert_eq!((tone.ev100, tone.exposure_ev), (Ev100::Manual(15.0), 1.0));
    }

    #[test]
    fn exposure_mode_picks_auto_or_manual() {
        let ev100 = |args: &[&str]| parse_all(args).map(|a| a.tone.ev100);
        assert_eq!(ev100(&["--exposure-mode", "auto"]), Ok(Ev100::Auto));
        assert_eq!(
            ev100(&["--exposure-mode", "manual", "--capture", "a.png"]),
            Ok(Ev100::Manual(15.0))
        );
        assert_eq!(
            ev100(&["--exposure-mode", "manual", "--ev100", "9"]),
            Ok(Ev100::Manual(9.0))
        );
        assert_eq!(
            ev100(&["--exposure-mode", "manual", "--reference", "r.png"]),
            Ok(Ev100::Manual(15.0))
        );
    }

    #[test]
    fn bad_exposure_mode_args_are_errors() {
        assert!(parse(&["--exposure-mode"]).is_err());
        assert!(parse(&["--exposure-mode", "Auto"]).is_err());
        assert!(parse(&["--exposure-mode", "fixed"]).is_err());
        assert!(parse(&["--exposure-mode", "auto", "--ev100", "12"]).is_err());
        assert!(parse(&["--exposure-mode", "auto", "--reference", "r.png"]).is_err());
    }

    #[test]
    fn bad_ev100_args_are_errors() {
        assert!(parse(&["--ev100"]).is_err());
        assert!(parse(&["--ev100", "sunny"]).is_err());
        assert!(parse(&["--ev100", "NaN"]).is_err());
        assert!(parse(&["--ev100", "inf"]).is_err());
        assert!(parse(&["--ev100", "-10.5"]).is_err());
        assert!(parse(&["--ev100", "31"]).is_err());
        assert!(parse(&["--ev100", "--tonemap", "agx"]).is_err());
    }

    #[test]
    fn sun_sets_the_sun_in_every_mode() {
        let sun = |args: &[&str]| parse_all(args).map(|a| a.sky.sun);
        // No --sun: the sun comes from the sky.
        assert_eq!(sun(&[]), Ok(None));
        assert_eq!(
            sun(&["--sun", "90,30,50000"]),
            Ok(Some(Sun::new(90.0, 30.0, 50000.0)))
        );
        assert_eq!(
            sun(&["--capture", "a.png", "--sun", "-45, 90, 0"]),
            Ok(Some(Sun::new(-45.0, 90.0, 0.0)))
        );
        assert_eq!(
            sun(&["--sun", "0,-10,1", "--bench", "10"]),
            Ok(Some(Sun::new(0.0, -10.0, 1.0)))
        );
    }

    #[test]
    fn bad_sun_args_are_errors() {
        assert!(parse(&["--sun"]).is_err());
        assert!(parse(&["--sun", "90,30"]).is_err());
        assert!(parse(&["--sun", "90,30,1000,1"]).is_err());
        assert!(parse(&["--sun", "90,x,1000"]).is_err());
        assert!(parse(&["--sun", "NaN,30,1000"]).is_err());
        assert!(parse(&["--sun", "90,30,inf"]).is_err());
        assert!(parse(&["--sun", "90,91,1000"]).is_err());
        assert!(parse(&["--sun", "90,30,-1"]).is_err());
        assert!(parse(&["--sun", "--ev100", "15"]).is_err());
    }

    #[test]
    fn env_env_rotate_and_sun_lux_set_the_sky_in_every_mode() {
        let sky = |args: &[&str]| parse_all(args).map(|a| a.sky);
        assert_eq!(sky(&[]), Ok(SkyArgs::default()));
        assert_eq!(
            sky(&[
                "--env",
                "skies/a.HDR",
                "--env-rotate",
                "-45.5",
                "--sun-lux",
                "80000"
            ]),
            Ok(SkyArgs {
                source: Some(EnvSource::Hdr(PathBuf::from("skies/a.HDR"))),
                rotate: Some(-45.5),
                sun_lux: 80000.0,
                sun: None,
            })
        );
        assert_eq!(
            sky(&["--capture", "a.png", "--env", "uniform:0.5"]).map(|s| s.source),
            Ok(Some(EnvSource::Uniform(0.5)))
        );
        assert_eq!(
            sky(&["--env", "uniform:0", "--bench", "10"]).map(|s| s.source),
            Ok(Some(EnvSource::Uniform(0.0)))
        );
    }

    #[test]
    fn bad_env_env_rotate_and_sun_lux_args_are_errors() {
        for args in [
            &["--env"][..],
            &["--env", "sky.exr"],
            &["--env", "sky"],
            &["--env", "uniform:"],
            &["--env", "uniform:-1"],
            &["--env", "uniform:NaN"],
            &["--env", "uniform:bright"],
            &["--env-rotate"],
            &["--env-rotate", "inf"],
            &["--env-rotate", "east"],
            &["--sun-lux"],
            &["--sun-lux", "0"],
            &["--sun-lux", "-5"],
            &["--sun-lux", "inf"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
}
