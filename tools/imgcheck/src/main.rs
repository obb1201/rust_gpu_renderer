//! Image checks for verification, a dev tool that is not part of the renderer.
//!
//! `imgcheck flip <a.png> <b.png> [--heatmap <out.png>]` scores how different two
//! images of the same size look with NVIDIA's FLIP (`a` is the reference) and prints
//! the mean, p95, p99 and max of the per-pixel error as one JSON line. The heatmap
//! shows the error per pixel with the magma colour map (black is no error).
//!
//! `imgcheck furnace <png>` reads a white furnace capture of `tests/data/spheres.gltf`
//! (see `furnace`) and prints, as one JSON line, the background's linear luminance and
//! each sphere's mean luminance divided by it: 1 means the sphere reflects exactly
//! the light it gets.
//!
//! `imgcheck regions <png> <name>=<x>,<y>,<w>,<h>...` prints, as one JSON line, each
//! named pixel rectangle's mean and 1st percentile linear luminance and the share of
//! its pixels with a channel at 255 (clipped). `--marked <out.png>` saves a copy with
//! each rectangle's outline drawn in red. A raw `.hdr` image is measured in its own
//! units, with nothing clipped.
//!
//! The renderer's `--capture-hdr` and `--reference` write raw `.hdr` files (see
//! `Hdr`). `imgcheck tonemap <in.hdr> <out.png> [--exposure EV]` tone maps one as the
//! renderer's AgX pass does, with the CPU copy in `src/tonemap.rs`.
//! `imgcheck down <in.hdr> <out.hdr> N` averages each N x N block into one pixel.
//! `imgcheck add <out.hdr> <a.hdr> <b.hdr>...` adds images of the same size pixel by
//! pixel, for example light components of a reference render.
//! `imgcheck autoev <in.hdr>` prints the luminance's log average and the exposure
//! compensation that moves it to mid grey.
//!
//! `imgcheck seq <reference> <test> <first> <last> [--ages <prefix>]` scores two
//! sequences of frames, `<prefix>_<iii>.png` for frames `first` to `last` (as the
//! renderer's `--pan` saves them): each test frame against the reference frame of the
//! same number (error), and each frame of both against the next (flicker). With
//! `--ages`, the error is also split by pixel age (`<prefix>_<iii>.age.png`: frames
//! since the pixel's surface came into view).
//!
//! Only this binary uses `nv-flip`, which compiles FLIP's C++ code, so the renderer
//! exe links none of it.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use image::RgbImage;

// The renderer's CPU tone curves, shared so `tonemap` matches the renderer exactly.
// `Tone::default` names `crate::brdf::DEFAULT_EV100`, so this crate has a copy.
#[path = "../../../src/tonemap.rs"]
#[allow(dead_code)]
mod tonemap;
mod brdf {
    pub const DEFAULT_EV100: f32 = 15.0;
}

const USAGE: &str = "usage: imgcheck flip <a.png> <b.png> [--heatmap <out.png>] | imgcheck furnace <png> [--marked <out.png>] | imgcheck regions <png|hdr> <name>=<x>,<y>,<w>,<h>... [--marked <out.png>] | imgcheck tonemap <in.hdr> <out.png> [--exposure EV] | imgcheck down <in.hdr> <out.hdr> N | imgcheck autoev <in.hdr> | imgcheck add <out.hdr> <a.hdr> <b.hdr>... | imgcheck seq <reference> <test> <first> <last> [--ages <prefix>]";

#[derive(Debug, PartialEq)]
enum Command {
    Flip(FlipArgs),
    Furnace(FurnaceArgs),
    Regions(RegionsArgs),
    Tonemap {
        input: PathBuf,
        output: PathBuf,
        exposure_ev: f32,
    },
    Down {
        input: PathBuf,
        output: PathBuf,
        factor: u32,
    },
    AutoEv(PathBuf),
    Add {
        output: PathBuf,
        inputs: Vec<PathBuf>,
    },
    Seq(SeqArgs),
}

/// Two frame sequences, `<prefix>_<iii>.png`, and the frames to score.
#[derive(Debug, PartialEq)]
struct SeqArgs {
    reference: String,
    test: String,
    first: u32,
    last: u32,
    /// The prefix of the age images, `<prefix>_<iii>.age.png`.
    ages: Option<String>,
}

#[derive(Debug, PartialEq)]
struct RegionsArgs {
    image: PathBuf,
    regions: Vec<Region>,
    /// Where to save a copy of the image with each rectangle's outline drawn.
    marked: Option<PathBuf>,
}

/// A named pixel rectangle: the left column, top row, width and height.
#[derive(Debug, PartialEq)]
struct Region {
    name: String,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Debug, PartialEq)]
struct FurnaceArgs {
    image: PathBuf,
    /// Where to save a copy of the image with the measured pixels marked.
    marked: Option<PathBuf>,
}

#[derive(Debug, PartialEq)]
struct FlipArgs {
    reference: PathBuf,
    test: PathBuf,
    heatmap: Option<PathBuf>,
}

