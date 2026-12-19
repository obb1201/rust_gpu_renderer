//! A fly camera: a position and two angles, yaw and pitch.
//!
//! - Yaw turns the camera left and right, around the world's up axis (y).
//! - Pitch tilts it up and down.
//!
//! Yaw 0 and pitch 0 look along -z, the direction a camera looks in our math
//! conventions (see `math.rs`). Positive yaw turns right (toward +x), and positive
//! pitch looks up. Every frame, the view matrix is built from these three values.
//!
//! This file knows nothing about windows, keys or the GPU. The app turns key presses
//! and mouse moves into a `MoveInput` and a look delta, and passes them to `update`.
//! That keeps the camera easy to test, and lets any future backend reuse it.

use std::f32::consts::FRAC_PI_2;

use crate::math::{Mat4, Vec3};

// The numbers below decide how the controls feel. Tune them here.

/// Move speed at start, in units per second. The scene is scaled to a 3-unit box,
/// so this crosses the whole scene in about one second.
pub const BASE_SPEED: f32 = 3.0;
/// Holding Shift multiplies the move speed by this.
pub const FAST_MULTIPLIER: f32 = 4.0;
/// How far the camera turns for each pixel the mouse moves, in radians.
/// 0.003 radians is about 0.17 degrees, so 200 pixels turn it about 34 degrees.
pub const LOOK_RADIANS_PER_PIXEL: f32 = 0.003;
/// Each notch of the mouse wheel multiplies the move speed by this (or divides by it).
pub const WHEEL_SPEED_STEP: f32 = 1.25;
/// The slowest and fastest move speeds the wheel can reach, in units per second.
pub const MIN_SPEED: f32 = 0.1;
pub const MAX_SPEED: f32 = 100.0;
/// The largest pitch, up or down: 89 degrees.
///
/// At exactly 90 degrees the camera would look straight up, along the world's up
/// axis. `look_at` builds "right" from forward x up, and that is zero when the two
/// point the same way, so the view matrix breaks. Stopping 1 degree short avoids it.
pub const MAX_PITCH: f32 = 89.0 * (FRAC_PI_2 / 90.0);

const WORLD_UP: Vec3 = Vec3::new(0.0, 1.0, 0.0);

/// Which way the user wants to move this frame. Each value is -1, 0 or 1:
/// for example `forward` is 1 while W is held, -1 while S is held, and 0 for both or neither.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MoveInput {
    pub forward: f32,
    pub right: f32,
    pub up: f32,
    /// Shift is held: move `FAST_MULTIPLIER` times faster.
    pub fast: bool,
}

/// Where the camera is and which way it looks. Angles are in radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
}

impl Camera {
    /// A camera at `position`, turned by `yaw` and `pitch` (radians).
    /// Pitch is limited to plus or minus `MAX_PITCH`.
    pub fn new(position: Vec3, yaw: f32, pitch: f32) -> Camera {
        Camera {
            position,
            yaw,
            pitch: pitch.clamp(-MAX_PITCH, MAX_PITCH),
        }
    }

    /// The start pose: a little above and in front of the scene, looking at its centre
    /// (the origin). This is the fixed view the renderer had before the camera existed.
    pub fn default_view() -> Camera {
        // The camera sits at y = 2, z = 6, so the origin is 2 down and 6 ahead.
        // `atan2(-2, 6)` is the angle of that slope: about -18.4 degrees, looking down.
        Camera::new(Vec3::new(0.0, 2.0, 6.0), 0.0, (-2.0f32).atan2(6.0))
    }

    /// The direction the camera looks, with length 1.
    ///
    /// Picture the direction on a sphere: pitch sets the height, `sin(pitch)`, and
    /// what is left, `cos(pitch)`, is the length of its shadow on the ground.
    /// Yaw then turns that shadow from -z toward +x.
    pub fn forward(&self) -> Vec3 {
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        Vec3::new(cos_pitch * sin_yaw, sin_pitch, -cos_pitch * cos_yaw)
    }

    /// The direction to the camera's right, flat on the ground (y = 0), with length 1.
    /// It ignores pitch, so A and D move sideways without climbing or sinking.
    pub fn right(&self) -> Vec3 {
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        Vec3::new(cos_yaw, 0.0, sin_yaw)
    }

