use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

const MAX_DECODED_ICON_DIM: u32 = 1024;
const MAX_CACHED_ICONS: usize = 96;

/// Decoded 8-bit RGBA image ready for Slint rendering or D-Bus `image-data`.
#[derive(Debug, Clone)]
pub(crate) struct DecodedRgbaIcon {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
}

impl DecodedRgbaIcon {
    pub(crate) fn to_slint_image(&self) -> Image {
        let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(self.width, self.height);
        buffer.make_mut_bytes().copy_from_slice(&self.rgba);
        Image::from_rgba8(buffer)
    }
}

/// Decodes a base64-encoded PNG or JPEG image (notification icon or HD track
/// artwork) into tightly packed RGBA8 pixels.
pub(crate) fn decode_png_base64(encoded: &str) -> Option<DecodedRgbaIcon> {
    let raw = STANDARD.decode(encoded.as_bytes()).ok()?;
    decode_image_bytes(&raw)
}

pub(crate) fn decode_image_bytes(raw: &[u8]) -> Option<DecodedRgbaIcon> {
    if raw.len() >= 3 && raw[0] == 0xFF && raw[1] == 0xD8 && raw[2] == 0xFF {
        decode_jpeg_bytes(raw)
    } else {
        decode_png_bytes(raw)
    }
}

fn decode_jpeg_bytes(raw_jpeg: &[u8]) -> Option<DecodedRgbaIcon> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(usize::try_from(MAX_DECODED_ICON_DIM).ok()?)
        .set_max_height(usize::try_from(MAX_DECODED_ICON_DIM).ok()?);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(raw_jpeg), options);
    let rgba = decoder.decode().ok()?;
    let info = decoder.info()?;
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    if width == 0 || height == 0 || width > MAX_DECODED_ICON_DIM || height > MAX_DECODED_ICON_DIM {
        return None;
    }
    let expected_len = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    if rgba.len() != expected_len {
        return None;
    }
    Some(DecodedRgbaIcon {
        width,
        height,
        rgba,
    })
}

fn decode_png_bytes(raw_png: &[u8]) -> Option<DecodedRgbaIcon> {
    let mut decoder = png::Decoder::new(Cursor::new(raw_png));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;

    let info = reader.info();
    if info.width == 0
        || info.height == 0
        || info.width > MAX_DECODED_ICON_DIM
        || info.height > MAX_DECODED_ICON_DIM
    {
        return None;
    }

    let buf_size = reader.output_buffer_size()?;
    let mut buf = vec![0u8; buf_size];
    let frame = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..frame.buffer_size()];

    let rgba = match frame.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((frame.width * frame.height * 4) as usize);
            for chunk in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((frame.width * frame.height * 4) as usize);
            for chunk in bytes.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((frame.width * frame.height * 4) as usize);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };

    let expected_len = usize::try_from(frame.width)
        .ok()?
        .checked_mul(usize::try_from(frame.height).ok()?)?
        .checked_mul(4)?;
    if rgba.len() != expected_len {
        return None;
    }

    Some(DecodedRgbaIcon {
        width: frame.width,
        height: frame.height,
        rgba,
    })
}

thread_local! {
    /// UI-thread cache storing ref-counted `slint::Image` handles directly so
    /// repeated UI snapshots reuse uploaded textures with zero pixel copies.
    static UI_IMAGE_CACHE: RefCell<HashMap<String, Image>> = RefCell::new(HashMap::new());
}

/// Returns an already-cached `slint::Image` without decoding anything.
/// Must be called on the Slint UI thread.
pub(crate) fn get_cached_slint_image(cache_key: &str) -> Option<Image> {
    UI_IMAGE_CACHE.with(|cell| cell.borrow().get(cache_key).cloned())
}

/// Caches a decoded `slint::Image` from raw JPEG/PNG bytes under `cache_key`.
/// Must be called on the Slint UI thread.
pub(crate) fn cache_slint_image_bytes(cache_key: &str, raw_bytes: &[u8]) -> Option<Image> {
    UI_IMAGE_CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        if let Some(img) = map.get(cache_key) {
            return Some(img.clone());
        }
        let decoded = decode_image_bytes(raw_bytes)?;
        let img = decoded.to_slint_image();
        if map.len() >= MAX_CACHED_ICONS {
            map.clear();
        }
        map.insert(cache_key.to_owned(), img.clone());
        Some(img)
    })
}

/// Returns a cached `slint::Image` for `cache_key`, decoding `base64_img` on miss.
/// Must be called on the Slint UI thread.
pub(crate) fn cached_slint_image(cache_key: &str, base64_img: &str) -> Option<Image> {
    UI_IMAGE_CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        if let Some(img) = map.get(cache_key) {
            return Some(img.clone());
        }
        let decoded = decode_png_base64(base64_img)?;
        let img = decoded.to_slint_image();
        if map.len() >= MAX_CACHED_ICONS {
            map.clear();
        }
        map.insert(cache_key.to_owned(), img.clone());
        Some(img)
    })
}
