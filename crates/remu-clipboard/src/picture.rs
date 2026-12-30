//! Pictures, as PNG files.
//!
//! A clipboard hands a picture over as raw pixels, 33 MB for one 4K screen,
//! so it crosses compressed. The file that arrives was made by the other
//! computer, and a PNG of a few kilobytes can claim to be a gigabyte of
//! pixels, so its size is checked before any of it is unpacked.

use std::io::Cursor;
use std::sync::Arc;

use image::codecs::png::{CompressionType, FilterType, PngDecoder, PngEncoder};
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, Limits};
use sha2::{Digest, Sha256};

use crate::ClipboardError;

/// Longest side of a picture that is shared, in pixels.
pub const MAX_SIDE: u32 = 16_384;
/// Most pixels in one: about two 8K screens, 268 MB unpacked.
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// A picture that is known to unpack within the limits.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    png: Arc<[u8]>,
    width: u32,
    height: u32,
    look: [u8; 32],
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let bytes = self.png.len();
        write!(f, "Picture({}x{}, {bytes} bytes)", self.width, self.height)
    }
}

fn fits(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_SIDE
        && height <= MAX_SIDE
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
}

/// What the picture looks like, whoever packed it.
fn look_of(width: u32, height: u32, rgba: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(width.to_be_bytes());
    hasher.update(height.to_be_bytes());
    hasher.update(rgba);
    hasher.finalize().into()
}

impl Picture {
    /// Packs pixels, four bytes each: red, green, blue, opacity.
    pub fn from_pixels(width: usize, height: usize, rgba: &[u8]) -> Result<Self, ClipboardError> {
        let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else {
            return Err(ClipboardError::PictureTooLarge);
        };
        if w == 0 || h == 0 {
            return Err(ClipboardError::BadPicture);
        }
        if !fits(w, h) {
            return Err(ClipboardError::PictureTooLarge);
        }
        if rgba.len() as u64 != u64::from(w) * u64::from(h) * 4 {
            return Err(ClipboardError::BadPicture);
        }
        let mut png = Vec::new();
        // Fast: a screenshot is sent once, and somebody is waiting to paste it.
        PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive)
            .write_image(rgba, w, h, ExtendedColorType::Rgba8)
            .map_err(|_| ClipboardError::BadPicture)?;
        Ok(Self {
            png: png.into(),
            width: w,
            height: h,
            look: look_of(w, h, rgba),
        })
    }

    /// Takes a PNG file from the other computer, or from another program,
    /// after unpacking it once: what is handed on is known to be a picture.
    pub fn from_png(png: Vec<u8>) -> Result<Self, ClipboardError> {
        let decoded = decode(&png)?.into_rgba8();
        let (width, height) = decoded.dimensions();
        Ok(Self {
            look: look_of(width, height, decoded.as_raw()),
            width,
            height,
            png: png.into(),
        })
    }

    /// The same for two files of the same picture. A clipboard may hand back
    /// other bytes than it was given: on Linux it holds pixels, packed again
    /// by whoever put them there.
    pub(crate) fn look(&self) -> &[u8; 32] {
        &self.look
    }

    pub fn png(&self) -> &[u8] {
        &self.png
    }

    pub fn shared_png(&self) -> Arc<[u8]> {
        Arc::clone(&self.png)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pixels, four bytes each.
    pub fn pixels(&self) -> Result<Vec<u8>, ClipboardError> {
        Ok(decode(&self.png)?.into_rgba8().into_raw())
    }
}

