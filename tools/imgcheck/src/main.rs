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
//! each rectangle's outline drawn in red.
//!
//! Only this binary uses `nv-flip`, which compiles FLIP's C++ code, so the renderer
//! exe links none of it.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use image::RgbImage;

const USAGE: &str = "usage: imgcheck flip <a.png> <b.png> [--heatmap <out.png>] | imgcheck furnace <png> [--marked <out.png>] | imgcheck regions <png> <name>=<x>,<y>,<w>,<h>... [--marked <out.png>]";

#[derive(Debug, PartialEq)]
enum Command {
    Flip(FlipArgs),
    Furnace(FurnaceArgs),
    Regions(RegionsArgs),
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
    // Each command takes images and one optional flag with a path.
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

fn region_stats(image: &RgbImage, region: &Region) -> Result<RegionStats, String> {
    let (width, height) = image.dimensions();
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
            let pixel = image.get_pixel(x, y);
            values.push(linear_luminance(pixel));
            clipped += u32::from(pixel.0.contains(&255));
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
    let image = load_rgb(&args.image)?;
    let mut items = Vec::new();
    for region in &args.regions {
        let s = region_stats(&image, region)?;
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
        let s = region_stats(&image, &region(4, 4)).unwrap();
        assert!((s.mean - 1.0).abs() < 1e-6 && (s.p1 - 1.0).abs() < 1e-6);
        assert_eq!(s.clipped, 1.0);
        let s = region_stats(&image, &region(2, 4)).unwrap();
        assert!((s.mean - 0.5).abs() < 1e-6 && s.p1 == 0.0 && s.clipped == 0.5);
        assert!(region_stats(&image, &region(6, 4)).is_err());
    }
}
