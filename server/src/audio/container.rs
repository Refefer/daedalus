//! Audio containers for the OpenAI-compatible gateway: decoding uploaded files and encoding
//! speech responses.

use std::borrow::Cow;
use std::io::Cursor;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};

use super::codec::DownlinkEncoder;

/// Mono audio decoded from an upload.
#[derive(Debug)]
pub struct Decoded {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl Decoded {
    pub fn duration_secs(&self) -> f32 {
        self.samples.len() as f32 / self.sample_rate as f32
    }
}

const SUPPORTED: &str = "supported formats are wav, ogg (opus), mp3, flac and m4a";

/// The audio is longer than the caller allows (an error from [`decode_upload_within`]).
#[derive(Debug)]
pub struct TooLong {
    pub limit: Duration,
}

impl std::fmt::Display for TooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the audio is longer than the limit of {}s", self.limit.as_secs())
    }
}

impl std::error::Error for TooLong {}

/// Stops decoding as soon as the audio is known to be too long: a small file can hold hours of
/// it (silence compresses to nearly nothing), which would otherwise be decoded in full first.
#[derive(Clone, Copy)]
struct Limit(Duration);

impl Limit {
    fn check(self, samples: usize, sample_rate: u32) -> anyhow::Result<()> {
        if sample_rate > 0 && samples as f64 / sample_rate as f64 > self.0.as_secs_f64() {
            return Err(TooLong { limit: self.0 }.into());
        }
        Ok(())
    }
}

/// Decode an uploaded audio file of any supported format to mono samples. Errors describe what
/// is wrong with the file, so they can be returned to the client as-is.
pub fn decode_upload(bytes: &[u8], filename: Option<&str>) -> anyhow::Result<Decoded> {
    decode_upload_within(bytes, filename, Duration::MAX)
}

/// [`decode_upload`], failing with [`TooLong`] (without decoding the rest) past `max` of audio.
pub fn decode_upload_within(bytes: &[u8], filename: Option<&str>, max: Duration) -> anyhow::Result<Decoded> {
    if bytes.is_empty() {
        bail!("the audio file is empty");
    }
    let limit = Limit(max);
    let decoded = if bytes.starts_with(b"RIFF") {
        decode_wav(bytes, limit)?
    } else if bytes.starts_with(b"OggS") {
        decode_ogg_opus(bytes, limit)?
    } else if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        bail!("WebM/Matroska audio is not supported; {SUPPORTED}");
    } else {
        decode_with_symphonia(bytes, filename, limit)?
    };
    if decoded.samples.is_empty() {
        bail!("the audio file contains no samples");
    }
    Ok(decoded)
}

fn downmix(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved.chunks_exact(channels).map(|c| c.iter().sum::<f32>() / channels as f32).collect()
}

fn decode_wav(bytes: &[u8], limit: Limit) -> anyhow::Result<Decoded> {
    let mut reader = hound::WavReader::new(Cursor::new(bytes)).context("invalid WAV file")?;
    let spec = reader.spec();
    if spec.sample_rate == 0 {
        bail!("invalid WAV file: a sample rate of 0");
    }
    // From the header, before reading a sample.
    limit.check(reader.duration() as usize, spec.sample_rate)?;
    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader.samples::<i32>().map(|s| s.map(|v| v as f32 / scale)).collect::<Result<_, _>>()?
        }
    };
    Ok(Decoded { samples: downmix(&interleaved, spec.channels as usize), sample_rate: spec.sample_rate })
}

/// Ogg/Opus per RFC 7845, decoded at 48 kHz.
fn decode_ogg_opus(bytes: &[u8], limit: Limit) -> anyhow::Result<Decoded> {
    const RATE: u32 = 48_000;
    let mut reader = PacketReader::new(Cursor::new(bytes));
    let head = reader.read_packet().context("invalid Ogg file")?.ok_or_else(|| anyhow!("empty Ogg file"))?;
    if head.data.starts_with(b"\x01vorbis") {
        bail!("Ogg Vorbis is not supported; {SUPPORTED}");
    }
    if !head.data.starts_with(b"OpusHead") || head.data.len() < 19 {
        bail!("unsupported Ogg stream; {SUPPORTED}");
    }
    let channels = head.data[9] as usize;
    let pre_skip = u16::from_le_bytes([head.data[10], head.data[11]]) as usize;
    let opus_channels = match channels {
        1 => opus::Channels::Mono,
        2 => opus::Channels::Stereo,
        n => bail!("Ogg/Opus with {n} channels is not supported"),
    };
    let mut decoder = opus::Decoder::new(RATE, opus_channels)?;
    let mut buf = vec![0f32; 5760 * channels];
    let mut samples = Vec::new();
    let mut seen_tags = false;
    while let Some(packet) = reader.read_packet().context("invalid Ogg file")? {
        if !seen_tags {
            seen_tags = true;
            if packet.data.starts_with(b"OpusTags") {
                continue;
            }
        }
        let n = decoder.decode_float(&packet.data, &mut buf, false).context("invalid Opus packet")?;
        samples.extend(downmix(&buf[..n * channels], channels));
        limit.check(samples.len().saturating_sub(pre_skip), RATE)?;
    }
    samples.drain(..pre_skip.min(samples.len()));
    Ok(Decoded { samples, sample_rate: RATE })
}

