//! Screenshots as PNG: the panel's RGB565 frame, widened to 8-bit RGB and deflated (screens are
//! mostly flat colour: a full 800×480 frame comes to 20–40 KB), and as the
//! `data:` URL an OpenAI-compatible chat request takes for a picture.

use miniz_oxide::deflate::core::{CompressorOxide, TDEFLFlush, TDEFLStatus, compress, create_comp_flags_from_zip_params};

/// Fast over small: deflating a frame is the slow part, and screens compress well anyway.
const LEVEL: u8 = 1;

/// A PNG of `width × height` RGB565 pixels (see [`PngEncoder`]).
///
/// # Panics
/// If `pixels` doesn't hold exactly `width × height` pixels.
pub fn from_rgb565(pixels: &[u16], width: usize, height: usize) -> Vec<u8> {
    assert_eq!(pixels.len(), width * height, "pixel count");
    let mut png = PngEncoder::new(width, height);
    png.push(pixels);
    png.finish()
}

/// Makes a PNG of RGB565 pixels given a few rows at a time (on the device, strips copied off the
/// screen). Each row is widened to RGB and deflated as it comes, so neither the frame nor an RGB
/// copy of it is ever needed in one piece.
pub struct PngEncoder {
    width: usize,
    height: usize,
    rows: usize,
    compressor: Box<CompressorOxide>,
    data: Vec<u8>,
    scratch: Vec<u8>,
    row_bytes: Vec<u8>,
}

impl PngEncoder {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            rows: 0,
            // zlib framing (positive window bits), default strategy.
            compressor: Box::new(CompressorOxide::new(create_comp_flags_from_zip_params(LEVEL.into(), 1, 0))),
            data: Vec::with_capacity(64 * 1024),
            scratch: vec![0u8; 16 * 1024],
            row_bytes: Vec::with_capacity(1 + width * 3),
        }
    }

    /// The next whole rows. Rows past the height are ignored.
    ///
    /// # Panics
    /// If `pixels` isn't a whole number of rows.
    pub fn push(&mut self, pixels: &[u16]) {
        assert_eq!(pixels.len() % self.width, 0, "whole rows");
        for row in pixels.chunks_exact(self.width) {
            if self.rows == self.height {
                return;
            }
            self.rows += 1;
            self.row_bytes.clear();
            self.row_bytes.push(0); // filter: none
            for &p in row {
                let (r, g, b) = ((p >> 11) & 0x1f, (p >> 5) & 0x3f, p & 0x1f);
                // Widen by repeating the top bits, so white stays 255.
                self.row_bytes.extend_from_slice(&[(r << 3 | r >> 2) as u8, (g << 2 | g >> 4) as u8, (b << 3 | b >> 2) as u8]);
            }
            deflate(&mut self.compressor, &self.row_bytes, &mut self.data, &mut self.scratch, TDEFLFlush::None);
        }
    }

    /// The PNG.
    ///
    /// # Panics
    /// If fewer rows than the height were pushed.
    pub fn finish(mut self) -> Vec<u8> {
        assert_eq!(self.rows, self.height, "row count");
        deflate(&mut self.compressor, &[], &mut self.data, &mut self.scratch, TDEFLFlush::Finish);
        let mut png = Vec::with_capacity(self.data.len() + 64);
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut header = Vec::with_capacity(13);
        header.extend_from_slice(&(self.width as u32).to_be_bytes());
        header.extend_from_slice(&(self.height as u32).to_be_bytes());
        header.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB, deflate, no filter set, no interlace
        chunk(&mut png, b"IHDR", &header);
        chunk(&mut png, b"IDAT", &self.data);
        chunk(&mut png, b"IEND", &[]);
        png
    }
}

/// Feeds `input` to the compressor, appending what comes out (through `scratch`) to `out`; with
/// [`TDEFLFlush::Finish`], until the stream is complete.
fn deflate(compressor: &mut CompressorOxide, mut input: &[u8], out: &mut Vec<u8>, scratch: &mut [u8], flush: TDEFLFlush) {
    loop {
        let (status, used, written) = compress(compressor, input, scratch, flush);
        out.extend_from_slice(&scratch[..written]);
        input = &input[used..];
        match status {
            TDEFLStatus::Done => return,
            // Everything taken and nothing more waiting to come out: the next row can go in.
            TDEFLStatus::Okay if input.is_empty() && flush != TDEFLFlush::Finish && written < scratch.len() => return,
            TDEFLStatus::Okay => {}
            other => panic!("deflate failed: {other:?}"),
        }
    }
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
    fn a_whole_frame_decodes_to_its_pixels() {
        let (width, height) = (800, 480);
        let pixels: Vec<u16> = (0..width * height).map(|i| if (i / width) % 7 == 0 { 0xf800 } else { (i % 64) as u16 }).collect();
        let png = from_rgb565(&pixels, width, height);
        let len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        let raw = decompress_to_vec_zlib(&png[41..41 + len]).unwrap();
        assert_eq!(raw.len(), height * (1 + width * 3));
        // Row 7 starts with its filter byte, then red.
        assert_eq!(&raw[7 * (1 + width * 3)..][..4], [0, 255, 0, 0]);
    }

    #[test]
    fn strips_make_the_same_picture() {
        let (width, height) = (40, 30);
        let pixels: Vec<u16> = (0..width * height).map(|i| (i * 37) as u16).collect();
        let mut png = PngEncoder::new(width, height);
        for strip in pixels.chunks(width * 8) {
            png.push(strip);
        }
        assert_eq!(png.finish(), from_rgb565(&pixels, width, height));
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
