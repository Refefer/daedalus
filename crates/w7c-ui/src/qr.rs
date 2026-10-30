//! QR codes as images, drawn without a quiet zone (the UI puts them on a white panel).

use qrcodegen::{QrCode, QrCodeEcc};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};

/// Renders `payload` with whole-pixel modules, as close to `target` pixels wide as possible.
pub fn image(payload: &str, target: u32) -> Image {
    let Ok(code) = QrCode::encode_text(payload, QrCodeEcc::Medium) else {
        log::warn!("QR payload too long ({} bytes)", payload.len());
        return Image::default();
    };
    let modules = code.size() as u32;
    let scale = (target / modules).max(1);
    let side = modules * scale;
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(side, side);
    let pixels = buffer.make_mut_slice();
    for y in 0..side {
        for x in 0..side {
            let dark = code.get_module((x / scale) as i32, (y / scale) as i32);
            let v = if dark { 0 } else { 255 };
            pixels[(y * side + x) as usize] = Rgb8Pixel { r: v, g: v, b: v };
        }
    }
    Image::from_rgb8(buffer)
}