#[derive(Debug, PartialEq)]
struct FlipStats {
    mean: f64,
    p95: f32,
    p99: f32,
    max: f32,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse_args(&args) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("error: {message}. {USAGE}");
            return ExitCode::from(2);
        }
    };
    let line = match &command {
        Command::Flip(args) => run_flip(args).map(|stats| {
            format!(
                "{{\"mean\": {:.6}, \"p95\": {:.6}, \"p99\": {:.6}, \"max\": {:.6}}}",
                stats.mean, stats.p95, stats.p99, stats.max
            )
        }),
        Command::Furnace(args) => run_furnace(args).map(|result| result.to_json()),
        Command::Regions(args) => run_regions(args),
        Command::Tonemap {
            input,
            output,
            exposure_ev,
        } => read_hdr(input).and_then(|hdr| {
            tonemap(&hdr, *exposure_ev)
                .save(output)
                .map_err(|e| format!("can't write {}: {e}", output.display()))?;
            Ok(format!("{{\"saved\": \"{}\"}}", json_path(output)))
        }),
        Command::Down {
            input,
            output,
            factor,
        } => read_hdr(input)
            .and_then(|hdr| down(&hdr, *factor))
            .and_then(|small| {
                write_hdr(output, &small)?;
                Ok(format!(
                    "{{\"saved\": \"{}\", \"width\": {}, \"height\": {}}}",
                    json_path(output),
                    small.width,
                    small.height
                ))
            }),
        Command::AutoEv(input) => read_hdr(input).map(|hdr| {
            let (log_average, ev) = autoev(&hdr);
            format!("{{\"logAverage\": {log_average:.6e}, \"ev\": {ev:.4}}}")
        }),
        Command::Seq(args) => run_seq(args),
        Command::Add { output, inputs } => inputs
            .iter()
            .map(|path| read_hdr(path))
            .collect::<Result<Vec<Hdr>, String>>()
            .and_then(|images| add(&images))
            .and_then(|sum| {
                write_hdr(output, &sum)?;
                Ok(format!("{{\"saved\": \"{}\"}}", json_path(output)))
            }),
    };
    match line {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(1)
        }
    }
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let (command, rest) = args.split_first().ok_or("no command")?;
    let words: Vec<&str> = rest.iter().map(String::as_str).collect();
    match (command.as_str(), words.as_slice()) {
        ("tonemap", [input, output, tail @ ..]) => {
            let exposure_ev = match tail {
                [] => 0.0,
                ["--exposure", ev] => ev
                    .parse::<f32>()
                    .ok()
                    .filter(|ev| ev.is_finite())
                    .ok_or(format!("bad exposure '{ev}'"))?,
                _ => return Err("expected [--exposure EV] after the two paths".to_string()),
            };
            return Ok(Command::Tonemap {
                input: input.into(),
                output: output.into(),
                exposure_ev,
            });
        }
        ("down", [input, output, factor]) => {
            let factor = factor
                .parse::<u32>()
                .ok()
                .filter(|&n| n >= 1)
                .ok_or(format!(
                    "bad factor '{factor}', expected a whole number from 1"
                ))?;
            return Ok(Command::Down {
                input: input.into(),
                output: output.into(),
                factor,
            });
        }
        ("autoev", [input]) => return Ok(Command::AutoEv(input.into())),
        ("add", [output, first, rest @ ..]) => {
            return Ok(Command::Add {
                output: output.into(),
                inputs: std::iter::once(first)
                    .chain(rest)
                    .map(PathBuf::from)
                    .collect(),
            });
        }
        ("seq", [reference, test, first, last, tail @ ..]) => {
            let frame = |text: &str| {
                text.parse::<u32>()
                    .map_err(|_| format!("bad frame number '{text}'"))
            };
            let (first, last) = (frame(first)?, frame(last)?);
            if last <= first {
                return Err("the last frame must come after the first".to_string());
            }
            let ages = match tail {
                [] => None,
                ["--ages", prefix] => Some(prefix.to_string()),
                _ => return Err("expected [--ages <prefix>] after the frames".to_string()),
            };
            return Ok(Command::Seq(SeqArgs {
                reference: reference.to_string(),
                test: test.to_string(),
                first,
                last,
                ages,
            }));
        }
        ("tonemap" | "down" | "autoev" | "add" | "seq", _) => {
            return Err(format!("wrong arguments for '{command}'"));
        }
        _ => {}
    }
    // Each other command takes images and one optional flag with a path.
    let flag_name = match command.as_str() {
        "flip" => "--heatmap",
        "furnace" | "regions" => "--marked",
        _ => return Err(format!("unknown command '{command}'")),
    };
    let mut paths = Vec::new();
    let mut flag = None;
    let mut items = rest.iter();
    while let Some(item) = items.next() {
        if item == flag_name {
            let path = items.next().ok_or(format!("{flag_name} needs a path"))?;
            flag = Some(PathBuf::from(path));
        } else if item.starts_with("--") {
            return Err(format!("unknown flag '{item}'"));
        } else {
            paths.push(PathBuf::from(item));
        }
    }
    if command == "regions" {
        let mut items = paths.into_iter();
        let image = items.next().ok_or("expected an image")?;
        let regions = items
            .map(|item| parse_region(&item.to_string_lossy()))
            .collect::<Result<Vec<_>, _>>()?;
        if regions.is_empty() {
            return Err("expected at least one region".to_string());
        }
        return Ok(Command::Regions(RegionsArgs {
            image,
            regions,
            marked: flag,
        }));
    }
    if command == "furnace" {
        let [image] = <[PathBuf; 1]>::try_from(paths)
            .map_err(|paths| format!("expected 1 image, got {}", paths.len()))?;
        return Ok(Command::Furnace(FurnaceArgs {
            image,
            marked: flag,
        }));
    }
    let [reference, test] = <[PathBuf; 2]>::try_from(paths)
        .map_err(|paths| format!("expected 2 images, got {}", paths.len()))?;
    Ok(Command::Flip(FlipArgs {
        reference,
        test,
        heatmap: flag,
    }))
}

fn run_flip(args: &FlipArgs) -> Result<FlipStats, String> {
    let reference = load_rgb(&args.reference)?;
    let test = load_rgb(&args.test)?;
    let error = flip_error(&reference, &test)?;
    if let Some(path) = &args.heatmap {
        let colours = error.apply_color_lut(&nv_flip::magma_lut()).to_vec();
        image::save_buffer(
            path,
            &colours,
            error.width(),
            error.height(),
            image::ColorType::Rgb8,
        )
        .map_err(|e| format!("can't write {}: {e}", path.display()))?;
    }
    Ok(summarize(error.to_vec()))
}

fn load_rgb(path: &Path) -> Result<RgbImage, String> {
    image::open(path)
        .map(|image| image.to_rgb8())
        .map_err(|e| format!("can't read {}: {e}", path.display()))
}

