use std::collections::HashMap;
use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::ExtendedColorType;
use image::ImageEncoder;
use openh264::decoder::Decoder as H264Decoder;
use openh264::encoder::{Encoder as H264Encoder, EncoderConfig};
use openh264::formats::{RgbaSliceU8, YUVBuffer, YUVSource};
use openh264::OpenH264API;
use opus::{Application, Channels, Decoder as OpusDecoder, Encoder as OpusEncoder};

use crate::quality::{VideoLayer, LOW_LAYER_PROFILE};

const SAMPLE_RATE: u32 = 48000;
const CHANNELS: Channels = Channels::Mono;
pub const OPUS_FRAME_SIZE: usize = 960; // 20ms at 48kHz
const MAX_OPUS_PACKET: usize = 4000;

// ── Audio Encoder ────────────────────────────────────────────────────

pub struct AudioEncoder {
    encoder: OpusEncoder,
    /// Reused per-call scratch; encode() returns a right-sized copy of the
    /// encoded prefix instead of a 4 KB allocation per 20 ms frame.
    scratch: Vec<u8>,
}

impl AudioEncoder {
    pub fn new() -> anyhow::Result<Self> {
        let mut encoder = OpusEncoder::new(SAMPLE_RATE, CHANNELS, Application::Voip)?;
        encoder.set_inband_fec(true)?;
        encoder.set_packet_loss_perc(5)?;
        // DTX: during silence the encoder emits tiny "nothing to send" frames
        // (see `is_dtx_frame`) that the sender skips, so a muted-in-practice
        // participant costs almost no bandwidth or receiver CPU.
        encoder.set_dtx(true)?;
        // 6 of 10: near-max quality for voice at a fraction of the CPU of the
        // default 10 — matters on phones encoding every 20 ms.
        encoder.set_complexity(6)?;
        Ok(Self {
            encoder,
            scratch: vec![0u8; MAX_OPUS_PACKET],
        })
    }

    pub fn encode(&mut self, pcm: &[i16]) -> Option<Vec<u8>> {
        if pcm.len() != OPUS_FRAME_SIZE {
            tracing::warn!(
                "AudioEncoder::encode requires exactly 960 samples, got {}",
                pcm.len()
            );
            return None;
        }
        match self.encoder.encode(pcm, &mut self.scratch) {
            Ok(n) => Some(self.scratch[..n].to_vec()),
            Err(e) => {
                tracing::warn!("Opus encode error: {e}");
                None
            }
        }
    }
}

/// Opus DTX "no transmission" frames are at most 2 bytes; there is nothing
/// worth sending in them.
pub fn is_dtx_frame(encoded: &[u8]) -> bool {
    encoded.len() <= 2
}

// ── Audio Decoder ────────────────────────────────────────────────────

pub struct AudioDecoder {
    decoder: OpusDecoder,
    /// Reused per-call scratch; decode() returns a right-sized copy so callers
    /// keep an owned frame without a full-frame zeroed allocation per packet.
    scratch: Vec<i16>,
}

impl AudioDecoder {
    pub fn new() -> anyhow::Result<Self> {
        let decoder = OpusDecoder::new(SAMPLE_RATE, CHANNELS)?;
        Ok(Self {
            decoder,
            scratch: vec![0i16; OPUS_FRAME_SIZE],
        })
    }

    pub fn decode(&mut self, opus_data: &[u8], packet_lost: bool) -> Option<Vec<i16>> {
        match self.decoder.decode(opus_data, &mut self.scratch, packet_lost) {
            Ok(n) => Some(self.scratch[..n].to_vec()),
            Err(e) => {
                tracing::warn!("Opus decode error: {e}");
                None
            }
        }
    }
}

// ── Video Encoder (H.264 via OpenH264) ───────────────────────────────

pub struct VideoEncoder {
    encoder: H264Encoder,
    width: u32,
    height: u32,
    /// Profile the encoder was configured with (the call-size profile).
    base_bitrate_bps: u32,
    base_fps: f32,
    /// What the inner encoder is currently running at (base, or reduced by
    /// the send-quality controller / a peer-requested cap).
    active_bitrate_bps: u32,
    active_fps: f32,
    /// Rate requested via `set_runtime_rate` that the inner encoder couldn't
    /// take yet (OpenH264 initializes lazily on the first frame and rejects
    /// options before that); applied right after the next encode.
    pending_rate: Option<(u32, f32)>,
}

