//! Lossless RGBA <-> PNG and DIB (CF_DIB / CF_DIBV5) conversion.
//!
//! The canonical in-memory image is [`RgbaImage`]: 8-bit RGBA, row-major,
//! top-down. PNG files on disk are always RGBA8. DIB decoding supports
//! BITMAPINFOHEADER and its V2/V3/V4/V5 extensions, BI_RGB and BI_BITFIELDS
//! (plus BI_ALPHABITFIELDS), 1/4/8/16/24/32 bpp, palettes, and both bottom-up
//! and top-down row order.

use std::fmt;
use std::io::Cursor;

/// Refuse absurd dimensions before allocating pixel buffers.
pub const MAX_IMAGE_PIXELS: usize = 64_000_000;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
const LCS_SRGB: u32 = 0x7352_4742; // 'sRGB'

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, RGBA order.
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, ImageCodecError> {
        let image = Self {
            width,
            height,
            pixels,
        };
        validate_rgba(&image)?;
        Ok(image)
    }

    /// Pixel at `(x, y)` as `[r, g, b, a]`.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        debug_assert!(x < self.width && y < self.height);
        let i = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }
}

#[derive(Debug)]
pub enum ImageCodecError {
    Encoding(png::EncodingError),
    Decoding(png::DecodingError),
    InvalidData(String),
    Unsupported(String),
}

impl fmt::Display for ImageCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encoding(e) => write!(f, "PNG encoding error: {e}"),
            Self::Decoding(e) => write!(f, "PNG decoding error: {e}"),
            Self::InvalidData(msg) => write!(f, "invalid image data: {msg}"),
            Self::Unsupported(msg) => write!(f, "unsupported image format: {msg}"),
        }
    }
}

impl std::error::Error for ImageCodecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encoding(e) => Some(e),
            Self::Decoding(e) => Some(e),
            Self::InvalidData(_) | Self::Unsupported(_) => None,
        }
    }
}

impl From<png::EncodingError> for ImageCodecError {
    fn from(e: png::EncodingError) -> Self {
        Self::Encoding(e)
    }
}

impl From<png::DecodingError> for ImageCodecError {
    fn from(e: png::DecodingError) -> Self {
        Self::Decoding(e)
    }
}