    /// The view matrix: moves the world so the camera sits at the origin, looking down -z.
    pub fn view(&self) -> Mat4 {
        Mat4::look_at(self.position, self.position + self.forward(), WORLD_UP)
    }

    /// Moves and turns the camera for one frame.
    ///
    /// - `look_delta_pixels`: how far the mouse moved while looking, (x right, y down).
    /// - `dt_seconds`: how long the last frame took.
    /// - `speed`: the move speed in units per second (before Shift).
    pub fn update(
        &mut self,
        input: &MoveInput,
        look_delta_pixels: (f32, f32),
        dt_seconds: f32,
        speed: f32,
    ) {
        // Turn first, so this frame's move goes the way the camera now looks.
        // Mouse right turns right (more yaw). Screen y grows downward, so mouse up
        // (negative y) must look up (more pitch), hence the minus.
        let (dx, dy) = look_delta_pixels;
        self.yaw += dx * LOOK_RADIANS_PER_PIXEL;
        self.pitch = (self.pitch - dy * LOOK_RADIANS_PER_PIXEL).clamp(-MAX_PITCH, MAX_PITCH);

        // W/S move along `forward`, so looking up and pressing W climbs (a fly camera).
        // Q/E move straight down or up in the world.
        let direction =
            self.forward() * input.forward + self.right() * input.right + WORLD_UP * input.up;
        // Holding W and D together would add two length-1 directions, which is about
        // 1.4 times as fast. Bring it back to length 1 so every direction is the same speed.
        let length = direction.length();
        if length == 0.0 {
            return;
        }
        let direction = direction * (1.0 / length.max(1.0));

        let speed = if input.fast {
            speed * FAST_MULTIPLIER
        } else {
            speed
        };
        // Distance = speed x time. Frames take different amounts of time (60 FPS is
        // 16.7 ms, 144 FPS is 6.9 ms), so moving a fixed amount per frame would make
        // the camera faster on a faster PC. Multiplying by the frame time keeps the
        // speed in units per second, whatever the frame rate.
        self.position = self.position + direction * (speed * dt_seconds);
    }
}