impl VideoEncoder {
    #[cfg(test)]
    pub fn new(width: u32, height: u32) -> anyhow::Result<Self> {
        Self::new_with_config(width, height, 400_000, 12.0)
    }

    pub fn new_with_config(
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: f32,
    ) -> anyhow::Result<Self> {
        let api = OpenH264API::from_source();
        let config = EncoderConfig::new()
            .bitrate(openh264::encoder::BitRate::from_bps(bitrate_bps))
            .max_frame_rate(openh264::encoder::FrameRate::from_hz(fps))
            .rate_control_mode(openh264::encoder::RateControlMode::Bitrate);
        let encoder = H264Encoder::with_api_config(api, config)
            .map_err(|e| anyhow::anyhow!("failed to create H264 encoder: {e}"))?;
        Ok(Self {
            encoder,
            width,
            height,
            base_bitrate_bps: bitrate_bps,
            base_fps: fps,
            active_bitrate_bps: bitrate_bps,
            active_fps: fps,
            pending_rate: None,
        })
    }

    pub fn base_bitrate_bps(&self) -> u32 {
        self.base_bitrate_bps
    }

    pub fn base_fps(&self) -> f32 {
        self.base_fps
    }

    /// The rate in effect, or requested and applied on the next frame.
    #[cfg(test)]
    pub fn active_bitrate_bps(&self) -> u32 {
        self.pending_rate.map_or(self.active_bitrate_bps, |(b, _)| b)
    }

    #[cfg(test)]
    pub fn active_fps(&self) -> f32 {
        self.pending_rate.map_or(self.active_fps, |(_, f)| f)
    }

    /// Builds a replacement encoder (new resolution and/or base profile) that
    /// keeps running at the congestion-reduced rate `previous` was at, instead
    /// of snapping back to the uncongested base until the next stats tick.
    pub fn rebuilt_from(
        previous: &VideoEncoder,
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: f32,
    ) -> anyhow::Result<Self> {
        let mut encoder = Self::new_with_config(width, height, bitrate_bps, fps)?;
        let (prev_bitrate, prev_fps) = previous
            .pending_rate
            .unwrap_or((previous.active_bitrate_bps, previous.active_fps));
        let congested_bitrate = prev_bitrate < previous.base_bitrate_bps;
        let congested_fps = prev_fps < previous.base_fps;
        if congested_bitrate || congested_fps {
            let bitrate = if congested_bitrate {
                prev_bitrate.min(bitrate_bps)
            } else {
                bitrate_bps
            };
            let target_fps = if congested_fps {
                prev_fps.min(fps)
            } else {
                fps
            };
            encoder.set_runtime_rate(bitrate, target_fps);
        }
        Ok(encoder)
    }

    /// Retarget bitrate/frame rate in place. Unlike rebuilding the encoder
    /// this keeps the reference chain, so no forced keyframe is needed.
    /// Values are clamped to the base profile.
    pub fn set_runtime_rate(&mut self, bitrate_bps: u32, fps: f32) {
        let bitrate_bps = bitrate_bps.clamp(1, self.base_bitrate_bps);
        let fps = fps.clamp(1.0, self.base_fps);
        self.pending_rate = None;
        if bitrate_bps != self.active_bitrate_bps {
            let mut info = openh264_sys2::SBitrateInfo {
                iLayer: openh264_sys2::SPATIAL_LAYER_ALL,
                iBitrate: bitrate_bps as i32,
            };
            // SAFETY: ENCODER_OPTION_BITRATE takes a pointer to SBitrateInfo,
            // which lives for the duration of the call.
            let rc = unsafe {
                self.encoder.raw_api().set_option(
                    openh264_sys2::ENCODER_OPTION_BITRATE,
                    (&mut info as *mut openh264_sys2::SBitrateInfo).cast(),
                )
            };
            if rc == 0 {
                tracing::info!(
                    "Video encoder bitrate {} -> {bitrate_bps} bps",
                    self.active_bitrate_bps
                );
                self.active_bitrate_bps = bitrate_bps;
            } else {
                // Not initialized yet (no frame encoded): retry after the
                // next frame instead of silently running at the base rate.
                tracing::debug!("Deferring encoder bitrate change (rc={rc})");
                self.pending_rate = Some((bitrate_bps, fps));
            }
        }
        if (fps - self.active_fps).abs() > f32::EPSILON {
            let mut value = fps;
            // SAFETY: ENCODER_OPTION_FRAME_RATE takes a pointer to a float.
            let rc = unsafe {
                self.encoder.raw_api().set_option(
                    openh264_sys2::ENCODER_OPTION_FRAME_RATE,
                    (&mut value as *mut f32).cast(),
                )
            };
            if rc == 0 {
                self.active_fps = fps;
            } else {
                tracing::debug!("Deferring encoder frame rate change (rc={rc})");
                self.pending_rate = Some((bitrate_bps, fps));
            }
        }
    }

