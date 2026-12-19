mod capture;
mod math;
mod obj;
mod renderer;
mod scene;
mod timing;
mod vertex;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use renderer::WindowRenderer;
use scene::Scene;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowId};

const USAGE: &str = "usage: rust_gpu_renderer [--capture <out.png> [--size WxH] [--time SECONDS] | --bench <frames> [--size WxH]] [--grid N]";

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
}

/// What the program should do, read from the command line.
#[derive(Debug, PartialEq)]
enum Mode {
    /// Open a window and draw the spinning model (no arguments).
    Window,
    /// Draw one frame into a PNG file, without a window.
    Capture {
        out: PathBuf,
        width: u32,
        height: u32,
        time: f32,
    },
    /// Draw many frames without a window and print how long they took.
    Bench {
        frames: u32,
        width: u32,
        height: u32,
    },
}

/// Turns the command-line arguments (without the program name) into `Args`.
///
/// All checks on the arguments happen here, so the rest of the program can trust
/// the values. Returns a short message saying what is wrong if an argument is bad.
fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut out: Option<PathBuf> = None;
    let mut size: Option<(u32, u32)> = None;
    let mut time: Option<f32> = None;
    let mut frames: Option<u32> = None;
    let mut grid: Option<u32> = None;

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
        match flag.as_str() {
            "--capture" => out = Some(PathBuf::from(value()?)),
            "--size" => size = Some(parse_size(value()?)?),
            "--time" => time = Some(parse_time(value()?)?),
            "--bench" => frames = Some(parse_frames(value()?)?),
            "--grid" => grid = Some(parse_grid(value()?)?),
            _ => return Err(format!("unknown argument '{flag}'")),
        }
    }

    let (width, height) = size.unwrap_or((800, 600));
    // Matching on a tuple checks every combination of the two mode flags in one place.
    let mode = match (out, frames) {
        (Some(_), Some(_)) => Err("--capture and --bench can't be used together".to_string()),
        (Some(out), None) => Ok(Mode::Capture {
            out,
            width,
            height,
            time: time.unwrap_or(0.0),
        }),
        (None, Some(_)) if time.is_some() => Err("--time doesn't work with --bench".to_string()),
        (None, Some(frames)) => Ok(Mode::Bench {
            frames,
            width,
            height,
        }),
        (None, None) if size.is_some() || time.is_some() => {
            Err("--size and --time only work with --capture or --bench".to_string())
        }
        (None, None) => Ok(Mode::Window),
    }?;
    Ok(Args { mode, grid })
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

/// Reads a time in seconds like "1" or "2.5".
fn parse_time(text: &str) -> Result<f32, String> {
    match text.parse::<f32>() {
        // `parse` also accepts "inf" and "NaN", which make no sense as a time.
        Ok(t) if t.is_finite() => Ok(t),
        _ => Err(format!(
            "bad --time '{text}', expected seconds like 1 or 2.5"
        )),
    }
}

/// Our app state. winit calls the methods below when something happens
/// (the app starts, the window resizes, the window needs redrawing, ...).
///
/// `renderer` is an `Option` because we can't create the window until winit
/// calls `resumed`, so it starts out as `None`. The scene is loaded before that,
/// and waits here until the renderer can upload it.
struct App {
    scene: Scene,
    renderer: Option<WindowRenderer>,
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
        let renderer = pollster::block_on(WindowRenderer::new(window.clone(), &self.scene));
        self.renderer = Some(renderer);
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
            WindowEvent::RedrawRequested => renderer.render(),
            _ => {}
        }
    }
}

/// Loads the model as a scene and prints its size. With `grid`, the scene's one
/// instance is replaced by a grid of `grid` x `grid` copies.
fn load_scene(grid: Option<u32>) -> Result<Scene, String> {
    let mut scene = obj::load(Path::new(MODEL_PATH))?;
    // Totals over all meshes. Each mesh is counted once, however many instances use it.
    let vertices: usize = scene.meshes.iter().map(|m| m.vertices.len()).sum();
    let triangles: usize = scene.meshes.iter().map(|m| m.indices.len() / 3).sum();
    println!("Loaded {MODEL_PATH}: {vertices} vertices, {triangles} triangles");

    if let Some(n) = grid {
        scene.set_grid(n);
        println!("Grid: {n} x {n} = {} instances", scene.instances.len());
    }
    Ok(scene)
}