/// FLIP's per-pixel error, from 0 (same) to 1. FLIP reads 8-bit values as sRGB.
fn flip_error(reference: &RgbImage, test: &RgbImage) -> Result<nv_flip::FlipImageFloat, String> {
    if reference.dimensions() != test.dimensions() {
        let (rw, rh) = reference.dimensions();
        let (tw, th) = test.dimensions();
        return Err(format!("sizes differ: {rw}x{rh} vs {tw}x{th}"));
    }
    let (width, height) = reference.dimensions();
    Ok(nv_flip::flip(
        nv_flip::FlipImageRgb8::with_data(width, height, reference.as_raw()),
        nv_flip::FlipImageRgb8::with_data(width, height, test.as_raw()),
        nv_flip::DEFAULT_PIXELS_PER_DEGREE,
    ))
}

/// Mean, nearest-rank p95 and p99, and max of the error values.
fn summarize(mut errors: Vec<f32>) -> FlipStats {
    errors.sort_by(f32::total_cmp);
    let rank = |p: f64| {
        let index = (p * errors.len() as f64).ceil() as usize;
        errors[index.clamp(1, errors.len()) - 1]
    };
    FlipStats {
        mean: errors.iter().map(|&e| f64::from(e)).sum::<f64>() / errors.len() as f64,
        p95: rank(0.95),
        p99: rank(0.99),
        max: errors[errors.len() - 1],
    }
}

// --- The white furnace check.

// The furnace scene's layout. Must match examples/make_spheres.rs (6 x 2 spheres of
// radius 1, centres 2.5 apart, metal on top) and the camera of verify.ps1's
// `furnace` command (`--camera 0,0,2.3,0,0`: head-on, 2.3 units from the grid's
// plane). The renderer scales every scene so its longest side is 3 units, and its
// vertical field of view is 45 degrees.
const FURNACE_COLUMNS: usize = 6;
const FURNACE_ROWS: usize = 2;
const SPHERE_SPACING: f64 = 2.5;
const SPHERE_RADIUS: f64 = 1.0;
const CAMERA_DISTANCE: f64 = 2.3;
const FOV_Y_DEGREES: f64 = 45.0;
/// Only this share of each sphere's radius is measured, so no pixel near its
/// outline (where perspective stretches it a little) counts.
const MEASURED_RADIUS: f64 = 0.8;
/// The background is measured in the top and bottom rows of the image, this share
/// of its height each, where no sphere reaches.
const BACKGROUND_BAND: f64 = 0.15;

/// Each sphere's mean luminance divided by the background's, row by row.
#[derive(Debug)]
struct Furnace {
    /// The background's mean linear luminance, 0 to 1.
    background: f64,
    metal: Vec<f64>,
    dielectric: Vec<f64>,
}

impl Furnace {
    fn to_json(&self) -> String {
        let list = |v: &[f64]| {
            let items: Vec<String> = v.iter().map(|x| format!("{x:.4}")).collect();
            format!("[{}]", items.join(", "))
        };
        let worst = |v: &[f64]| v.iter().map(|x| (x - 1.0).abs()).fold(0.0, f64::max);
        format!(
            "{{\"background\": {:.5}, \"metal\": {}, \"dielectric\": {}, \"worstMetal\": {:.4}, \"worstDielectric\": {:.4}}}",
            self.background,
            list(&self.metal),
            list(&self.dielectric),
            worst(&self.metal),
            worst(&self.dielectric)
        )
    }
}

/// The centre and measured radius, in pixels, of each sphere in a `width` x `height`
/// capture, row by row.
fn sphere_discs(width: u32, height: u32) -> Vec<(f64, f64, f64)> {
    let grid_width = (FURNACE_COLUMNS - 1) as f64 * SPHERE_SPACING + 2.0 * SPHERE_RADIUS;
    let fit = 3.0 / grid_width;
    // Half the height the camera sees in the spheres' plane, in fitted units.
    let half_height = CAMERA_DISTANCE * (FOV_Y_DEGREES.to_radians() / 2.0).tan();
    let aspect = width as f64 / height as f64;
    let pixels_per_unit = height as f64 / 2.0 / half_height;
    let mut discs = Vec::new();
    for row in 0..FURNACE_ROWS {
        for column in 0..FURNACE_COLUMNS {
            let x = (column as f64 - (FURNACE_COLUMNS - 1) as f64 / 2.0) * SPHERE_SPACING * fit;
            let y = ((FURNACE_ROWS - 1) as f64 / 2.0 - row as f64) * SPHERE_SPACING * fit;
            discs.push((
                (x / (half_height * aspect) + 1.0) / 2.0 * width as f64,
                (1.0 - y / half_height) / 2.0 * height as f64,
                SPHERE_RADIUS * fit * pixels_per_unit * MEASURED_RADIUS,
            ));
        }
    }
    discs
}