    pub fn encode(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        keyframe: bool,
    ) -> Option<Vec<u8>> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4));
        match expected {
            Some(n) if n == rgba.len() => {}
            _ => {
                tracing::warn!(
                    "RGBA buffer size mismatch: got {} for {}x{}",
                    rgba.len(),
                    width,
                    height
                );
                return None;
            }
        }

        // Bookkeeping only: openh264's Encoder re-initializes itself when the
        // incoming frame dimensions change (see openh264 encoder.rs reinit).
        if width != self.width || height != self.height {
            self.width = width;
            self.height = height;
        }

        if keyframe {
            self.encoder.force_intra_frame();
        }

        let rgba_source = RgbaSliceU8::new(rgba, (width as usize, height as usize));
        let yuv = YUVBuffer::from_rgb_source(rgba_source);

        let encoded = match self.encoder.encode(&yuv) {
            Ok(bitstream) => Some(bitstream.to_vec()).filter(|data| !data.is_empty()),
            Err(e) => {
                tracing::warn!("H264 encode error: {e}");
                None
            }
        };
        if let Some((bitrate, fps)) = self.pending_rate {
            self.set_runtime_rate(bitrate, fps);
        }
        encoded
    }
}

// ── Video Decoder (H.264 -> RGBA/JPEG) ───────────────────────────────

pub struct VideoDecoder {
    decoder: H264Decoder,
}

impl VideoDecoder {
    pub fn new() -> anyhow::Result<Self> {
        let decoder = H264Decoder::new()
            .map_err(|e| anyhow::anyhow!("failed to create H264 decoder: {e}"))?;
        Ok(Self { decoder })
    }

    pub fn decode_rgba(&mut self, h264_data: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
        match self.decoder.decode(h264_data) {
            Ok(Some(frame)) => {
                let (width, height) = frame.dimensions();
                let mut rgba = vec![0u8; frame.rgba8_len()];
                frame.write_rgba8(&mut rgba);
                Some((rgba, width as u32, height as u32))
            }
            Ok(None) => None,
            Err(e) => {
                tracing::warn!("H264 decode error: {e}");
                None
            }
        }
    }
}

pub fn encode_jpeg(rgba: &[u8], width: u32, height: u32, quality: u8) -> Option<Vec<u8>> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4));
    match expected {
        Some(n) if n == rgba.len() => {}
        _ => {
            tracing::warn!(
                "JPEG encode buffer size mismatch: got {} for {}x{}",
                rgba.len(),
                width,
                height
            );
            return None;
        }
    }

    let rgb: Vec<u8> = rgba
        .chunks_exact(4)
        .flat_map(|px| [px[0], px[1], px[2]])
        .collect();

    let mut out = Vec::new();
    let encoder = JpegEncoder::new_with_quality(Cursor::new(&mut out), quality);
    if let Err(e) = encoder.write_image(&rgb, width, height, ExtendedColorType::Rgb8) {
        tracing::warn!("JPEG encode error: {e}");
        return None;
    }

    Some(out)
}

// ── Keyframe detection (Annex B) ─────────────────────────────────────

pub fn is_keyframe(h264_data: &[u8]) -> bool {
    let mut i = 0;
    // `i + 3 < len` so a 3-byte start code followed by the NAL header at the
    // very end (`00 00 01 65`) is still seen.
    while i + 3 < h264_data.len() {
        if h264_data[i] == 0 && h264_data[i + 1] == 0 {
            let header_idx = if h264_data[i + 2] == 1 {
                i + 3
            } else if h264_data[i + 2] == 0 && h264_data.get(i + 3) == Some(&1) {
                i + 4
            } else {
                i += 1;
                continue;
            };
            if header_idx < h264_data.len() && (h264_data[header_idx] & 0x1f) == 5 {
                return true;
            }
            i = header_idx;
        } else {
            i += 1;
        }
    }
    false
}

// ── AudioCodecState ─────────────────────────────────────────────────