fn run_window(scene: Scene) {
    let event_loop = EventLoop::new().expect("failed to create event loop");
    let mut app = App {
        scene,
        renderer: None,
    };
    event_loop.run_app(&mut app).expect("event loop failed");
}

fn run_capture(scene: &Scene, out: &Path, width: u32, height: u32, time: f32) {
    match capture::capture(scene, out, width, height, time) {
        Ok(()) => println!("Saved {} ({width}x{height}, t={time})", out.display()),
        Err(e) => {
            eprintln!("capture failed: {e}");
            std::process::exit(1);
        }
    }
}

fn run_bench(scene: &Scene, frames: u32, width: u32, height: u32) {
    if let Err(e) = capture::bench(scene, frames, width, height) {
        eprintln!("bench failed: {e}");
        std::process::exit(1);
    }
}

fn main() {
    // Prints wgpu warnings and errors. Set RUST_LOG=info for more detail.
    env_logger::init();

    // `skip(1)` drops the first item, which is the program's own path.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Args { mode, grid } = match parse_args(&args) {
        Ok(args) => args,
        Err(e) => {
            // Exit code 2 is the usual code for "wrong command-line arguments".
            eprintln!("error: {e}. {USAGE}");
            std::process::exit(2);
        }
    };

    let scene = match load_scene(grid) {
        Ok(scene) => scene,
        Err(e) => {
            eprintln!("failed to load the model: {e}");
            std::process::exit(1);
        }
    };

    match mode {
        Mode::Window => run_window(scene),
        Mode::Capture {
            out,
            width,
            height,
            time,
        } => run_capture(&scene, &out, width, height, time),
        Mode::Bench {
            frames,
            width,
            height,
        } => run_bench(&scene, frames, width, height),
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

    #[test]
    fn no_args_is_window_mode() {
        assert_eq!(
            parse_all(&[]),
            Ok(Args {
                mode: Mode::Window,
                grid: None,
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
            })
        );
        assert_eq!(
            parse_all(&["--capture", "a.png", "--grid", "1"]),
            Ok(Args {
                mode: Mode::Capture {
                    out: PathBuf::from("a.png"),
                    width: 800,
                    height: 600,
                    time: 0.0,
                },
                grid: Some(1),
            })
        );
        assert_eq!(
            parse_all(&["--grid", "32", "--bench", "10"]),
            Ok(Args {
                mode: Mode::Bench {
                    frames: 10,
                    width: 800,
                    height: 600,
                },
                grid: Some(32),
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
                out: PathBuf::from("a.png"),
                width: 800,
                height: 600,
                time: 0.0,
            })
        );
    }

    #[test]
    fn capture_reads_size_and_time_in_any_order() {
        assert_eq!(
            parse(&["--time", "1.5", "--capture", "a.png", "--size", "320x200"]),
            Ok(Mode::Capture {
                out: PathBuf::from("a.png"),
                width: 320,
                height: 200,
                time: 1.5,
            })
        );
    }

    #[test]
    fn bad_args_are_errors() {
        assert!(parse(&["--size", "800x600"]).is_err());
        assert!(parse(&["--time", "1"]).is_err());
        assert!(parse(&["--capture"]).is_err());
        assert!(parse(&["--capture", "--size", "800x600"]).is_err());
        assert!(parse(&["--capture", "a.png", "--time", "abc"]).is_err());
        assert!(parse(&["--capture", "a.png", "--time", "NaN"]).is_err());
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
            })
        );
    }

    #[test]
    fn bad_bench_args_are_errors() {
        assert!(parse(&["--bench"]).is_err());
        assert!(parse(&["--bench", "0"]).is_err());
        assert!(parse(&["--bench", "-5"]).is_err());
        assert!(parse(&["--bench", "ten"]).is_err());
        assert!(parse(&["--bench", "10", "--time", "1"]).is_err());
        assert!(parse(&["--bench", "10", "--capture", "a.png"]).is_err());
        assert!(parse(&["--capture", "a.png", "--bench", "10"]).is_err());
    }
}