pub fn validate_rgba(image: &RgbaImage) -> Result<(), ImageCodecError> {
    if image.width == 0 || image.height == 0 {
        return Err(ImageCodecError::InvalidData(
            "image width and height must be non-zero".into(),
        ));
    }
    let pixels = (image.width as usize)
        .checked_mul(image.height as usize)
        .ok_or_else(|| ImageCodecError::InvalidData("image dimensions overflow".into()))?;
    if pixels > MAX_IMAGE_PIXELS {
        return Err(ImageCodecError::InvalidData(format!(
            "image has {pixels} pixels, exceeding the limit of {MAX_IMAGE_PIXELS}"
        )));
    }
    let expected = pixels
        .checked_mul(4)
        .ok_or_else(|| ImageCodecError::InvalidData("image byte length overflow".into()))?;
    if image.pixels.len() != expected {
        return Err(ImageCodecError::InvalidData(format!(
            "RGBA buffer is {} bytes, expected {expected} for {}x{}",
            image.pixels.len(),
            image.width,
            image.height
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// PNG
// ---------------------------------------------------------------------------

/// Encode an RGBA image as a lossless 8-bit RGBA PNG using fast compression
/// so 4K screenshots capture in ~30 ms instead of stalling for ~200 ms.
pub fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, ImageCodecError> {
    validate_rgba(image)?;
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&image.pixels)?;
        writer.finish()?;
    }
    Ok(out)
}

/// Decode any non-animated PNG supported by the `png` crate to RGBA8.
pub fn decode_png_rgba(bytes: &[u8]) -> Result<RgbaImage, ImageCodecError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info()?;
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer)?;
    if info.bit_depth != png::BitDepth::Eight {
        return Err(ImageCodecError::Unsupported(format!(
            "PNG output depth {:?} is not 8-bit",
            info.bit_depth
        )));
    }
    let width = info.width;
    let height = info.height;
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| ImageCodecError::InvalidData("PNG dimensions overflow".into()))?;
    if pixels == 0 || pixels > MAX_IMAGE_PIXELS {
        return Err(ImageCodecError::InvalidData(format!(
            "PNG pixel count {pixels} is out of range"
        )));
    }
    let bpp = match info.color_type {
        png::ColorType::Rgba => 4usize,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        other => {
            return Err(ImageCodecError::Unsupported(format!(
                "PNG color type {other:?} was not expanded to RGB/RGBA"
            )))
        }
    };
    let row_bytes = (width as usize)
        .checked_mul(bpp)
        .ok_or_else(|| ImageCodecError::InvalidData("PNG row size overflow".into()))?;
    let stride = info.line_size;
    let needed = stride
        .checked_mul(height as usize)
        .ok_or_else(|| ImageCodecError::InvalidData("PNG buffer size overflow".into()))?;
    if stride < row_bytes || buffer.len() < needed {
        return Err(ImageCodecError::InvalidData(
            "PNG decoder returned a short buffer".into(),
        ));
    }

    let mut out = Vec::with_capacity(pixels * 4);
    for y in 0..height as usize {
        let row = &buffer[y * stride..y * stride + row_bytes];
        match info.color_type {
            png::ColorType::Rgba => out.extend_from_slice(row),
            png::ColorType::Rgb => {
                for p in row.chunks_exact(3) {
                    out.extend_from_slice(&[p[0], p[1], p[2], 255]);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for p in row.chunks_exact(2) {
                    out.extend_from_slice(&[p[0], p[0], p[0], p[1]]);
                }
            }
            png::ColorType::Grayscale => {
                for &g in row {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
            }
            _ => unreachable!(),
        }
    }
    RgbaImage::new(width, height, out)
}

// ---------------------------------------------------------------------------
// DIB decoding
// ---------------------------------------------------------------------------

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, ImageCodecError> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| ImageCodecError::InvalidData("DIB header is truncated".into()))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, ImageCodecError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| ImageCodecError::InvalidData("DIB header is truncated".into()))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32(bytes: &[u8], offset: usize) -> Result<i32, ImageCodecError> {
    Ok(read_u32(bytes, offset)? as i32)
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let value = (pixel & mask) >> shift;
    if bits >= 8 {
        (value >> (bits - 8)) as u8
    } else {
        let max = ((1u64 << bits) - 1) as u64;
        ((value as u64 * 255 + max / 2) / max) as u8
    }
}

fn map_masks(pixel: u32, masks: [u32; 4]) -> (u8, u8, u8, u8) {
    let r = extract_channel(pixel, masks[0]);
    let g = extract_channel(pixel, masks[1]);
    let b = extract_channel(pixel, masks[2]);
    let a = if masks[3] == 0 {
        255
    } else {
        extract_channel(pixel, masks[3])
    };
    (r, g, b, a)
}

fn palette_color(palette: &[[u8; 3]], index: usize) -> Result<[u8; 3], ImageCodecError> {
    palette.get(index).copied().ok_or_else(|| {
        ImageCodecError::InvalidData(format!(
            "DIB palette index {index} is out of range ({} entries)",
            palette.len()
        ))
    })
}