pub struct AudioCodecState {
    pub encoder: tokio::sync::Mutex<Option<AudioEncoder>>,
    pub decoders: tokio::sync::Mutex<HashMap<String, AudioDecoder>>,
}

impl AudioCodecState {
    pub fn new() -> Self {
        Self {
            encoder: tokio::sync::Mutex::new(None),
            decoders: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    pub async fn remove_peer_decoders(&self, peer_id: &str) {
        self.decoders.lock().await.remove(peer_id);
    }
}

// ── VideoCodecState ─────────────────────────────────────────────────

/// The outbound encoders for RGBA (non-WebCodecs) capture: High follows the
/// call-size profile, Low is the fixed simulcast thumbnail. Inbound fallback
/// decoders are owned by the per-peer workers in `media_pipeline`.
pub struct VideoCodecState {
    pub encoder: tokio::sync::Mutex<Option<VideoEncoder>>,
    pub low_encoder: tokio::sync::Mutex<Option<VideoEncoder>>,
}

impl VideoCodecState {
    pub fn new() -> Self {
        Self {
            encoder: tokio::sync::Mutex::new(None),
            low_encoder: tokio::sync::Mutex::new(None),
        }
    }

    /// Encodes one RGBA frame of `layer` (blocking). The Low encoder is
    /// created on first use, and only while the codecs are initialized.
    pub fn encode_blocking(&self, layer: VideoLayer, rgba: &[u8], width: u32, height: u32, keyframe: bool) -> Option<Vec<u8>> {
        let mut high = self.encoder.blocking_lock();
        if layer == VideoLayer::High {
            return high.as_mut()?.encode(rgba, width, height, keyframe);
        }
        high.as_ref()?;
        let mut low = self.low_encoder.blocking_lock();
        drop(high);
        if low.is_none() {
            let profile = LOW_LAYER_PROFILE;
            *low = VideoEncoder::new_with_config(width, height, profile.bitrate_bps, profile.fps as f32)
                .map_err(|e| tracing::warn!("Low-layer encoder init failed: {e}"))
                .ok();
        }
        low.as_mut()?.encode(rgba, width, height, keyframe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_audio_roundtrip() {
        let mut enc = AudioEncoder::new().expect("encoder init");
        let mut dec = AudioDecoder::new().expect("decoder init");
        let pcm: Vec<i16> = (0..960)
            .map(|i| {
                (f64::sin(2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48000.0) * 16000.0) as i16
            })
            .collect();
        let encoded = enc.encode(&pcm).expect("encode failed");
        assert!(!encoded.is_empty());
        let decoded = dec.decode(&encoded, false).expect("decode failed");
        assert_eq!(decoded.len(), 960);
    }

    #[test]
    fn test_audio_rejects_wrong_frame_size() {
        let mut enc = AudioEncoder::new().expect("encoder init");
        assert!(enc.encode(&vec![0i16; 128]).is_none());
    }

    #[test]
    fn test_video_encode() {
        let mut enc = VideoEncoder::new(320, 240).expect("encoder init");
        let mut rgba = vec![0u8; (320 * 240 * 4) as usize];
        for y in 0..240u32 {
            for x in 0..320u32 {
                let idx = ((y * 320 + x) * 4) as usize;
                rgba[idx] = (x * 255 / 320) as u8;
                rgba[idx + 2] = (y * 255 / 240) as u8;
                rgba[idx + 3] = 255;
            }
        }
        let encoded = enc.encode(&rgba, 320, 240, true).expect("encode failed");
        assert!(!encoded.is_empty());
        assert!(is_keyframe(&encoded));
    }

    #[test]
    fn test_video_decode_and_jpeg_encode() {
        let mut enc = VideoEncoder::new(320, 240).expect("encoder init");
        let mut dec = VideoDecoder::new().expect("decoder init");
        let mut rgba = vec![0u8; (320 * 240 * 4) as usize];
        for y in 0..240u32 {
            for x in 0..320u32 {
                let idx = ((y * 320 + x) * 4) as usize;
                rgba[idx] = (x * 255 / 320) as u8;
                rgba[idx + 1] = 24;
                rgba[idx + 2] = (y * 255 / 240) as u8;
                rgba[idx + 3] = 255;
            }
        }

        let encoded = enc.encode(&rgba, 320, 240, true).expect("encode failed");
        let (decoded_rgba, width, height) = dec.decode_rgba(&encoded).expect("decode failed");
        assert_eq!((width, height), (320, 240));
        assert_eq!(decoded_rgba.len(), rgba.len());

        let jpeg = encode_jpeg(&decoded_rgba, width, height, 80).expect("jpeg encode failed");
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(jpeg.len() > 256);
    }

    #[test]
    fn test_runtime_rate_change_keeps_encoding() {
        let mut enc = VideoEncoder::new_with_config(320, 240, 400_000, 12.0).expect("encoder init");
        let rgba = vec![128u8; (320 * 240 * 4) as usize];
        assert!(enc.encode(&rgba, 320, 240, true).is_some());
        enc.set_runtime_rate(120_000, 6.0);
        assert_eq!(enc.active_bitrate_bps, 120_000);
        assert_eq!(enc.active_fps, 6.0);
        // Clamped to the base profile.
        enc.set_runtime_rate(900_000, 30.0);
        assert_eq!(enc.active_bitrate_bps, 400_000);
        assert_eq!(enc.active_fps, 12.0);
        // Deltas still encode after retargeting (no rebuild, no forced IDR).
        let mut produced_delta = false;
        for _ in 0..4 {
            if let Some(frame) = enc.encode(&rgba, 320, 240, false) {
                produced_delta |= !is_keyframe(&frame);
            }
        }
        assert!(produced_delta);
    }

    #[test]
    fn test_is_keyframe() {
        // IDR NAL with start code 00 00 00 01 and NAL type 5
        let idr = vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88]; // 0x65 & 0x1f = 5
        assert!(is_keyframe(&idr));
        // Non-IDR NAL type 1
        let non_idr = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x88]; // 0x41 & 0x1f = 1
        assert!(!is_keyframe(&non_idr));
        // SPS NAL type 7 (not a keyframe itself)
        let sps = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x42];
        assert!(!is_keyframe(&sps));
        // 3-byte start code with the IDR header as the very last byte.
        assert!(is_keyframe(&[0x00, 0x00, 0x01, 0x65]));
        assert!(is_keyframe(&[0x00, 0x00, 0x00, 0x01, 0x65]));
        assert!(!is_keyframe(&[0x00, 0x00, 0x01]));
    }

    #[test]
    fn rebuilt_encoder_keeps_congestion_reduced_rate() {
        let mut enc = VideoEncoder::new_with_config(320, 240, 400_000, 12.0).unwrap();
        enc.set_runtime_rate(120_000, 6.0);
        // Resolution change, same base profile: stays congested.
        let rebuilt = VideoEncoder::rebuilt_from(&enc, 640, 360, 400_000, 12.0).unwrap();
        assert_eq!(rebuilt.active_bitrate_bps(), 120_000);
        assert_eq!(rebuilt.active_fps(), 6.0);
        assert_eq!(rebuilt.base_bitrate_bps(), 400_000);
        // A lower new base caps the carried-over rate.
        let lower = VideoEncoder::rebuilt_from(&enc, 320, 240, 100_000, 12.0).unwrap();
        assert_eq!(lower.active_bitrate_bps(), 100_000);
        // An uncongested encoder rebuilds at its new base.
        let healthy = VideoEncoder::new_with_config(320, 240, 400_000, 12.0).unwrap();
        let fresh = VideoEncoder::rebuilt_from(&healthy, 320, 240, 250_000, 10.0).unwrap();
        assert_eq!(fresh.active_bitrate_bps(), 250_000);
        assert_eq!(fresh.active_fps(), 10.0);
        // The deferred rate lands on the real encoder once it has a frame.
        let mut rebuilt = rebuilt;
        let rgba = vec![128u8; 640 * 360 * 4];
        assert!(rebuilt.encode(&rgba, 640, 360, true).is_some());
        assert_eq!(rebuilt.pending_rate, None);
        assert_eq!(rebuilt.active_bitrate_bps, 120_000);
        assert_eq!(rebuilt.active_fps, 6.0);
    }

    #[test]
    fn opus_encoder_has_dtx_and_detects_silence_frames() {
        let mut enc = AudioEncoder::new().unwrap();
        let silence = vec![0i16; OPUS_FRAME_SIZE];
        // After a few frames of digital silence DTX kicks in.
        let mut saw_dtx = false;
        for _ in 0..30 {
            if let Some(frame) = enc.encode(&silence) {
                saw_dtx |= is_dtx_frame(&frame);
            }
        }
        assert!(saw_dtx);
    }
}
