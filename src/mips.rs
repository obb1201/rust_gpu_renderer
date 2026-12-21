//! Mipmaps: smaller and smaller copies of a texture, made on the CPU.
//!
//! When a textured surface is far away, many texture pixels land on one screen
//! pixel. The GPU reads only a few of them for each screen pixel, so which ones it
//! happens to read jumps around as the camera moves, and the surface sparkles and
//! shimmers. Mipmaps fix that: level 0 is the full image, level 1 is half as wide
//! and half as tall, each of its pixels the average of 2x2 pixels of level 0, and so
//! on down to 1x1. The GPU picks the level whose pixels are about the size of a
//! screen pixel, so each read already holds the average of everything under it.
//! A full chain costs only a third more memory (1/4 + 1/16 + ... = 1/3).
//!
//! Averaging must happen in linear light. The bytes of colour images are sRGB-encoded:
//! 128 is not half as bright as 255, it is about a fifth. Averaging the bytes directly
//! would make distant textures too dark. So each colour is turned into linear light,
//! averaged, and turned back into sRGB. Linear images (roughness, normals) already
//! hold plain values, so their bytes are averaged as they are, and so is alpha.

use crate::scene::{Encoding, Image};

/// The size of every mip level of a `width` x `height` image, from the full size
/// down to 1x1. Each level is half the size of the one before, rounded down, but
/// never less than 1, so a 4x1 image gives 4x1, 2x1, 1x1.
pub fn mip_sizes(width: u32, height: u32) -> Vec<(u32, u32)> {
    let mut sizes = vec![(width, height)];
    let (mut w, mut h) = (width, height);
    while w > 1 || h > 1 {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        sizes.push((w, h));
    }
    sizes
}

/// Every mip level of `image`, from the full size (a copy of `image`) down to 1x1.
///
/// Each pixel of the next level is the average of a 2x2 block of the level above.
/// When the level above has an odd size or is only 1 pixel wide or tall, the block
/// reaches past its edge. Then the edge pixel is used again in its place.
pub fn mip_chain(image: &Image) -> Vec<Image> {
    // Turning a byte into linear light needs a slow `powf`, and there are only 256
    // possible bytes, so work all of them out once.
    let (to_linear, from_linear): ([f32; 256], fn(f32) -> f32) = match image.encoding {
        Encoding::Srgb => (
            std::array::from_fn(|byte| srgb_to_linear(byte as f32 / 255.0)),
            linear_to_srgb,
        ),
        Encoding::Linear => (std::array::from_fn(|byte| byte as f32 / 255.0), |v| v),
    };

    let mut levels = vec![image.clone()];
    for (width, height) in mip_sizes(image.width, image.height).into_iter().skip(1) {
        // `levels` is never empty here, so `last` always finds a level.
        let above = levels.last().unwrap();
        levels.push(half_size(above, width, height, &to_linear, from_linear));
    }
    levels
}

/// Makes the `width` x `height` level below `above` by averaging 2x2 blocks of
/// colour in linear light (`to_linear` turns a byte into it, `from_linear` back).
fn half_size(
    above: &Image,
    width: u32,
    height: u32,
    to_linear: &[f32; 256],
    from_linear: fn(f32) -> f32,
) -> Image {
    let mut rgba8 = Vec::with_capacity((width * height * 4) as usize);
    // The byte of channel `c` of pixel (x, y) of `above`, reusing the edge pixel
    // when x or y is past the edge.
    let byte = |x: u32, y: u32, c: u32| {
        let x = x.min(above.width - 1);
        let y = y.min(above.height - 1);
        above.rgba8[((y * above.width + x) * 4 + c) as usize]
    };
    for y in 0..height {
        for x in 0..width {
            let block = [
                (2 * x, 2 * y),
                (2 * x + 1, 2 * y),
                (2 * x, 2 * y + 1),
                (2 * x + 1, 2 * y + 1),
            ];
            // Red, green and blue: average in linear light.
            for c in 0..3 {
                let sum: f32 = block
                    .iter()
                    .map(|&(bx, by)| to_linear[byte(bx, by, c) as usize])
                    .sum();
                rgba8.push(to_byte(from_linear(sum / 4.0)));
            }
            // Alpha: average the values as they are.
            let sum: f32 = block.iter().map(|&(bx, by)| byte(bx, by, 3) as f32).sum();
            rgba8.push(to_byte(sum / 4.0 / 255.0));
        }
    }
    Image {
        width,
        height,
        rgba8,
        encoding: above.encoding,
    }
}

