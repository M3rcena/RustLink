use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

const MAX_DECODED_ICON_DIM: u32 = 256;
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

/// Decodes a base64-encoded PNG icon from a companion notification or media cover into RGBA8.
pub(crate) fn decode_png_base64(encoded: &str) -> Option<DecodedRgbaIcon> {
    let raw_png = STANDARD.decode(encoded.as_bytes()).ok()?;
    decode_png_bytes(&raw_png)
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

/// Returns a cached `slint::Image` for `cache_key`, decoding `base64_png` on miss.
/// Must be called on the Slint UI thread.
pub(crate) fn cached_slint_image(cache_key: &str, base64_png: &str) -> Option<Image> {
    UI_IMAGE_CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        if let Some(img) = map.get(cache_key) {
            return Some(img.clone());
        }
        let decoded = decode_png_base64(base64_png)?;
        let img = decoded.to_slint_image();
        if map.len() >= MAX_CACHED_ICONS {
            map.clear();
        }
        map.insert(cache_key.to_owned(), img.clone());
        Some(img)
    })
}
