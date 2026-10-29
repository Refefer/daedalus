use anyhow::{Context, bail};
use bytes::Bytes;
use opus::{Application, Bitrate, Channels, Decoder, Encoder};

use super::{DOWNLINK_RATE, FRAME};

/// Rates libopus accepts.
pub fn is_opus_rate(rate: u32) -> bool {
    matches!(rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000)
}

/// Decodes the device's mono Opus packets.
pub struct UplinkDecoder {
    decoder: Decoder,
    rate: u32,
    buf: Vec<f32>,
}

impl UplinkDecoder {
    pub fn new(rate: u32) -> anyhow::Result<Self> {
        if !is_opus_rate(rate) {
            bail!("unsupported Opus sample rate {rate}");
        }
        // 120 ms is the longest Opus packet.
        let buf = vec![0.0; rate as usize * 120 / 1000];
        Ok(Self { decoder: Decoder::new(rate, Channels::Mono)?, rate, buf })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn decode(&mut self, packet: &[u8]) -> anyhow::Result<&[f32]> {
        let n = self.decoder.decode_float(packet, &mut self.buf, false).context("Opus decode")?;
        Ok(&self.buf[..n])
    }
}

/// Encodes 24 kHz mono speech into 60 ms Opus frames for the device.
pub struct DownlinkEncoder {
    encoder: Encoder,
    frame_samples: usize,
}

impl DownlinkEncoder {
    pub fn new() -> anyhow::Result<Self> {
        let mut encoder = Encoder::new(DOWNLINK_RATE, Channels::Mono, Application::Audio)?;
        encoder.set_bitrate(Bitrate::Bits(32_000))?;
        let frame_samples = DOWNLINK_RATE as usize * FRAME.as_millis() as usize / 1000;
        Ok(Self { encoder, frame_samples })
    }

    /// Encoder delay in samples at [`DOWNLINK_RATE`] (the Ogg/Opus pre-skip, before scaling).
    pub fn lookahead(&mut self) -> anyhow::Result<u32> {
        Ok(u32::try_from(self.encoder.get_lookahead()?).unwrap_or(0))
    }

    /// Encode `pcm` (at [`DOWNLINK_RATE`]); the last frame is zero-padded.
    pub fn encode(&mut self, pcm: &[f32]) -> anyhow::Result<Vec<Bytes>> {
        let mut frames = Vec::with_capacity(pcm.len().div_ceil(self.frame_samples));
        let mut padded = vec![0.0f32; self.frame_samples];
        for chunk in pcm.chunks(self.frame_samples) {
            let input = if chunk.len() == self.frame_samples {
                chunk
            } else {
                padded[..chunk.len()].copy_from_slice(chunk);
                padded[chunk.len()..].fill(0.0);
                &padded
            };
            frames.push(Bytes::from(self.encoder.encode_vec_float(input, 4000).context("Opus encode")?));
        }
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .map(|i| 0.3 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin())
            .collect()
    }

    #[test]
    fn round_trip_keeps_length_and_energy() {
        let pcm = tone(DOWNLINK_RATE, 1.0);
        let frames = DownlinkEncoder::new().unwrap().encode(&pcm).unwrap();
        assert_eq!(frames.len(), 17); // 1 s / 60 ms, rounded up

        let mut dec = UplinkDecoder::new(DOWNLINK_RATE).unwrap();
        let out: Vec<f32> = frames.iter().flat_map(|f| dec.decode(f).unwrap().to_vec()).collect();
        assert_eq!(out.len(), 17 * 1440);
        let rms = |s: &[f32]| (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt();
        let (a, b) = (rms(&pcm[4800..19200]), rms(&out[4800..19200]));
        assert!((a - b).abs() / a < 0.2, "rms {a} vs {b}");
    }

    #[test]
    fn rejects_rates_opus_cannot_decode() {
        assert!(UplinkDecoder::new(44_100).is_err());
        assert!(UplinkDecoder::new(16_000).is_ok());
    }
}