/// Decode a packed DIB (BITMAPINFOHEADER family + optional masks/palette +
/// pixel rows) to RGBA8. Both CF_DIB and CF_DIBV5 payloads are accepted.
pub fn decode_dib(bytes: &[u8]) -> Result<RgbaImage, ImageCodecError> {
    if bytes.len() < 40 {
        return Err(ImageCodecError::InvalidData(
            "DIB is shorter than BITMAPINFOHEADER (40 bytes)".into(),
        ));
    }
    let header_size = read_u32(bytes, 0)? as usize;
    if header_size < 40 || header_size > bytes.len() {
        return Err(ImageCodecError::InvalidData(format!(
            "DIB header size {header_size} is invalid for a {}-byte buffer",
            bytes.len()
        )));
    }
    let width_i = read_i32(bytes, 4)?;
    let height_i = read_i32(bytes, 8)?;
    if width_i <= 0 || height_i == 0 {
        return Err(ImageCodecError::InvalidData(format!(
            "DIB dimensions {width_i}x{height_i} are invalid"
        )));
    }
    let width = width_i as u32;
    let top_down = height_i < 0;
    let height = height_i.unsigned_abs();
    let total_pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| ImageCodecError::InvalidData("DIB dimensions overflow".into()))?;
    if total_pixels > MAX_IMAGE_PIXELS {
        return Err(ImageCodecError::InvalidData(format!(
            "DIB has {total_pixels} pixels, exceeding the limit of {MAX_IMAGE_PIXELS}"
        )));
    }
    let planes = read_u16(bytes, 12)?;
    if planes != 1 {
        return Err(ImageCodecError::InvalidData(format!(
            "DIB planes = {planes}, expected 1"
        )));
    }
    let bit_count = read_u16(bytes, 14)?;
    let compression = read_u32(bytes, 16)?;
    let clr_used = read_u32(bytes, 32)?;

    let mut masks = [0u32; 4];
    let mut external_mask_bytes = 0usize;
    let uses_masks = match compression {
        BI_RGB => {
            match bit_count {
                16 => masks = [0x7C00, 0x03E0, 0x001F, 0], // 5-5-5
                24 | 32 => masks = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0],
                _ => {}
            }
            false
        }
        BI_BITFIELDS | BI_ALPHABITFIELDS => {
            if bit_count != 16 && bit_count != 32 {
                return Err(ImageCodecError::Unsupported(format!(
                    "DIB BI_BITFIELDS with {bit_count} bpp is not supported"
                )));
            }
            if header_size >= 52 {
                masks[0] = read_u32(bytes, 40)?;
                masks[1] = read_u32(bytes, 44)?;
                masks[2] = read_u32(bytes, 48)?;
                if header_size >= 56 {
                    masks[3] = read_u32(bytes, 52)?;
                }
            } else {
                // 40-byte BITMAPINFOHEADER followed by color masks.
                let needed = if compression == BI_ALPHABITFIELDS {
                    16
                } else {
                    12
                };
                if bytes.len() < 40 + needed {
                    return Err(ImageCodecError::InvalidData(
                        "DIB color masks are truncated".into(),
                    ));
                }
                masks[0] = read_u32(bytes, 40)?;
                masks[1] = read_u32(bytes, 44)?;
                masks[2] = read_u32(bytes, 48)?;
                if compression == BI_ALPHABITFIELDS {
                    masks[3] = read_u32(bytes, 52)?;
                }
                external_mask_bytes = needed;
            }
            if masks[0] == 0 && masks[1] == 0 && masks[2] == 0 {
                masks = if bit_count == 16 {
                    [0x7C00, 0x03E0, 0x001F, 0]
                } else {
                    [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0]
                };
            }
            true
        }
        other => {
            return Err(ImageCodecError::Unsupported(format!(
                "DIB compression {other} is not supported (only BI_RGB and BI_BITFIELDS)"
            )))
        }
    };

    let palette_offset = header_size + external_mask_bytes;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    if bit_count <= 8 {
        let max_entries = 1usize << bit_count;
        let entries = if clr_used == 0 {
            max_entries
        } else {
            clr_used as usize
        };
        if entries > max_entries {
            return Err(ImageCodecError::InvalidData(format!(
                "DIB palette declares {entries} entries, maximum for {bit_count} bpp is {max_entries}"
            )));
        }
        let palette_bytes = entries
            .checked_mul(4)
            .ok_or_else(|| ImageCodecError::InvalidData("DIB palette size overflow".into()))?;
        let end = palette_offset
            .checked_add(palette_bytes)
            .ok_or_else(|| ImageCodecError::InvalidData("DIB palette offset overflow".into()))?;
        if end > bytes.len() {
            return Err(ImageCodecError::InvalidData(
                "DIB palette is truncated".into(),
            ));
        }
        palette.reserve(entries);
        for i in 0..entries {
            let o = palette_offset + i * 4;
            palette.push([bytes[o + 2], bytes[o + 1], bytes[o]]);
        }
    } else if !matches!(bit_count, 16 | 24 | 32) {
        return Err(ImageCodecError::Unsupported(format!(
            "DIB bit depth {bit_count} is not supported"
        )));
    }

    let data_offset = palette_offset + palette.len() * 4;
    let row_bits = (width as usize)
        .checked_mul(bit_count as usize)
        .ok_or_else(|| ImageCodecError::InvalidData("DIB row size overflow".into()))?;
    let stride = row_bits
        .checked_add(31)
        .ok_or_else(|| ImageCodecError::InvalidData("DIB row size overflow".into()))?
        / 32
        * 4;
    let pixel_bytes = stride
        .checked_mul(height as usize)
        .ok_or_else(|| ImageCodecError::InvalidData("DIB pixel buffer size overflow".into()))?;
    let data_end = data_offset
        .checked_add(pixel_bytes)
        .ok_or_else(|| ImageCodecError::InvalidData("DIB pixel offset overflow".into()))?;
    if data_end > bytes.len() {
        return Err(ImageCodecError::InvalidData(format!(
            "DIB pixel data is truncated: need {data_end} bytes, have {}",
            bytes.len()
        )));
    }
    let data = &bytes[data_offset..data_end];
    let mut pixels = vec![0u8; total_pixels * 4];
    // For BI_BITFIELDS an explicit (non-zero) alpha mask is authoritative.
    // For 32bpp BI_RGB the high byte is normally alpha, but some producers
    // leave it zero for opaque content; that case is repaired after decoding.
    let alpha_fallback_applies = (uses_masks && masks[3] != 0) || (!uses_masks && bit_count == 32);
    let mut any_alpha_nonzero = false;

    for row in 0..height as usize {
        let src = &data[row * stride..row * stride + stride];
        let y = if top_down {
            row
        } else {
            height as usize - 1 - row
        };
        let dst = &mut pixels[y * (width as usize) * 4..(y + 1) * (width as usize) * 4];
        match bit_count {
            1 | 4 | 8 => {
                for x in 0..width as usize {
                    let index = match bit_count {
                        1 => ((src[x / 8] >> (7 - (x % 8))) & 1) as usize,
                        4 => {
                            let byte = src[x / 2];
                            if x % 2 == 0 {
                                ((byte >> 4) & 0x0F) as usize
                            } else {
                                (byte & 0x0F) as usize
                            }
                        }
                        8 => src[x] as usize,
                        _ => unreachable!(),
                    };
                    let [r, g, b] = palette_color(&palette, index)?;
                    dst[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, 255]);
                }
            }
            16 => {
                for x in 0..width as usize {
                    let o = x * 2;
                    let v = u16::from_le_bytes([src[o], src[o + 1]]) as u32;
                    let (r, g, b, a) = map_masks(v, masks);
                    any_alpha_nonzero |= a != 0;
                    dst[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, a]);
                }
            }
            24 => {
                for x in 0..width as usize {
                    let o = x * 3;
                    dst[x * 4..x * 4 + 4].copy_from_slice(&[src[o + 2], src[o + 1], src[o], 255]);
                }
            }
            32 => {
                for x in 0..width as usize {
                    let o = x * 4;
                    let rgba = if uses_masks {
                        let v = u32::from_le_bytes([src[o], src[o + 1], src[o + 2], src[o + 3]]);
                        let (r, g, b, a) = map_masks(v, masks);
                        any_alpha_nonzero |= a != 0;
                        [r, g, b, a]
                    } else {
                        // BI_RGB 32bpp: high byte is alpha when any pixel uses it.
                        let a = src[o + 3];
                        any_alpha_nonzero |= a != 0;
                        [src[o + 2], src[o + 1], src[o], a]
                    };
                    dst[x * 4..x * 4 + 4].copy_from_slice(&rgba);
                }
            }
            _ => unreachable!(),
        }
    }

    // Some clipboard producers leave every alpha byte zero for opaque content
    // (including 32bpp BI_RGB screenshots). Treat that as opaque, never as an
    // entirely invisible image.
    if alpha_fallback_applies && !any_alpha_nonzero {
        for p in pixels.chunks_exact_mut(4) {
            p[3] = 255;
        }
    }
    RgbaImage::new(width, height, pixels)
}