/// sRGB-encoded 0..255 to linear 0..1.
fn srgb_to_linear(value: u8) -> f64 {
    let s = f64::from(value) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_luminance(pixel: &image::Rgb<u8>) -> f64 {
    let [r, g, b] = pixel.0.map(srgb_to_linear);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Is pixel (`x`, `y`)'s centre inside `disc`?
fn in_disc(x: u32, y: u32, (cx, cy, r): (f64, f64, f64)) -> bool {
    let (dx, dy) = (x as f64 + 0.5 - cx, y as f64 + 0.5 - cy);
    dx * dx + dy * dy <= r * r
}

/// Measures the furnace in `image`. With `marked`, paints the measured pixels of
/// each sphere red and of the background green in it.
fn furnace(image: &RgbImage, mut marked: Option<&mut RgbImage>) -> Result<Furnace, String> {
    let (width, height) = image.dimensions();
    let band = (height as f64 * BACKGROUND_BAND) as u32;
    if band == 0 {
        return Err(format!("the image is too small: {width}x{height}"));
    }
    let (mut sum, mut count) = (0.0, 0u32);
    for y in (0..band).chain(height - band..height) {
        for x in 0..width {
            sum += linear_luminance(image.get_pixel(x, y));
            count += 1;
            if let Some(m) = marked.as_deref_mut() {
                m.put_pixel(x, y, image::Rgb([0, 160, 0]));
            }
        }
    }
    let background = sum / f64::from(count);
    let mut ratios = Vec::new();
    for disc in sphere_discs(width, height) {
        let (cx, cy, r) = disc;
        let (mut sum, mut count) = (0.0, 0u32);
        let y_range = (cy - r).max(0.0) as u32..((cy + r).ceil() as u32).min(height);
        for y in y_range {
            for x in (cx - r).max(0.0) as u32..((cx + r).ceil() as u32).min(width) {
                if in_disc(x, y, disc) {
                    sum += linear_luminance(image.get_pixel(x, y));
                    count += 1;
                    if let Some(m) = marked.as_deref_mut() {
                        m.put_pixel(x, y, image::Rgb([200, 0, 0]));
                    }
                }
            }
        }
        if count == 0 {
            return Err(format!(
                "a sphere at ({cx:.0}, {cy:.0}) is outside the image"
            ));
        }
        ratios.push(sum / f64::from(count) / background);
    }
    let dielectric = ratios.split_off(FURNACE_COLUMNS);
    Ok(Furnace {
        background,
        metal: ratios,
        dielectric,
    })
}

fn run_furnace(args: &FurnaceArgs) -> Result<Furnace, String> {
    let image = load_rgb(&args.image)?;
    let mut marked = args.marked.as_ref().map(|_| image.clone());
    let result = furnace(&image, marked.as_mut())?;
    if let (Some(path), Some(marked)) = (&args.marked, marked) {
        marked
            .save(path)
            .map_err(|e| format!("can't write {}: {e}", path.display()))?;
    }
    Ok(result)
}

// --- Luminance in named rectangles.

/// Parses `<name>=<x>,<y>,<w>,<h>`.
fn parse_region(text: &str) -> Result<Region, String> {
    let bad = || format!("bad region '{text}', expected <name>=<x>,<y>,<w>,<h>");
    let (name, numbers) = text.split_once('=').ok_or_else(bad)?;
    let numbers: Vec<u32> = numbers
        .split(',')
        .map(|n| n.trim().parse().map_err(|_| bad()))
        .collect::<Result<_, _>>()?;
    let [x, y, width, height] = <[u32; 4]>::try_from(numbers).map_err(|_| bad())?;
    if name.is_empty() || width == 0 || height == 0 {
        return Err(bad());
    }
    Ok(Region {
        name: name.to_string(),
        x,
        y,
        width,
        height,
    })
}

/// What `regions` measures in one rectangle.
#[derive(Debug, PartialEq)]
struct RegionStats {
    /// Mean linear luminance, 0 to 1.
    mean: f64,
    /// The 1st percentile (nearest rank) of the linear luminance.
    p1: f64,
    /// The share of pixels with a channel at 255, where the output clipped.
    clipped: f64,
}

/// An image as `regions` measures it: each pixel's linear luminance and whether it
/// clipped.
struct Luminance {
    width: u32,
    height: u32,
    values: Vec<f64>,
    clipped: Vec<bool>,
}

impl Luminance {
    /// An 8-bit sRGB image: 0 to 1, clipped where a channel is 255.
    fn from_rgb(image: &RgbImage) -> Luminance {
        Luminance {
            width: image.width(),
            height: image.height(),
            values: image.pixels().map(linear_luminance).collect(),
            clipped: image.pixels().map(|p| p.0.contains(&255)).collect(),
        }
    }

    /// A raw HDR image: its own units, nothing clipped.
    fn from_hdr(hdr: &Hdr) -> Luminance {
        Luminance {
            width: hdr.width,
            height: hdr.height,
            values: hdr.pixels.iter().map(hdr_luminance).collect(),
            clipped: vec![false; hdr.pixels.len()],
        }
    }
}

fn region_stats(image: &Luminance, region: &Region) -> Result<RegionStats, String> {
    let (width, height) = (image.width, image.height);
    if region.x + region.width > width || region.y + region.height > height {
        return Err(format!(
            "region '{}' is outside the {width}x{height} image",
            region.name
        ));
    }
    let mut values = Vec::new();
    let mut clipped = 0u32;
    for y in region.y..region.y + region.height {
        for x in region.x..region.x + region.width {
            let i = (y * width + x) as usize;
            values.push(image.values[i]);
            clipped += u32::from(image.clipped[i]);
        }
    }
    let count = values.len() as f64;
    let mean = values.iter().sum::<f64>() / count;
    values.sort_by(f64::total_cmp);
    let rank = ((0.01 * count).ceil() as usize).clamp(1, values.len());
    Ok(RegionStats {
        mean,
        p1: values[rank - 1],
        clipped: f64::from(clipped) / count,
    })
}

fn run_regions(args: &RegionsArgs) -> Result<String, String> {
    // A raw HDR image is marked on its AgX tone mapped copy.
    let (luminance, image) = if is_hdr(&args.image) {
        let hdr = read_hdr(&args.image)?;
        (Luminance::from_hdr(&hdr), tonemap(&hdr, 0.0))
    } else {
        let image = load_rgb(&args.image)?;
        (Luminance::from_rgb(&image), image)
    };
    let mut items = Vec::new();
    for region in &args.regions {
        let s = region_stats(&luminance, region)?;
        items.push(format!(
            "\"{}\": {{\"mean\": {:.5}, \"p1\": {:.5}, \"clipped\": {:.5}}}",
            region.name, s.mean, s.p1, s.clipped
        ));
    }
    if let Some(path) = &args.marked {
        let mut marked = image.clone();
        let red = image::Rgb([255, 0, 0]);
        for r in &args.regions {
            let (right, bottom) = (r.x + r.width - 1, r.y + r.height - 1);
            for x in r.x..=right {
                marked.put_pixel(x, r.y, red);
                marked.put_pixel(x, bottom, red);
            }
            for y in r.y..=bottom {
                marked.put_pixel(r.x, y, red);
                marked.put_pixel(right, y, red);
            }
        }
        marked
            .save(path)
            .map_err(|e| format!("can't write {}: {e}", path.display()))?;
    }
    Ok(format!("{{{}}}", items.join(", ")))
}

// --- Raw HDR files, tone mapping, box filtering and auto exposure.

/// A raw HDR image as the renderer's `--capture-hdr` and `--reference` write it:
/// width and height as little-endian `u32`, then RGBA `f32` per pixel, top row first.
#[derive(Debug, PartialEq)]
struct Hdr {
    width: u32,
    height: u32,
    pixels: Vec<[f32; 4]>,
}

fn is_hdr(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("hdr"))
}

fn read_hdr(path: &Path) -> Result<Hdr, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    let bad = || format!("{} is not a raw HDR file", path.display());
    let (size, data) = bytes.split_first_chunk::<8>().ok_or_else(bad)?;
    let width = u32::from_le_bytes([size[0], size[1], size[2], size[3]]);
    let height = u32::from_le_bytes([size[4], size[5], size[6], size[7]]);
    if width == 0 || height == 0 || data.len() as u64 != u64::from(width) * u64::from(height) * 16 {
        return Err(bad());
    }
    let (floats, _) = data.as_chunks::<4>();
    let floats: Vec<f32> = floats.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let (pixels, _) = floats.as_chunks::<4>();
    Ok(Hdr {
        width,
        height,
        pixels: pixels.to_vec(),
    })
}