fn decode(png: &[u8]) -> Result<DynamicImage, ClipboardError> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    // Four bytes a pixel, and room for the decoder's own buffers.
    limits.max_alloc = Some(MAX_PIXELS * 4 + 64 * 1024 * 1024);
    let decoder = PngDecoder::with_limits(Cursor::new(png), limits)
        .map_err(|_| ClipboardError::BadPicture)?;
    let (width, height) = decoder.dimensions();
    if !fits(width, height) || decoder.total_bytes() > MAX_PIXELS * 4 {
        return Err(ClipboardError::PictureTooLarge);
    }
    DynamicImage::from_decoder(decoder).map_err(|_| ClipboardError::BadPicture)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(width: usize, height: usize) -> Vec<u8> {
        (0..width * height * 4)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect()
    }

    /// A PNG that says it is `width` by `height` and holds nothing.
    fn claims(width: u32, height: u32) -> Vec<u8> {
        let mut png = Picture::from_pixels(1, 1, &[1, 2, 3, 255])
            .unwrap()
            .png()
            .to_vec();
        png[16..20].copy_from_slice(&width.to_be_bytes());
        png[20..24].copy_from_slice(&height.to_be_bytes());
        // The header's checksum covers the two sizes.
        let crc = png[12..29].iter().fold(!0u32, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte), |c, _| {
                (c >> 1) ^ if c & 1 == 1 { 0xEDB8_8320 } else { 0 }
            })
        });
        png[29..33].copy_from_slice(&(!crc).to_be_bytes());
        png
    }

    #[test]
    fn a_picture_arrives_with_every_pixel_and_its_opacity() {
        let sent = pixels(37, 21);
        let picture = Picture::from_pixels(37, 21, &sent).unwrap();
        let arrived = Picture::from_png(picture.png().to_vec()).unwrap();
        assert_eq!((arrived.width(), arrived.height()), (37, 21));
        assert_eq!(arrived.pixels().unwrap(), sent);
    }

    #[test]
    fn a_picture_packed_by_another_program_is_still_the_same_picture() {
        let content = |png: Vec<u8>| crate::Content::Picture(Picture::from_png(png).unwrap());
        let sent = pixels(37, 21);
        let ours = Picture::from_pixels(37, 21, &sent).unwrap();
        let packed = |filter| {
            let mut png = Vec::new();
            PngEncoder::new_with_quality(&mut png, CompressionType::Best, filter)
                .write_image(&sent, 37, 21, ExtendedColorType::Rgba8)
                .unwrap();
            png
        };
        let theirs = packed(FilterType::Paeth);
        assert_ne!(theirs, ours.png(), "or this tests nothing");
        assert_eq!(
            content(theirs).fingerprint(),
            content(ours.png().to_vec()).fingerprint()
        );

        // As many pixels, the same ones, in another shape; and one other pixel.
        let mut other = sent.clone();
        other[100] ^= 1;
        for (width, height, rgba) in [(21, 37, &sent), (37, 21, &other)] {
            let picture = Picture::from_pixels(width, height, rgba).unwrap();
            assert_ne!(
                crate::Content::Picture(picture).fingerprint(),
                crate::Content::Picture(ours.clone()).fingerprint()
            );
        }
    }

    #[test]
    fn a_small_file_claiming_a_vast_picture_is_refused_before_it_is_unpacked() {
        for (width, height) in [
            (16_384, 16_384),
            (u32::MAX >> 1, 1),
            (1, MAX_SIDE + 1),
            (60_000, 60_000),
        ] {
            let bomb = claims(width, height);
            assert!(bomb.len() < 200);
            assert!(
                matches!(
                    Picture::from_png(bomb),
                    Err(ClipboardError::PictureTooLarge | ClipboardError::BadPicture)
                ),
                "{width}x{height}"
            );
        }
        // The claim alone is not what fails: this size is allowed, and then
        // the file is found to be short.
        assert_eq!(
            Picture::from_png(claims(64, 64)),
            Err(ClipboardError::BadPicture)
        );
    }

    #[test]
    fn sixteen_bits_a_channel_count_for_what_they_take() {
        let side = 8_000;
        let mut png = claims(side, side);
        png[24] = 16;
        let crc = png[12..29].iter().fold(!0u32, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte), |c, _| {
                (c >> 1) ^ if c & 1 == 1 { 0xEDB8_8320 } else { 0 }
            })
        });
        png[29..33].copy_from_slice(&(!crc).to_be_bytes());
        assert!(Picture::from_png(png).is_err());
    }

    #[test]
    fn what_is_no_picture_is_refused() {
        for junk in [&b""[..], b"not a png", &[0x89, b'P', b'N', b'G']] {
            assert_eq!(
                Picture::from_png(junk.to_vec()),
                Err(ClipboardError::BadPicture)
            );
        }
        assert_eq!(
            Picture::from_pixels(2, 2, &[0; 15]),
            Err(ClipboardError::BadPicture)
        );
        assert_eq!(
            Picture::from_pixels(0, 0, &[]),
            Err(ClipboardError::BadPicture)
        );
        assert_eq!(
            Picture::from_pixels(100_000, 2, &[]),
            Err(ClipboardError::PictureTooLarge)
        );
    }
}