// ---------------------------------------------------------------------------
// DIB encoding
// ---------------------------------------------------------------------------

/// Encode as a classic CF_DIB: 40-byte BITMAPINFOHEADER, 32bpp BI_RGB,
/// bottom-up BGRX rows. Alpha is discarded (decoded as opaque).
pub fn encode_dib_rgb(image: &RgbaImage) -> Result<Vec<u8>, ImageCodecError> {
    validate_rgba(image)?;
    let pixel_bytes = image.pixels.len();
    let mut out = Vec::with_capacity(40 + pixel_bytes);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(image.width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(image.height as i32).to_le_bytes()); // biHeight (bottom-up)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&BI_RGB.to_le_bytes()); // biCompression
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    debug_assert_eq!(out.len(), 40);

    let w = image.width as usize;
    for y in (0..image.height as usize).rev() {
        for x in 0..w {
            let i = (y * w + x) * 4;
            out.extend_from_slice(&[
                image.pixels[i + 2],
                image.pixels[i + 1],
                image.pixels[i],
                255,
            ]);
        }
    }
    Ok(out)
}

/// Encode as a CF_DIBV5-style DIB: 124-byte BITMAPV5HEADER, 32bpp
/// BI_BITFIELDS with RGBA channel masks, bottom-up RGBA rows (alpha kept).
pub fn encode_dib_rgba(image: &RgbaImage) -> Result<Vec<u8>, ImageCodecError> {
    validate_rgba(image)?;
    let pixel_bytes = image.pixels.len();
    let mut out = Vec::with_capacity(124 + pixel_bytes);
    out.extend_from_slice(&124u32.to_le_bytes()); // bV5Size
    out.extend_from_slice(&(image.width as i32).to_le_bytes()); // bV5Width
    out.extend_from_slice(&(image.height as i32).to_le_bytes()); // bV5Height (bottom-up)
    out.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    out.extend_from_slice(&BI_BITFIELDS.to_le_bytes()); // bV5Compression
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // bV5SizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // bV5XPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // bV5YPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5ClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5ClrImportant
    out.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // bV5RedMask
    out.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // bV5GreenMask
    out.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // bV5BlueMask
    out.extend_from_slice(&0xFF00_0000u32.to_le_bytes()); // bV5AlphaMask
    out.extend_from_slice(&LCS_SRGB.to_le_bytes()); // bV5CSType
    out.extend_from_slice(&[0u8; 36]); // bV5Endpoints (CIEXYZTRIPLE)
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5GammaRed
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5GammaGreen
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5GammaBlue
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5Intent
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5ProfileData
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5ProfileSize
    out.extend_from_slice(&0u32.to_le_bytes()); // bV5Reserved
    debug_assert_eq!(out.len(), 124);

    let w = image.width as usize;
    for y in (0..image.height as usize).rev() {
        let row = &image.pixels[y * w * 4..(y + 1) * w * 4];
        out.extend_from_slice(row); // RGBA bytes match the little-endian masks above
    }
    Ok(out)
}

