//! Image checks for verification, a dev tool that is not part of the renderer.
//!
//! `imgcheck flip <a.png> <b.png> [--heatmap <out.png>]` scores how different two
//! images of the same size look with NVIDIA's FLIP (`a` is the reference) and prints
//! the mean, p95, p99 and max of the per-pixel error as one JSON line. The heatmap
//! shows the error per pixel with the magma colour map (black is no error).
//!
//! Only this binary uses `nv-flip`, which compiles FLIP's C++ code, so the renderer
//! exe links none of it.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use image::RgbImage;

const USAGE: &str = "usage: imgcheck flip <a.png> <b.png> [--heatmap <out.png>]";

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
    let args = match parse_args(&args) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("error: {message}. {USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(stats) => {
            println!(
                "{{\"mean\": {:.6}, \"p95\": {:.6}, \"p99\": {:.6}, \"max\": {:.6}}}",
                stats.mean, stats.p95, stats.p99, stats.max
            );
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(1)
        }
    }
}

fn parse_args(args: &[String]) -> Result<FlipArgs, String> {
    let (command, rest) = args.split_first().ok_or("no command")?;
    if command != "flip" {
        return Err(format!("unknown command '{command}'"));
    }
    let mut paths = Vec::new();
    let mut heatmap = None;
    let mut items = rest.iter();
    while let Some(item) = items.next() {
        if item == "--heatmap" {
            let path = items.next().ok_or("--heatmap needs a path")?;
            heatmap = Some(PathBuf::from(path));
        } else if item.starts_with("--") {
            return Err(format!("unknown flag '{item}'"));
        } else {
            paths.push(PathBuf::from(item));
        }
    }
    let [reference, test] = <[PathBuf; 2]>::try_from(paths)
        .map_err(|paths| format!("expected 2 images, got {}", paths.len()))?;
    Ok(FlipArgs {
        reference,
        test,
        heatmap,
    })
}

fn run(args: &FlipArgs) -> Result<FlipStats, String> {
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
            Ok(FlipArgs {
                reference: "a.png".into(),
                test: "b.png".into(),
                heatmap: Some("h.png".into()),
            })
        );
        assert_eq!(args(&["flip", "a.png", "b.png"]).unwrap().heatmap, None);
        assert!(args(&[]).is_err());
        assert!(args(&["diff", "a.png", "b.png"]).is_err());
        assert!(args(&["flip", "a.png"]).is_err());
        assert!(args(&["flip", "a.png", "b.png", "--heatmap"]).is_err());
        assert!(args(&["flip", "a.png", "b.png", "--size", "1"]).is_err());
    }
}