fn decode_with_symphonia(bytes: &[u8], filename: Option<&str>, limit: Limit) -> anyhow::Result<Decoded> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let mut hint = Hint::new();
    if let Some(ext) = filename.and_then(|f| f.rsplit_once('.')).map(|(_, e)| e) {
        hint.with_extension(ext);
    }
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&hint, source, FormatOptions::default(), MetadataOptions::default())
        .map_err(|_| anyhow!("unrecognized audio format; {SUPPORTED}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow!("the file has no audio track"))?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| anyhow!("the audio track has no codec parameters"))?
        .clone();
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| anyhow!("unsupported audio codec ({e}); {SUPPORTED}"))?;

    let mut samples = Vec::new();
    let mut sample_rate = params.sample_rate.unwrap_or(0);
    let mut interleaved: Vec<f32> = Vec::new();
    while let Some(packet) = format.next_packet().map_err(|e| anyhow!("corrupt audio file: {e}"))? {
        if packet.track_id != track_id {
            continue;
        }
        let buffer = decoder.decode(&packet).map_err(|e| anyhow!("corrupt audio file: {e}"))?;
        let spec = buffer.spec();
        sample_rate = spec.rate();
        let channels = spec.channels().count();
        buffer.copy_to_vec_interleaved(&mut interleaved);
        samples.extend(downmix(&interleaved, channels));
        limit.check(samples.len(), sample_rate)?;
    }
    if sample_rate == 0 {
        bail!("could not determine the sample rate");
    }
    Ok(Decoded { samples, sample_rate })
}

/// Signed 16-bit little-endian samples (the OpenAI-compatible `pcm` format, at 24 kHz).
pub fn pcm_s16le(pcm: &[f32]) -> Vec<u8> {
    pcm.iter().flat_map(|s| to_i16(*s).to_le_bytes()).collect()
}

fn to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
}

/// A complete 16-bit mono WAV file.
pub fn wav_bytes(pcm: &[f32], sample_rate: u32) -> anyhow::Result<Vec<u8>> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(&mut cursor, spec)?;
    for s in pcm {
        writer.write_sample(to_i16(*s))?;
    }
    writer.finalize()?;
    Ok(cursor.into_inner())
}

/// Opus frame length in 48 kHz samples (the unit of Ogg/Opus granule positions): 60 ms.
const GRANULE_PER_FRAME: u64 = 2880;

/// Streaming Ogg/Opus writer (RFC 7845) for 24 kHz mono speech in 60 ms packets. Each `push`
/// returns complete pages, so the output can be streamed to a client as it is produced.
pub struct OggOpusWriter {
    pages: PacketWriter<'static, Vec<u8>>,
    encoder: DownlinkEncoder,
    serial: u32,
    packets: u64,
    /// The newest packet is held back so the final one can carry the end-of-stream flag.
    held: Option<Bytes>,
}