/// Encode as a classic 40-byte BITMAPINFOHEADER DIB: 32bpp BI_RGB, bottom-up
/// rows in B,G,R,A byte order. Alpha is kept for callers that understand it;
/// [`decode_dib`] treats an all-zero alpha plane as opaque.
pub fn encode_dib_bgra(image: &RgbaImage) -> Result<Vec<u8>, ImageCodecError> {
    validate_rgba(image)?;
    let pixel_bytes = image.pixels.len();
    let mut out = Vec::with_capacity(40 + pixel_bytes);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(image.width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(image.height as i32).to_le_bytes()); // biHeight (bottom-up)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&BI_RGB.to_le_bytes()); // biCompression
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    debug_assert_eq!(out.len(), 40);

    let w = image.width as usize;
    for y in (0..image.height as usize).rev() {
        for x in 0..w {
            let i = (y * w + x) * 4;
            out.extend_from_slice(&[
                image.pixels[i + 2],
                image.pixels[i + 1],
                image.pixels[i],
                image.pixels[i + 3],
            ]);
        }
    }
    Ok(out)
}

/// Convert a packed clipboard DIB (BITMAPINFOHEADER / V4 / V5) to RGBA8 PNG.
/// Returns `(png_bytes, width, height)`.
pub fn dib_to_png(dib_bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let image = decode_dib(dib_bytes).map_err(|e| e.to_string())?;
    let (width, height) = (image.width, image.height);
    let png = encode_png(&image).map_err(|e| e.to_string())?;
    Ok((png, width, height))
}