/// The move speed after `notches` turns of the mouse wheel (positive is away from you,
/// which speeds up). Each notch multiplies or divides by `WHEEL_SPEED_STEP`, so the
/// speed changes by the same share at any speed. Stays between `MIN_SPEED` and `MAX_SPEED`.
pub fn wheel_speed(speed: f32, notches: f32) -> f32 {
    (speed * WHEEL_SPEED_STEP.powf(notches)).clamp(MIN_SPEED, MAX_SPEED)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_vec_close(a: Vec3, b: Vec3) {
        assert!((a - b).length() < 1e-5, "{a:?} != {b:?}");
    }

    const NO_MOVE: MoveInput = MoveInput {
        forward: 0.0,
        right: 0.0,
        up: 0.0,
        fast: false,
    };

    #[test]
    fn yaw_0_pitch_0_looks_along_minus_z() {
        let camera = Camera::new(Vec3::new(0.0, 0.0, 0.0), 0.0, 0.0);
        assert_vec_close(camera.forward(), Vec3::new(0.0, 0.0, -1.0));
        assert_vec_close(camera.right(), Vec3::new(1.0, 0.0, 0.0));
    }

    #[test]
    fn yaw_90_degrees_looks_along_plus_x() {
        let camera = Camera::new(Vec3::new(0.0, 0.0, 0.0), 90f32.to_radians(), 0.0);
        assert_vec_close(camera.forward(), Vec3::new(1.0, 0.0, 0.0));
        // Looking along +x, right is +z (right-handed, y up).
        assert_vec_close(camera.right(), Vec3::new(0.0, 0.0, 1.0));
    }

    #[test]
    fn positive_pitch_looks_up() {
        let camera = Camera::new(Vec3::new(0.0, 0.0, 0.0), 0.0, 30f32.to_radians());
        assert!(camera.forward().y > 0.0);
    }

    #[test]
    fn pitch_is_limited_to_89_degrees() {
        let mut camera = Camera::new(Vec3::new(0.0, 0.0, 0.0), 0.0, 0.0);
        // A huge move of the mouse up (negative y) tries to look far past straight up.
        camera.update(&NO_MOVE, (0.0, -1_000_000.0), 0.016, BASE_SPEED);
        assert!((camera.pitch - 89f32.to_radians()).abs() < 1e-6);
        // And far past straight down.
        camera.update(&NO_MOVE, (0.0, 1_000_000.0), 0.016, BASE_SPEED);
        assert!((camera.pitch + 89f32.to_radians()).abs() < 1e-6);
        // The constructor limits it too.
        assert!((Camera::new(Vec3::new(0.0, 0.0, 0.0), 0.0, 2.0).pitch - MAX_PITCH).abs() < 1e-6);
    }

    #[test]
    fn mouse_right_turns_right() {
        let mut camera = Camera::new(Vec3::new(0.0, 0.0, 0.0), 0.0, 0.0);
        camera.update(&NO_MOVE, (100.0, 0.0), 0.016, BASE_SPEED);
        // Turned toward +x.
        assert!(camera.forward().x > 0.0);
        assert!((camera.yaw - 100.0 * LOOK_RADIANS_PER_PIXEL).abs() < 1e-6);
    }

    #[test]
    fn holding_forward_for_one_second_moves_speed_units() {
        let start = Vec3::new(1.0, 2.0, 3.0);
        let mut camera = Camera::new(start, 0.4, -0.3);
        let forward = camera.forward();
        let input = MoveInput {
            forward: 1.0,
            ..NO_MOVE
        };
        // 60 frames of 1/60 second is one second.
        for _ in 0..60 {
            camera.update(&input, (0.0, 0.0), 1.0 / 60.0, 3.0);
        }
        assert_vec_close(camera.position, start + forward * 3.0);
    }

    #[test]
    fn diagonal_moves_at_the_same_speed() {
        let mut camera = Camera::new(Vec3::new(0.0, 0.0, 0.0), 0.0, 0.0);
        let input = MoveInput {
            forward: 1.0,
            right: 1.0,
            ..NO_MOVE
        };
        camera.update(&input, (0.0, 0.0), 1.0, 3.0);
        assert!((camera.position.length() - 3.0).abs() < 1e-5);
    }

    #[test]
    fn shift_moves_faster() {
        let mut camera = Camera::new(Vec3::new(0.0, 0.0, 0.0), 0.0, 0.0);
        let input = MoveInput {
            up: 1.0,
            fast: true,
            ..NO_MOVE
        };
        camera.update(&input, (0.0, 0.0), 1.0, 3.0);
        assert_vec_close(camera.position, Vec3::new(0.0, 3.0 * FAST_MULTIPLIER, 0.0));
    }

    #[test]
    fn default_view_puts_the_origin_in_the_middle_of_the_screen() {
        let view = Camera::default_view().view();
        let proj = Mat4::perspective(45f32.to_radians(), 800.0 / 600.0, 0.1, 100.0);
        // `transform_point` drops w, so divide by it by hand. In view space the
        // camera looks down -z, so a point in front of it has w = -z > 0.
        let in_view = view.transform_point(Vec3::new(0.0, 0.0, 0.0));
        let w = -in_view.z;
        assert!(w > 0.0, "the origin is behind the camera");
        let clip = (proj * view).transform_point(Vec3::new(0.0, 0.0, 0.0));
        assert!(
            (clip.x / w).abs() < 1e-5 && (clip.y / w).abs() < 1e-5,
            "{clip:?}"
        );
    }

    #[test]
    fn default_view_matches_the_old_fixed_view() {
        let old = Mat4::look_at(
            Vec3::new(0.0, 2.0, 6.0),
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        );
        let new = Camera::default_view().view();
        for col in 0..4 {
            for row in 0..4 {
                assert!((old.cols[col][row] - new.cols[col][row]).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn wheel_changes_speed_within_limits() {
        assert!((wheel_speed(3.0, 1.0) - 3.75).abs() < 1e-5);
        assert!((wheel_speed(3.0, -1.0) - 2.4).abs() < 1e-5);
        assert_eq!(wheel_speed(3.0, 100.0), MAX_SPEED);
        assert_eq!(wheel_speed(3.0, -100.0), MIN_SPEED);
    }
}