fn write_hdr(path: &Path, hdr: &Hdr) -> Result<(), String> {
    let mut bytes = Vec::with_capacity(8 + hdr.pixels.len() * 16);
    bytes.extend_from_slice(&hdr.width.to_le_bytes());
    bytes.extend_from_slice(&hdr.height.to_le_bytes());
    for value in hdr.pixels.iter().flatten() {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    std::fs::write(path, bytes).map_err(|e| format!("can't write {}: {e}", path.display()))
}

fn hdr_luminance(p: &[f32; 4]) -> f64 {
    0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])
}

/// The renderer's tone mapping pass on the CPU: the compensation, then AgX, then the
/// sRGB encoding of the output texture.
fn tonemap(hdr: &Hdr, exposure_ev: f32) -> RgbImage {
    let tone = tonemap::Tone {
        curve: tonemap::ToneCurve::AgX,
        ev100: tonemap::Ev100::Manual(15.0),
        exposure_ev,
    };
    RgbImage::from_fn(hdr.width, hdr.height, |x, y| {
        let [r, g, b, _] = hdr.pixels[(y * hdr.width + x) as usize];
        image::Rgb(tone.map([r, g, b]).map(tonemap::srgb_encode))
    })
}

/// The pixel by pixel sum of `images`, which must all have one size.
fn add(images: &[Hdr]) -> Result<Hdr, String> {
    let (first, rest) = images.split_first().ok_or("no images to add")?;
    let mut sum = Hdr {
        width: first.width,
        height: first.height,
        pixels: first.pixels.clone(),
    };
    for image in rest {
        if (image.width, image.height) != (sum.width, sum.height) {
            return Err(format!(
                "sizes differ: {}x{} and {}x{}",
                sum.width, sum.height, image.width, image.height
            ));
        }
        for (s, p) in sum.pixels.iter_mut().zip(&image.pixels) {
            for (a, b) in s.iter_mut().zip(p) {
                *a += b;
            }
        }
    }
    Ok(sum)
}

/// Each `factor` x `factor` block of pixels averaged into one.
fn down(hdr: &Hdr, factor: u32) -> Result<Hdr, String> {
    if factor == 0 || !hdr.width.is_multiple_of(factor) || !hdr.height.is_multiple_of(factor) {
        return Err(format!(
            "{}x{} does not divide by {factor}",
            hdr.width, hdr.height
        ));
    }
    let (width, height) = (hdr.width / factor, hdr.height / factor);
    let scale = 1.0 / (factor * factor) as f32;
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0.0f32; 4];
            for dy in 0..factor {
                for dx in 0..factor {
                    let p = hdr.pixels[((y * factor + dy) * hdr.width + x * factor + dx) as usize];
                    for (s, v) in sum.iter_mut().zip(p) {
                        *s += v;
                    }
                }
            }
            pixels.push(sum.map(|s| s * scale));
        }
    }
    Ok(Hdr {
        width,
        height,
        pixels,
    })
}

/// The darkest luminance `autoev` counts, so black pixels don't pull the log
/// average to zero.
const AUTOEV_FLOOR: f64 = 1e-4;
/// The luminance the log average is moved to, mid grey.
const AUTOEV_KEY: f64 = 0.18;

/// The geometric mean of the luminance and the exposure compensation, in stops,
/// that moves it to mid grey (phase 3's auto exposure score).
fn autoev(hdr: &Hdr) -> (f64, f64) {
    let sum: f64 = hdr
        .pixels
        .iter()
        .map(|p| hdr_luminance(p).max(AUTOEV_FLOOR).ln())
        .sum();
    let log_average = (sum / hdr.pixels.len() as f64).exp();
    (log_average, (AUTOEV_KEY / log_average).log2())
}

// --- Frame sequences (TAA in motion).

/// Ages from 0 to this minus 1 are scored one by one; older pixels together.
const AGE_BINS: usize = 16;

fn frame_path(prefix: &str, frame: u32, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{prefix}_{frame:03}{suffix}.png"))
}

/// The per-pixel FLIP of `test` against `reference`.
fn frame_errors(reference: &Path, test: &Path) -> Result<Vec<f32>, String> {
    Ok(flip_error(&load_rgb(reference)?, &load_rgb(test)?)?.to_vec())
}

fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    let n = values.len() as f64;
    values.sum::<f64>() / n
}

fn mean_flip_of(reference: &Path, test: &Path) -> Result<f64, String> {
    Ok(mean(
        frame_errors(reference, test)?.iter().map(|&e| f64::from(e)),
    ))
}

/// Adds each pixel's error to the bin of its age: `(sum, count)` per age, the last bin
/// for every age from `AGE_BINS` on.
fn add_by_age(bins: &mut [(f64, u64)], ages: &[u8], errors: &[f32]) {
    for (&age, &error) in ages.iter().zip(errors) {
        let bin = &mut bins[usize::from(age).min(AGE_BINS)];
        bin.0 += f64::from(error);
        bin.1 += 1;
    }
}