/// Decode any PNG supported by the codec (RGB/RGBA/Gray/GrayAlpha/Indexed)
/// to a classic CF_DIB: 32bpp BGRA, bottom-up, 40-byte BITMAPINFOHEADER.
/// Returns `(dib_bytes, width, height)`.
pub fn png_to_dib(png_bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let image = decode_png_rgba(png_bytes).map_err(|e| e.to_string())?;
    let (width, height) = (image.width, image.height);
    let dib = encode_dib_bgra(&image).map_err(|e| e.to_string())?;
    Ok((dib, width, height))
}

/// Read the dimensions from a PNG header without decoding pixel data.
pub fn png_dimensions(png_bytes: &[u8]) -> Result<(u32, u32), String> {
    let decoder = png::Decoder::new(Cursor::new(png_bytes));
    let reader = decoder
        .read_info()
        .map_err(|e| format!("PNG header error: {e}"))?;
    let info = reader.info();
    if info.width == 0 || info.height == 0 {
        return Err("PNG has zero width or height".into());
    }
    Ok((info.width, info.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(width: u32, height: u32) -> RgbaImage {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[
                    (x * 37 + y * 11) as u8,
                    (y * 53 + x * 7) as u8,
                    (x * y * 19 + 23) as u8,
                    (x * 71 + y * 29 + 40) as u8,
                ]);
            }
        }
        RgbaImage::new(width, height, pixels).unwrap()
    }

    #[test]
    fn png_round_trip_preserves_rgba() {
        let image = sample(17, 9);
        let png = encode_png(&image).unwrap();
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let decoded = decode_png_rgba(&png).unwrap();
        assert_eq!(decoded, image);
    }

    #[test]
    fn dib_rgb_round_trip_is_opaque() {
        let image = sample(5, 3);
        let dib = encode_dib_rgb(&image).unwrap();
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(u16::from_le_bytes(dib[14..16].try_into().unwrap()), 32);
        let decoded = decode_dib(&dib).unwrap();
        assert_eq!(decoded.width, image.width);
        assert_eq!(decoded.height, image.height);
        for (src, dst) in image
            .pixels
            .chunks_exact(4)
            .zip(decoded.pixels.chunks_exact(4))
        {
            assert_eq!(&dst[..3], &src[..3]);
            assert_eq!(dst[3], 255);
        }
    }

    #[test]
    fn dib_v5_round_trip_preserves_alpha() {
        let image = sample(8, 6);
        let dib = encode_dib_rgba(&image).unwrap();
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 124);
        assert_eq!(
            u32::from_le_bytes(dib[16..20].try_into().unwrap()),
            BI_BITFIELDS
        );
        let decoded = decode_dib(&dib).unwrap();
        assert_eq!(decoded, image);
    }

    #[test]
    fn dib_and_png_round_trip_through_each_other() {
        let image = sample(6, 4);
        let png = encode_png(&image).unwrap();
        let from_png = decode_png_rgba(&png).unwrap();
        let dib = encode_dib_rgba(&from_png).unwrap();
        let from_dib = decode_dib(&dib).unwrap();
        let png2 = encode_png(&from_dib).unwrap();
        assert_eq!(decode_png_rgba(&png2).unwrap(), image);
    }

    #[test]
    fn dib_top_down_8bpp_palette_decodes() {
        // 3x2 top-down 8bpp with a 2-entry palette (red, green).
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&3i32.to_le_bytes());
        dib.extend_from_slice(&(-2i32).to_le_bytes()); // top-down
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&8u16.to_le_bytes());
        dib.extend_from_slice(&BI_RGB.to_le_bytes());
        dib.extend_from_slice(&8u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 8]); // biXPelsPerMeter, biYPelsPerMeter
        dib.extend_from_slice(&2u32.to_le_bytes()); // biClrUsed = 2
        dib.extend_from_slice(&0u32.to_le_bytes());
        // Palette entries: B,G,R,0
        dib.extend_from_slice(&[0, 0, 255, 0]);
        dib.extend_from_slice(&[0, 255, 0, 0]);
        // Row 0: 0,1,0 padded to 4 bytes; row 1: 1,1,0 padded.
        dib.extend_from_slice(&[0, 1, 0, 0]);
        dib.extend_from_slice(&[1, 1, 0, 0]);
        let image = decode_dib(&dib).unwrap();
        assert_eq!(image.width, 3);
        assert_eq!(image.height, 2);
        assert_eq!(image.pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(image.pixel(1, 0), [0, 255, 0, 255]);
        assert_eq!(image.pixel(0, 1), [0, 255, 0, 255]);
    }

    #[test]
    fn dib_40_byte_bitfields_with_external_masks_decodes() {
        // 2x1 bottom-up 32bpp, 40-byte header, external RGB masks, alpha absent.
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&2i32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&BI_BITFIELDS.to_le_bytes());
        dib.extend_from_slice(&8u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        dib.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
        dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        // pixels little-endian 0x00RRGGBB: (0x11,0x22,0x33), (0xAA,0xBB,0xCC)
        dib.extend_from_slice(&0x0011_2233u32.to_le_bytes());
        dib.extend_from_slice(&0x00AA_BBCCu32.to_le_bytes());
        let image = decode_dib(&dib).unwrap();
        assert_eq!(image.pixel(0, 0), [0x11, 0x22, 0x33, 255]);
        assert_eq!(image.pixel(1, 0), [0xAA, 0xBB, 0xCC, 255]);
    }

    #[test]
    fn rejects_truncated_and_oversized_inputs() {
        assert!(decode_dib(&[0u8; 39]).is_err());
        assert!(decode_png_rgba(b"not a png").is_err());
        let image = sample(2, 2);
        let mut dib = encode_dib_rgb(&image).unwrap();
        dib.truncate(dib.len() - 3);
        assert!(decode_dib(&dib).is_err());
        assert!(RgbaImage::new(0, 1, vec![]).is_err());
        assert!(RgbaImage::new(2, 2, vec![0; 15]).is_err());
    }
}

