//! Screenshots as PNG: the panel's RGB565 frame, widened to 8-bit RGB and deflated (screens are
//! mostly flat colour: a full 800×480 frame comes to 20–40 KB), and as the
//! `data:` URL an OpenAI-compatible chat request takes for a picture.

use miniz_oxide::deflate::compress_to_vec_zlib;

/// Fast over small: deflating a frame is the slow part, and screens compress well anyway.
const LEVEL: u8 = 1;

/// A PNG of `width × height` RGB565 pixels, row by row.
///
/// # Panics
/// If `pixels` doesn't hold exactly `width × height` pixels.
pub fn from_rgb565(pixels: &[u16], width: usize, height: usize) -> Vec<u8> {
    assert_eq!(pixels.len(), width * height, "pixel count");
    let mut raw = Vec::with_capacity(height * (1 + width * 3));
    for row in pixels.chunks_exact(width) {
        raw.push(0); // filter: none
        for &p in row {
            let (r, g, b) = ((p >> 11) & 0x1f, (p >> 5) & 0x3f, p & 0x1f);
            // Widen by repeating the top bits, so white stays 255.
            raw.extend_from_slice(&[(r << 3 | r >> 2) as u8, (g << 2 | g >> 4) as u8, (b << 3 | b >> 2) as u8]);
        }
    }
    let data = compress_to_vec_zlib(&raw, LEVEL);
    drop(raw);

    let mut png = Vec::with_capacity(data.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB, deflate, no filter set, no interlace
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"IDAT", &data);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for &byte in parts.iter().flat_map(|p| p.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// `data:image/png;base64,…` for a chat message's `image_url`.
pub fn data_url(png: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(22 + png.len().div_ceil(3) * 4);
    out.push_str("data:image/png;base64,");
    for group in png.chunks(3) {
        let n = group.iter().enumerate().fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= group.len() { ALPHABET[(n >> (18 - 6 * i) & 0x3f) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniz_oxide::inflate::decompress_to_vec_zlib;

    #[test]
    fn a_frame_round_trips() {
        // 3×2: white, red, green / blue, black, mid grey.
        let pixels = [0xffff, 0xf800, 0x07e0, 0x001f, 0x0000, 0x8410];
        let png = from_rgb565(&pixels, 3, 2);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 3);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
        // The IHDR CRC, as any decoder checks it.
        assert_eq!(u32::from_be_bytes(png[29..33].try_into().unwrap()), crc32(&[b"IHDR", &png[16..29]]));
        let len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let raw = decompress_to_vec_zlib(&png[41..41 + len]).unwrap();
        assert_eq!(
            raw,
            [0, 255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 0, 132, 130, 132]
        );
        assert!(png.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82]));
    }

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc32(&[b"123456789"]), 0xcbf4_3926);
    }

    #[test]
    fn data_urls_are_standard_base64() {
        assert_eq!(data_url(b""), "data:image/png;base64,");
        assert_eq!(data_url(b"f"), "data:image/png;base64,Zg==");
        assert_eq!(data_url(b"fo"), "data:image/png;base64,Zm8=");
        assert_eq!(data_url(b"foo"), "data:image/png;base64,Zm9v");
        assert_eq!(data_url(b"foob\xff"), "data:image/png;base64,Zm9vYv8=");
    }
}