/// sRGB-encoded value (0 to 1) to linear light (0 to 1), by the sRGB standard's formula.
/// Dark values use a straight line, the rest a curve close to "value to the power 2.2".
fn srgb_to_linear(s: f32) -> f32 {
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Linear light (0 to 1) to an sRGB-encoded value (0 to 1): the inverse of `srgb_to_linear`.
fn linear_to_srgb(l: f32) -> f32 {
    if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

/// A value from 0 to 1 to the nearest byte, 0 to 255.
fn to_byte(v: f32) -> u8 {
    (v * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image of one colour.
    fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Image {
        Image {
            width,
            height,
            rgba8: rgba.repeat((width * height) as usize),
            encoding: Encoding::Srgb,
        }
    }

    fn sizes(levels: &[Image]) -> Vec<(u32, u32)> {
        levels.iter().map(|l| (l.width, l.height)).collect()
    }

    #[test]
    fn a_4x4_image_has_3_levels() {
        let levels = mip_chain(&filled(4, 4, [10, 20, 30, 40]));
        assert_eq!(sizes(&levels), vec![(4, 4), (2, 2), (1, 1)]);
        // Each level holds 4 bytes per pixel.
        assert!(
            levels
                .iter()
                .all(|l| l.rgba8.len() == (l.width * l.height * 4) as usize)
        );
    }

    #[test]
    fn a_1x1_image_has_1_level() {
        let image = filled(1, 1, [1, 2, 3, 4]);
        assert_eq!(mip_chain(&image), vec![image]);
    }

    #[test]
    fn a_3x1_image_goes_to_1x1() {
        assert_eq!(
            sizes(&mip_chain(&filled(3, 1, [0; 4]))),
            vec![(3, 1), (1, 1)]
        );
    }

    #[test]
    fn a_1024x512_image_has_11_levels() {
        // The long side halves 10 times to reach 1. The short side reaches 1 a step
        // earlier and stays there.
        let sizes = mip_sizes(1024, 512);
        assert_eq!(sizes.len(), 11);
        assert_eq!(sizes[1], (512, 256));
        assert_eq!(sizes[9], (2, 1));
        assert_eq!(sizes[10], (1, 1));
    }

    #[test]
    fn one_colour_stays_the_same_colour() {
        // Turning into linear light and back must not drift.
        let levels = mip_chain(&filled(8, 8, [200, 100, 7, 255]));
        assert!(
            levels
                .iter()
                .all(|l| l.rgba8 == filled(l.width, l.height, [200, 100, 7, 255]).rgba8)
        );
    }

    /// A 2x2 image: left column black, right column white, alpha 0 on the left and
    /// 255 on the right.
    fn black_and_white(encoding: Encoding) -> Image {
        Image {
            width: 2,
            height: 2,
            rgba8: [
                [0, 0, 0, 0],
                [255, 255, 255, 255],
                [0, 0, 0, 0],
                [255, 255, 255, 255],
            ]
            .concat(),
            encoding,
        }
    }

    #[test]
    fn black_and_white_average_to_188_not_128() {
        let levels = mip_chain(&black_and_white(Encoding::Srgb));
        // sRGB 0 is no light and sRGB 255 is full light, so the average is half the
        // light: linear 0.5. sRGB bytes are not proportional to light, and half the
        // light is encoded as 1.055 * 0.5^(1/2.4) - 0.055 = 0.7354, times 255 = 187.5,
        // which rounds to 188. Averaging the bytes (giving 128) would be too dark:
        // sRGB 128 is only about 22% of full light.
        let expected = (255.0 * (1.055 * 0.5f32.powf(1.0 / 2.4) - 0.055)).round() as u8;
        assert_eq!(expected, 188);
        // Alpha is averaged as it is: (0 + 255) / 2 = 127.5, which rounds to 128.
        assert_eq!(levels[1].rgba8, vec![expected, expected, expected, 128]);
    }

    #[test]
    fn linear_images_average_their_bytes() {
        // A roughness or normal map holds values, not light: black and white average
        // to the middle value, 127.5, which rounds to 128, in every channel.
        let levels = mip_chain(&black_and_white(Encoding::Linear));
        assert_eq!(levels[1].rgba8, vec![128, 128, 128, 128]);
        assert_eq!(levels[1].encoding, Encoding::Linear);
    }

    #[test]
    fn an_odd_edge_reuses_the_edge_pixel() {
        // A 1x2 image: the 2x2 block of the 1x1 level reaches past the right edge,
        // so it uses the two pixels twice each. Their linear average is the result.
        let image = Image {
            width: 1,
            height: 2,
            rgba8: [[0, 0, 0, 255], [255, 255, 255, 255]].concat(),
            encoding: Encoding::Srgb,
        };
        assert_eq!(mip_chain(&image)[1].rgba8, vec![188, 188, 188, 255]);
    }
}