#[cfg(test)]
mod stage1b_codec_tests {
    use super::*;

    fn header_24(width: i32, height: i32, size_image: u32) -> Vec<u8> {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&width.to_le_bytes());
        dib.extend_from_slice(&height.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&BI_RGB.to_le_bytes());
        dib.extend_from_slice(&size_image.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        dib
    }

    fn two_by_two_24bpp(top_down: bool) -> Vec<u8> {
        let mut dib = header_24(2, if top_down { -2 } else { 2 }, 16);
        // Each 2-pixel row is 6 bytes padded to an 8-byte DIB stride.
        let top = [0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0, 0]; // red, green
        let bottom = [0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0, 0]; // blue, white
        if top_down {
            dib.extend_from_slice(&top);
            dib.extend_from_slice(&bottom);
        } else {
            dib.extend_from_slice(&bottom);
            dib.extend_from_slice(&top);
        }
        dib
    }

    fn header_32_rgb(width: i32, height: i32, pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&width.to_le_bytes());
        dib.extend_from_slice(&height.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&BI_RGB.to_le_bytes());
        dib.extend_from_slice(&((pixels.len() * 4) as u32).to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        for p in pixels {
            dib.extend_from_slice(p);
        }
        dib
    }

    #[test]
    fn dib_24bpp_bottom_up_and_top_down_match_pixel_for_pixel() {
        for top_down in [false, true] {
            let image = decode_dib(&two_by_two_24bpp(top_down)).unwrap();
            assert_eq!((image.width, image.height), (2, 2));
            assert_eq!(image.pixel(0, 0), [255, 0, 0, 255]);
            assert_eq!(image.pixel(1, 0), [0, 255, 0, 255]);
            assert_eq!(image.pixel(0, 1), [0, 0, 255, 255]);
            assert_eq!(image.pixel(1, 1), [255, 255, 255, 255]);
            let (png, w, h) = dib_to_png(&two_by_two_24bpp(top_down)).unwrap();
            assert_eq!((w, h), (2, 2));
            assert_eq!(decode_png_rgba(&png).unwrap(), image);
        }
    }