fn run_seq(args: &SeqArgs) -> Result<String, String> {
    let mut errors = Vec::new();
    let mut flickers = Vec::new();
    let mut reference_flickers = Vec::new();
    let mut by_age = vec![(0.0f64, 0u64); AGE_BINS + 1];
    for i in args.first..=args.last {
        let (reference, test) = (
            frame_path(&args.reference, i, ""),
            frame_path(&args.test, i, ""),
        );
        let pixels = frame_errors(&reference, &test)?;
        errors.push(mean(pixels.iter().map(|&e| f64::from(e))));
        if i < args.last {
            flickers.push(mean_flip_of(&test, &frame_path(&args.test, i + 1, ""))?);
            reference_flickers.push(mean_flip_of(
                &reference,
                &frame_path(&args.reference, i + 1, ""),
            )?);
        }
        if let Some(prefix) = &args.ages {
            let path = frame_path(prefix, i, ".age");
            let ages = image::open(&path)
                .map_err(|e| format!("can't read {}: {e}", path.display()))?
                .to_luma8();
            if ages.as_raw().len() != pixels.len() {
                return Err(format!("{} has another size", path.display()));
            }
            add_by_age(&mut by_age, ages.as_raw(), &pixels);
        }
    }
    let list = |v: &[f64]| {
        v.iter()
            .map(|x| format!("{x:.6}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut line = format!(
        "{{\"error\": {:.6}, \"flicker\": {:.6}, \"referenceFlicker\": {:.6}, \"errors\": [{}], \"flickers\": [{}]",
        mean(errors.iter().copied()),
        mean(flickers.iter().copied()),
        mean(reference_flickers.iter().copied()),
        list(&errors),
        list(&flickers)
    );
    if args.ages.is_some() {
        let bins: Vec<String> = by_age
            .iter()
            .map(|&(sum, count)| {
                let error = if count > 0 { sum / count as f64 } else { 0.0 };
                format!("[{error:.6}, {count}]")
            })
            .collect();
        line += &format!(", \"errorByAge\": [{}]", bins.join(", "));
    }
    Ok(line + "}")
}

/// A path for a JSON string: backslashes doubled.
fn json_path(path: &Path) -> String {
    path.display().to_string().replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient() -> RgbImage {
        RgbImage::from_fn(64, 64, |x, y| image::Rgb([x as u8 * 3, y as u8 * 3, 100]))
    }

    fn mean_flip(a: &RgbImage, b: &RgbImage) -> f64 {
        summarize(flip_error(a, b).unwrap().to_vec()).mean
    }

    #[test]
    fn an_image_against_itself_scores_zero() {
        let image = gradient();
        let stats = summarize(flip_error(&image, &image).unwrap().to_vec());
        assert_eq!(stats.mean, 0.0);
        assert_eq!(stats.max, 0.0);
    }

    #[test]
    fn one_channel_shifted_by_64_scores_above_0_1() {
        let image = gradient();
        let mut shifted = image.clone();
        for pixel in shifted.pixels_mut() {
            pixel[0] = pixel[0].saturating_add(64);
        }
        let mean = mean_flip(&image, &shifted);
        assert!(mean > 0.1, "mean FLIP {mean}");
    }

    #[test]
    fn different_sizes_are_an_error() {
        let small = RgbImage::new(32, 32);
        assert!(flip_error(&gradient(), &small).is_err());
    }

    #[test]
    fn summarize_uses_nearest_rank_percentiles() {
        let errors: Vec<f32> = (1..=100).rev().map(|i| i as f32 / 100.0).collect();
        let stats = summarize(errors);
        assert!((stats.mean - 0.505).abs() < 1e-6);
        assert_eq!((stats.p95, stats.p99, stats.max), (0.95, 0.99, 1.0));
    }

    #[test]
    fn parses_flip_with_and_without_heatmap() {
        let args =
            |items: &[&str]| parse_args(&items.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            args(&["flip", "a.png", "b.png", "--heatmap", "h.png"]),
            Ok(Command::Flip(FlipArgs {
                reference: "a.png".into(),
                test: "b.png".into(),
                heatmap: Some("h.png".into()),
            }))
        );
        assert_eq!(
            args(&["flip", "a.png", "b.png"]),
            Ok(Command::Flip(FlipArgs {
                reference: "a.png".into(),
                test: "b.png".into(),
                heatmap: None,
            }))
        );
        assert!(args(&[]).is_err());
        assert!(args(&["diff", "a.png", "b.png"]).is_err());
        assert!(args(&["flip", "a.png"]).is_err());
        assert!(args(&["flip", "a.png", "b.png", "--heatmap"]).is_err());
        assert!(args(&["flip", "a.png", "b.png", "--size", "1"]).is_err());
        assert!(args(&["flip", "a.png", "b.png", "--marked", "m.png"]).is_err());
    }

    #[test]
    fn parses_furnace_with_and_without_marked() {
        let args =
            |items: &[&str]| parse_args(&items.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            args(&["furnace", "f.png", "--marked", "m.png"]),
            Ok(Command::Furnace(FurnaceArgs {
                image: "f.png".into(),
                marked: Some("m.png".into()),
            }))
        );
        assert_eq!(
            args(&["furnace", "f.png"]),
            Ok(Command::Furnace(FurnaceArgs {
                image: "f.png".into(),
                marked: None,
            }))
        );
        assert!(args(&["furnace"]).is_err());
        assert!(args(&["furnace", "a.png", "b.png"]).is_err());
        assert!(args(&["furnace", "f.png", "--heatmap", "h.png"]).is_err());
    }

    #[test]
    fn a_flat_image_is_a_perfect_furnace() {
        let image = RgbImage::from_pixel(1280, 720, image::Rgb([188, 188, 188]));
        let result = furnace(&image, None).unwrap();
        assert!((result.background - srgb_to_linear(188)).abs() < 1e-9);
        assert!(result.metal.iter().all(|&r| (r - 1.0).abs() < 1e-9));
        assert!(result.dielectric.iter().all(|&r| (r - 1.0).abs() < 1e-9));
    }

    #[test]
    fn a_brighter_sphere_shows_in_its_own_place_only() {
        // Brighten everything inside the fourth dielectric sphere's measured disc.
        let mut image = RgbImage::from_pixel(1280, 720, image::Rgb([188, 188, 188]));
        let disc = sphere_discs(1280, 720)[6 + 3];
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            if in_disc(x, y, disc) {
                *pixel = image::Rgb([190, 190, 190]);
            }
        }
        let result = furnace(&image, None).unwrap();
        let expected = srgb_to_linear(190) / srgb_to_linear(188);
        assert!((result.dielectric[3] - expected).abs() < 1e-9);
        assert!(result.metal.iter().all(|&r| (r - 1.0).abs() < 1e-9));
        for (i, &r) in result.dielectric.iter().enumerate() {
            assert!(i == 3 || (r - 1.0).abs() < 1e-9, "dielectric {i}: {r}");
        }
    }

    #[test]
    fn sphere_discs_follow_the_layout() {
        // Six columns, symmetric about the image centre, top row metal.
        let discs = sphere_discs(1280, 720);
        assert_eq!(discs.len(), 12);
        assert!((discs[0].0 + discs[5].0 - 1280.0).abs() < 1e-9);
        assert!((discs[0].1 + discs[6].1 - 720.0).abs() < 1e-9);
        assert!(discs[0].1 < 360.0 && discs[0].1 > 720.0 * BACKGROUND_BAND);
        assert!(discs.iter().all(|d| d.0 - d.2 > 0.0 && d.0 + d.2 < 1280.0));
    }

    #[test]
    fn parses_regions() {
        let args =
            |items: &[&str]| parse_args(&items.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            args(&["regions", "a.png", "arcade=1,2,30,40", "--marked", "m.png"]),
            Ok(Command::Regions(RegionsArgs {
                image: "a.png".into(),
                regions: vec![Region {
                    name: "arcade".into(),
                    x: 1,
                    y: 2,
                    width: 30,
                    height: 40,
                }],
                marked: Some("m.png".into()),
            }))
        );
        assert!(args(&["regions", "a.png"]).is_err());
        assert!(args(&["regions", "a.png", "x=1,2,3"]).is_err());
        assert!(args(&["regions", "a.png", "x=1,2,0,4"]).is_err());
        assert!(args(&["regions", "a.png", "=1,2,3,4"]).is_err());
    }

    #[test]
    fn region_stats_measure_only_their_rectangle() {
        // Left half black, right half white (255, so clipped).
        let image = RgbImage::from_fn(8, 4, |x, _| image::Rgb([if x < 4 { 0 } else { 255 }; 3]));
        let region = |x, width| Region {
            name: "r".into(),
            x,
            y: 0,
            width,
            height: 4,
        };
        let image = Luminance::from_rgb(&image);
        let s = region_stats(&image, &region(4, 4)).unwrap();
        assert!((s.mean - 1.0).abs() < 1e-6 && (s.p1 - 1.0).abs() < 1e-6);
        assert_eq!(s.clipped, 1.0);
        let s = region_stats(&image, &region(2, 4)).unwrap();
        assert!((s.mean - 0.5).abs() < 1e-6 && s.p1 == 0.0 && s.clipped == 0.5);
        assert!(region_stats(&image, &region(6, 4)).is_err());
    }

    fn hdr(width: u32, height: u32, f: impl Fn(u32, u32) -> f32) -> Hdr {
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let v = f(x, y);
                pixels.push([v, v, v, 1.0]);
            }
        }
        Hdr {
            width,
            height,
            pixels,
        }
    }

    #[test]
    fn hdr_files_read_back_what_was_written() {
        let path = std::env::temp_dir().join(format!("imgcheck_hdr_{}.hdr", std::process::id()));
        let image = hdr(3, 2, |x, y| x as f32 - 0.5 * y as f32);
        write_hdr(&path, &image).unwrap();
        let back = read_hdr(&path);
        // A file one byte short is not a raw HDR file.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.pop();
        std::fs::write(&path, bytes).unwrap();
        let short = read_hdr(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(back, Ok(image));
        assert!(short.is_err());
    }

    #[test]
    fn down_averages_each_block() {
        let image = hdr(4, 2, |x, y| (x + 4 * y) as f32);
        let small = down(&image, 2).unwrap();
        assert_eq!((small.width, small.height), (2, 1));
        // (0 + 1 + 4 + 5) / 4 and (2 + 3 + 6 + 7) / 4.
        assert_eq!(
            small.pixels,
            vec![[2.5, 2.5, 2.5, 1.0], [4.5, 4.5, 4.5, 1.0]]
        );
        assert_eq!(down(&image, 1).unwrap(), image);
        assert!(down(&image, 3).is_err());
    }

    #[test]
    fn add_sums_images_of_one_size() {
        let parse =
            |items: &[&str]| parse_args(&items.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let a = hdr(2, 1, |x, _| x as f32);
        let b = hdr(2, 1, |_, _| 0.5);
        let sum = add(&[a, b]).unwrap();
        assert_eq!(sum.pixels, vec![[0.5, 0.5, 0.5, 2.0], [1.5, 1.5, 1.5, 2.0]]);
        assert!(add(&[hdr(2, 1, |_, _| 0.0), hdr(1, 2, |_, _| 0.0)]).is_err());
        assert_eq!(
            parse(&["add", "s.hdr", "a.hdr", "b.hdr"]),
            Ok(Command::Add {
                output: "s.hdr".into(),
                inputs: vec!["a.hdr".into(), "b.hdr".into()],
            })
        );
        assert!(parse(&["add", "s.hdr"]).is_err());
    }

    #[test]
    fn autoev_moves_the_log_average_to_mid_grey() {
        // Half the pixels 0.09, half 0.36: the geometric mean is 0.18, so 0 stops.
        let (average, ev) = autoev(&hdr(2, 1, |x, _| if x == 0 { 0.09 } else { 0.36 }));
        assert!(
            (average - 0.18).abs() < 1e-6 && ev.abs() < 1e-5,
            "{average} {ev}"
        );
        // Twice as dark wants one stop more; black counts as the floor, not as 0.
        let (_, ev) = autoev(&hdr(1, 1, |_, _| 0.09));
        assert!((ev - 1.0).abs() < 1e-5);
        let (average, _) = autoev(&hdr(1, 1, |_, _| 0.0));
        assert!((average - AUTOEV_FLOOR).abs() < 1e-12);
    }

    #[test]
    fn tonemap_matches_the_renderer_curve_and_exposure() {
        let image = hdr(2, 1, |x, _| if x == 0 { 0.0 } else { 0.18 });
        let png = tonemap(&image, 0.0);
        let grey = tonemap::ToneCurve::AgX
            .apply([0.18; 3])
            .map(tonemap::srgb_encode);
        assert_eq!(png.get_pixel(1, 0).0, grey);
        // +1 stop of 0.09 is 0.18.
        let png = tonemap(&hdr(1, 1, |_, _| 0.09), 1.0);
        assert_eq!(png.get_pixel(0, 0).0, grey);
    }

    #[test]
    fn hdr_regions_measure_raw_luminance() {
        let image = Luminance::from_hdr(&hdr(4, 1, |x, _| x as f32 * 10.0));
        let region = Region {
            name: "r".into(),
            x: 2,
            y: 0,
            width: 2,
            height: 1,
        };
        let s = region_stats(&image, &region).unwrap();
        assert!((s.mean - 25.0).abs() < 1e-4 && (s.p1 - 20.0).abs() < 1e-4);
        assert_eq!(s.clipped, 0.0);
    }

    #[test]
    fn parses_tonemap_down_and_autoev() {
        let args =
            |items: &[&str]| parse_args(&items.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            args(&["tonemap", "a.hdr", "a.png", "--exposure", "-1.5"]),
            Ok(Command::Tonemap {
                input: "a.hdr".into(),
                output: "a.png".into(),
                exposure_ev: -1.5,
            })
        );
        assert_eq!(
            args(&["tonemap", "a.hdr", "a.png"]),
            Ok(Command::Tonemap {
                input: "a.hdr".into(),
                output: "a.png".into(),
                exposure_ev: 0.0,
            })
        );
        assert_eq!(
            args(&["down", "a.hdr", "b.hdr", "4"]),
            Ok(Command::Down {
                input: "a.hdr".into(),
                output: "b.hdr".into(),
                factor: 4,
            })
        );
        assert_eq!(
            args(&["autoev", "a.hdr"]),
            Ok(Command::AutoEv("a.hdr".into()))
        );
        assert!(args(&["tonemap", "a.hdr"]).is_err());
        assert!(args(&["tonemap", "a.hdr", "a.png", "--exposure", "inf"]).is_err());
        assert!(args(&["tonemap", "a.hdr", "a.png", "--marked", "m.png"]).is_err());
        assert!(args(&["down", "a.hdr", "b.hdr", "0"]).is_err());
        assert!(args(&["down", "a.hdr", "b.hdr"]).is_err());
        assert!(args(&["autoev"]).is_err());
        assert!(args(&["autoev", "a.hdr", "b.hdr"]).is_err());
    }
    #[test]
    fn parses_seq_with_and_without_ages() {
        let args =
            |items: &[&str]| parse_args(&items.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            args(&["seq", "ss/f", "taa/f", "8", "23", "--ages", "native/f"]),
            Ok(Command::Seq(SeqArgs {
                reference: "ss/f".into(),
                test: "taa/f".into(),
                first: 8,
                last: 23,
                ages: Some("native/f".into()),
            }))
        );
        assert!(matches!(
            args(&["seq", "a", "b", "0", "1"]),
            Ok(Command::Seq(SeqArgs { ages: None, .. }))
        ));
        for bad in [
            &["seq", "a", "b", "3"][..],
            &["seq", "a", "b", "3", "3"],
            &["seq", "a", "b", "x", "4"],
            &["seq", "a", "b", "0", "4", "--ages"],
            &["seq", "a", "b", "0", "4", "--marked", "m"],
        ] {
            assert!(args(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn seq_scores_each_frame_and_sorts_errors_by_age() {
        // Three frames: the test is the reference except one changed pixel each frame,
        // aged by frame number.
        let dir = std::env::temp_dir().join(format!("imgcheck_seq_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let prefix = |name: &str| dir.join(name).display().to_string();
        for i in 0..3u32 {
            let reference = gradient();
            let mut test = reference.clone();
            test.put_pixel(i, 0, image::Rgb([255, 0, 255]));
            reference.save(frame_path(&prefix("ref"), i, "")).unwrap();
            test.save(frame_path(&prefix("test"), i, "")).unwrap();
            let ages = image::GrayImage::from_fn(64, 64, |x, _| {
                image::Luma([if x < 3 { i as u8 } else { 255 }])
            });
            ages.save(frame_path(&prefix("age"), i, ".age")).unwrap();
        }
        let seq = SeqArgs {
            reference: prefix("ref"),
            test: prefix("test"),
            first: 0,
            last: 2,
            ages: Some(prefix("age")),
        };
        let line = run_seq(&seq).unwrap();
        let missing = run_seq(&SeqArgs { last: 3, ..seq });
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(missing.is_err());
        let field = |name: &str| {
            let start = line.find(&format!("\"{name}\": ")).unwrap() + name.len() + 4;
            line[start..]
                .split([',', '}'])
                .next()
                .unwrap()
                .trim()
                .parse::<f64>()
                .unwrap()
        };
        // One pixel of 4096 differs, so each frame's error is small but not zero.
        assert!(field("error") > 0.0 && field("error") < 0.01, "{line}");
        // The reference does not change from frame to frame.
        assert_eq!(field("referenceFlicker"), 0.0, "{line}");
        assert!(field("flicker") > 0.0, "{line}");
        // Frame i gives its first three columns age i (192 pixels), the rest the last
        // bin.
        let bins = &line[line.find("errorByAge").unwrap()..];
        assert_eq!(bins.matches(", 192]").count(), 3, "{line}");
        assert!(
            bins.ends_with(&format!(", {}]]}}", 3 * (64 * 64 - 192))),
            "{line}"
        );
    }
}