impl OggOpusWriter {
    /// Creates the writer; the identification and comment headers are returned by the first
    /// `push` or `finish`.
    pub fn new() -> anyhow::Result<Self> {
        let mut encoder = DownlinkEncoder::new()?;
        // Pre-skip is expressed at 48 kHz; the encoder runs at 24 kHz.
        let pre_skip = u16::try_from(encoder.lookahead()? * 2).unwrap_or(0);
        let serial = uuid::Uuid::new_v4().as_u128() as u32;
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1); // version
        head.push(1); // channels
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&super::DOWNLINK_RATE.to_le_bytes()); // input sample rate
        head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        head.push(0); // channel mapping family
        let mut tags = Vec::new();
        tags.extend_from_slice(b"OpusTags");
        let vendor = b"tincan";
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes()); // no user comments

        let mut pages = PacketWriter::new(Vec::new());
        pages.write_packet(head, serial, PacketWriteEndInfo::EndPage, 0)?;
        pages.write_packet(tags, serial, PacketWriteEndInfo::EndPage, 0)?;
        Ok(Self { pages, encoder, serial, packets: 0, held: None })
    }

    fn write(&mut self, packet: Bytes, end: PacketWriteEndInfo) -> anyhow::Result<()> {
        self.packets += 1;
        let granule = self.packets * GRANULE_PER_FRAME;
        self.pages.write_packet(Cow::Owned(packet.to_vec()), self.serial, end, granule)?;
        Ok(())
    }

    fn take(&mut self) -> Bytes {
        Bytes::from(std::mem::take(self.pages.inner_mut()))
    }

    /// Encode 24 kHz mono samples; returns the finished pages (possibly empty).
    pub fn push(&mut self, pcm: &[f32]) -> anyhow::Result<Bytes> {
        let frames = self.encoder.encode(pcm)?;
        let Some((last, rest)) = frames.split_last() else { return Ok(self.take()) };
        let mut ready: Vec<Bytes> = self.held.take().into_iter().collect();
        ready.extend(rest.iter().cloned());
        let count = ready.len();
        for (i, packet) in ready.into_iter().enumerate() {
            // End the page after this batch so it can be sent immediately.
            let end = if i + 1 == count { PacketWriteEndInfo::EndPage } else { PacketWriteEndInfo::NormalPacket };
            self.write(packet, end)?;
        }
        self.held = Some(last.clone());
        Ok(self.take())
    }

    /// Write the final packet with the end-of-stream flag.
    pub fn finish(mut self) -> anyhow::Result<Bytes> {
        let last = match self.held.take() {
            Some(packet) => packet,
            // A stream needs at least one audio packet: use one frame of silence.
            None => self.encoder.encode(&[0.0])?.remove(0),
        };
        self.write(last, PacketWriteEndInfo::EndStream)?;
        Ok(self.take())
    }
}

/// Streaming MP3 encoder (LAME, CBR 64 kbps, 24 kHz mono).
pub struct Mp3Writer {
    encoder: mp3lame_encoder::Encoder,
}

impl Mp3Writer {
    pub fn new() -> anyhow::Result<Self> {
        use mp3lame_encoder::{Bitrate, Builder, Quality};
        let mut builder = Builder::new().ok_or_else(|| anyhow!("could not create the MP3 encoder"))?;
        builder.set_num_channels(1).map_err(|e| anyhow!("MP3 encoder: {e:?}"))?;
        builder.set_sample_rate(super::DOWNLINK_RATE).map_err(|e| anyhow!("MP3 encoder: {e:?}"))?;
        builder.set_brate(Bitrate::Kbps64).map_err(|e| anyhow!("MP3 encoder: {e:?}"))?;
        builder.set_quality(Quality::Good).map_err(|e| anyhow!("MP3 encoder: {e:?}"))?;
        let encoder = builder.build().map_err(|e| anyhow!("MP3 encoder: {e:?}"))?;
        Ok(Self { encoder })
    }

