//! A decoded picture in memory, without any UI toolkit: the player, the
//! picture decoder and the subtitle decoder produce these, and the UI turns
//! them into textures.

/// RGBA pixels, row by row. Alpha is premultiplied (an opaque picture is the
/// same either way), which is what the UI's textures expect.
#[derive(Clone, Debug, PartialEq)]
pub struct Bitmap {
    /// Width and height in pixels.
    pub size: [usize; 2],
    pub pixels: Vec<[u8; 4]>,
}

impl Bitmap {
    /// A bitmap of `size` from premultiplied pixels.
    pub fn new(size: [usize; 2], pixels: Vec<[u8; 4]>) -> Self {
        debug_assert_eq!(size[0] * size[1], pixels.len());
        Self { size, pixels }
    }

    /// A bitmap of `size` from pixels whose colour is not yet multiplied by
    /// its alpha.
    pub fn from_unmultiplied(size: [usize; 2], mut pixels: Vec<[u8; 4]>) -> Self {
        for pixel in &mut pixels {
            *pixel = premultiply(*pixel);
        }
        Self::new(size, pixels)
    }

    /// Bytes the pixels take, for cache budgets.
    pub fn bytes(&self) -> usize {
        self.pixels.len() * 4
    }
}

/// `value` times `alpha / 255`, rounded.
fn scale(value: u8, alpha: u8) -> u8 {
    let product = u16::from(value) * u16::from(alpha) + 128;
    ((product + (product >> 8)) >> 8) as u8
}

fn premultiply([red, green, blue, alpha]: [u8; 4]) -> [u8; 4] {
    match alpha {
        0 => [0; 4],
        255 => [red, green, blue, 255],
        _ => [
            scale(red, alpha),
            scale(green, alpha),
            scale(blue, alpha),
            alpha,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplies_like_the_ui_toolkit_expects() {
        assert_eq!(premultiply([200, 100, 50, 255]), [200, 100, 50, 255]);
        assert_eq!(premultiply([200, 100, 50, 0]), [0, 0, 0, 0]);
        assert_eq!(premultiply([255, 128, 0, 128]), [128, 64, 0, 128]);
    }
}
