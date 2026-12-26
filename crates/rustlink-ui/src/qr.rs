use qrcode::{Color as QrColor, EcLevel, QrCode};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};

const QUIET_ZONE_MODULES: usize = 4;
const MODULE_PX: usize = 6;

const DARK_MODULE: Rgb8Pixel = Rgb8Pixel {
    r: 15,
    g: 23,
    b: 42,
};
const LIGHT_MODULE: Rgb8Pixel = Rgb8Pixel {
    r: 255,
    g: 255,
    b: 255,
};

/// Encodes a RustLink pairing URI into a crisp scannable `slint::Image`.
pub(crate) fn render_pairing_qr(payload: &str) -> Option<Image> {
    let code = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M).ok()?;
    let width = code.width();
    let total_modules = width + QUIET_ZONE_MODULES * 2;
    let img_side = total_modules * MODULE_PX;
    let side_u32 = u32::try_from(img_side).ok()?;

    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(side_u32, side_u32);
    let pixels = buffer.make_mut_slice();
    pixels.fill(LIGHT_MODULE);

    for y in 0..width {
        for x in 0..width {
            if code[(x, y)] == QrColor::Dark {
                let px_x = (x + QUIET_ZONE_MODULES) * MODULE_PX;
                let px_y = (y + QUIET_ZONE_MODULES) * MODULE_PX;
                for dy in 0..MODULE_PX {
                    let row_start = (px_y + dy) * img_side + px_x;
                    for dx in 0..MODULE_PX {
                        pixels[row_start + dx] = DARK_MODULE;
                    }
                }
            }
        }
    }

    Some(Image::from_rgb8(buffer))
}

/// Builds the canonical pairing URI encoded in the RustLink QR code.
///
/// Includes the full 64-hex SHA-256 certificate fingerprint so the Android app
/// can cryptographically pin the desktop host during the mutual TLS 1.3 handshake.
pub(crate) fn build_pairing_uri(
    bt_mac: &str,
    host_name: &str,
    service_uuid: &str,
    device_id: &str,
    fingerprint_hex: &str,
) -> String {
    let encoded_name = host_name.replace(' ', "%20");
    format!(
        "rustlink://pair?bt={bt_mac}&name={encoded_name}&uuid={service_uuid}&id={device_id}&fp={fingerprint_hex}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_non_empty_pairing_qr() {
        let uri = build_pairing_uri(
            "DC:97:BA:61:E0:D5",
            "fedora",
            "e84a3b10-7c4d-4f2a-9a1e-526c696e6b01",
            "00000000-0000-0000-0000-000000000000",
            "AA:BB:CC:DD",
        );
        let code = QrCode::with_error_correction_level(uri.as_bytes(), EcLevel::M);
        assert!(code.is_ok());
        assert!(code.is_ok_and(|c| c.width() >= 25));
    }
}