    pub fn push(&mut self, pcm: &[f32]) -> anyhow::Result<Bytes> {
        let samples: Vec<i16> = pcm.iter().map(|s| to_i16(*s)).collect();
        let mut out = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(samples.len()));
        self.encoder
            .encode_to_vec(mp3lame_encoder::MonoPcm(&samples), &mut out)
            .map_err(|e| anyhow!("MP3 encode: {e:?}"))?;
        Ok(Bytes::from(out))
    }

    pub fn finish(mut self) -> anyhow::Result<Bytes> {
        let mut out = Vec::with_capacity(7200);
        self.encoder
            .flush_to_vec::<mp3lame_encoder::FlushNoGap>(&mut out)
            .map_err(|e| anyhow!("MP3 flush: {e:?}"))?;
        Ok(Bytes::from(out))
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

    fn rms(s: &[f32]) -> f32 {
        (s.iter().map(|x| x * x).sum::<f32>() / s.len().max(1) as f32).sqrt()
    }

    #[test]
    fn wav_round_trips_and_downmixes() {
        let pcm = tone(16_000, 0.5);
        let decoded = decode_upload(&wav_bytes(&pcm, 16_000).unwrap(), Some("a.wav")).unwrap();
        assert_eq!(decoded.sample_rate, 16_000);
        assert_eq!(decoded.samples.len(), 8000);

        // 44.1 kHz stereo, 8-bit
        let spec = hound::WavSpec { channels: 2, sample_rate: 44_100, bits_per_sample: 8, sample_format: hound::SampleFormat::Int };
        let mut cursor = Cursor::new(Vec::new());
        let mut w = hound::WavWriter::new(&mut cursor, spec).unwrap();
        for s in tone(44_100, 0.25) {
            let v = (s * 127.0) as i8;
            w.write_sample(v).unwrap();
            w.write_sample(v).unwrap();
        }
        w.finalize().unwrap();
        let decoded = decode_upload(&cursor.into_inner(), None).unwrap();
        assert_eq!(decoded.sample_rate, 44_100);
        assert_eq!(decoded.samples.len(), 11_025);
        assert!((rms(&decoded.samples) - 0.3 / 2f32.sqrt()).abs() < 0.03);
    }

    fn ogg_packets(bytes: &[u8]) -> Vec<ogg::Packet> {
        let mut r = PacketReader::new(Cursor::new(bytes));
        let mut out = Vec::new();
        while let Some(p) = r.read_packet().unwrap() {
            out.push(p);
        }
        out
    }

    #[test]
    fn ogg_opus_output_matches_what_the_device_demuxer_accepts() {
        let mut w = OggOpusWriter::new().unwrap();
        let mut bytes = w.push(&tone(24_000, 0.5)).unwrap().to_vec();
        bytes.extend_from_slice(&w.push(&tone(24_000, 0.3)).unwrap());
        bytes.extend_from_slice(&w.finish().unwrap());
        assert!(bytes.starts_with(b"OggS"));

        let packets = ogg_packets(&bytes);
        let head = &packets[0].data;
        assert!(head.starts_with(b"OpusHead"));
        assert_eq!(head[8], 1, "version");
        assert_eq!(head[9], 1, "mono");
        assert_eq!(u32::from_le_bytes(head[12..16].try_into().unwrap()), 24_000);
        assert!(packets[1].data.starts_with(b"OpusTags"));
        let audio = &packets[2..];
        assert_eq!(audio.len(), 9 + 5); // ceil(0.5/0.06) + ceil(0.3/0.06)
        let mut last_granule = 0;
        for p in audio {
            // TOC config 3 (20 ms) x code 3 (multiple frames) etc.: check the duration via libopus.
            let dur = opus::packet::get_nb_samples(&p.data, 48_000).unwrap();
            assert!(dur <= 5760, "packet longer than 120 ms");
            if p.last_in_page() {
                assert!(p.absgp_page() > last_granule);
                last_granule = p.absgp_page();
            }
        }
        assert!(audio.last().unwrap().last_in_stream());
        assert_eq!(last_granule, 14 * GRANULE_PER_FRAME);
    }

    #[test]
    fn ogg_opus_round_trips_through_the_upload_decoder() {
        let pcm = tone(24_000, 1.0);
        let mut w = OggOpusWriter::new().unwrap();
        let mut bytes = w.push(&pcm).unwrap().to_vec();
        bytes.extend_from_slice(&w.finish().unwrap());
        let decoded = decode_upload(&bytes, Some("x.ogg")).unwrap();
        assert_eq!(decoded.sample_rate, 48_000);
        assert!((decoded.duration_secs() - 1.02).abs() < 0.05, "{}", decoded.duration_secs());
        assert!((rms(&decoded.samples[4800..40000]) - rms(&pcm)).abs() < 0.05);
    }

    #[test]
    fn mp3_round_trips_through_the_upload_decoder() {
        let pcm = tone(24_000, 1.0);
        let mut w = Mp3Writer::new().unwrap();
        let mut bytes = w.push(&pcm).unwrap().to_vec();
        bytes.extend_from_slice(&w.finish().unwrap());
        let decoded = decode_upload(&bytes, Some("x.mp3")).unwrap();
        assert_eq!(decoded.sample_rate, 24_000);
        assert!((decoded.duration_secs() - 1.0).abs() < 0.1, "{}", decoded.duration_secs());
    }

    #[test]
    fn rejects_garbage_and_unsupported_containers() {
        assert!(decode_upload(b"", None).is_err());
        // Two seconds of audio against a one-second limit, and a header claiming a rate of 0.
        let wav = wav_bytes(&vec![0.0; 32_000], 16_000).unwrap();
        let err = decode_upload_within(&wav, None, Duration::from_secs(1)).unwrap_err();
        assert!(err.downcast_ref::<TooLong>().is_some(), "{err:#}");
        assert!(decode_upload_within(&wav, None, Duration::from_secs(3)).is_ok());
        let mut no_rate = wav.to_vec();
        no_rate[24..28].fill(0);
        assert!(decode_upload(&no_rate, None).is_err());
        assert!(decode_upload(b"definitely not audio at all", Some("x.wav")).is_err());
        let webm = [0x1A, 0x45, 0xDF, 0xA3, 0, 0, 0, 0];
        assert!(decode_upload(&webm, None).unwrap_err().to_string().contains("WebM"));
    }

    #[test]
    fn pcm_is_little_endian_s16() {
        assert_eq!(pcm_s16le(&[0.0, 1.0, -1.0]), [0, 0, 0xFF, 0x7F, 0x01, 0x80]);
    }
}