    #[test]
    fn dib_32bpp_rgb_all_zero_alpha_becomes_opaque() {
        // BI_RGB 32bpp, bottom-up 2x1: BGRX bytes with every alpha byte zero.
        let pixels = [[10, 20, 30, 0], [40, 50, 60, 0]];
        let image = decode_dib(&header_32_rgb(2, 1, &pixels)).unwrap();
        assert_eq!(image.pixel(0, 0), [30, 20, 10, 255]);
        assert_eq!(image.pixel(1, 0), [60, 50, 40, 255]);
    }

    #[test]
    fn dib_32bpp_rgb_nonzero_alpha_is_preserved() {
        let pixels = [[10, 20, 30, 128], [40, 50, 60, 0]];
        let image = decode_dib(&header_32_rgb(2, 1, &pixels)).unwrap();
        assert_eq!(image.pixel(0, 0), [30, 20, 10, 128]);
        assert_eq!(image.pixel(1, 0), [60, 50, 40, 0]);
    }

    #[test]
    fn png_dib_png_round_trip_is_pixel_exact() {
        let source = RgbaImage::new(
            3,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 64, 10, 20, 30, 200, 40, 50, 60, 1, 70,
                80, 90, 254,
            ],
        )
        .unwrap();
        let png = encode_png(&source).unwrap();
        assert_eq!(png_dimensions(&png).unwrap(), (3, 2));

        let (dib, w, h) = png_to_dib(&png).unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 3);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(dib[14..16].try_into().unwrap()), 32);
        assert_eq!(u32::from_le_bytes(dib[16..20].try_into().unwrap()), BI_RGB);
        // Bottom-up BGRA: the bottom-left source pixel is the first DIB pixel.
        assert_eq!(&dib[40..44], &[30, 20, 10, 200]);

        let (png2, w2, h2) = dib_to_png(&dib).unwrap();
        assert_eq!((w2, h2), (3, 2));
        assert_eq!(decode_png_rgba(&png2).unwrap(), source);
    }

    #[test]
    fn png_to_dib_expands_rgb_and_grayscale() {
        // RGB8 PNG (no alpha channel) -> opaque RGBA in the DIB.
        let mut rgb = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut rgb, 2, 1);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header()
                .unwrap()
                .write_image_data(&[1, 2, 3, 4, 5, 6])
                .unwrap();
        }
        let (dib, _, _) = png_to_dib(&rgb).unwrap();
        let decoded = decode_dib(&dib).unwrap();
        assert_eq!(decoded.pixel(0, 0), [1, 2, 3, 255]);
        assert_eq!(decoded.pixel(1, 0), [4, 5, 6, 255]);

        // 8-bit grayscale PNG -> opaque RGB gray in the DIB.
        let mut gray = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut gray, 2, 1);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header()
                .unwrap()
                .write_image_data(&[0, 200])
                .unwrap();
        }
        let (dib, _, _) = png_to_dib(&gray).unwrap();
        let decoded = decode_dib(&dib).unwrap();
        assert_eq!(decoded.pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(decoded.pixel(1, 0), [200, 200, 200, 255]);
    }
}
