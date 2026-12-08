//! Mixes decoded peer audio into one 20 ms stream for the webview
//! (`MSG_AUDIO_MIXED_OUT`), with a per-peer level for speaking indicators.

use std::collections::{HashMap, VecDeque};

/// 20 ms at 48 kHz mono.
pub const MIX_FRAME_SAMPLES: usize = 960;
/// Per-peer jitter buffer cap (100 ms); a burst beyond it drops the oldest.
const MAX_QUEUED_FRAMES: usize = 5;
/// Frames a peer must have queued before it (re)starts playing, so a little
/// arrival jitter doesn't turn into a gap every tick.
const PRIME_FRAMES: usize = 2;
/// Mixed samples pass through unchanged up to this magnitude.
const SOFT_CLIP_KNEE: i32 = 28_000;

#[derive(Debug, Clone, PartialEq)]
pub struct MixedAudioFrame {
    pub mix_ts_us: u64,
    /// `(peer_id, rms, peer_ts_us)` of every peer in this frame.
    pub peers: Vec<(String, u8, u64)>,
    pub pcm: Vec<i16>,
}

#[derive(Default)]
struct PeerQueue {
    frames: VecDeque<(u64, Vec<i16>)>,
    primed: bool,
}

#[derive(Default)]
pub struct AudioMixer {
    peers: HashMap<String, PeerQueue>,
}

impl AudioMixer {
    pub fn push(&mut self, peer_id: &str, ts_us: u64, mut pcm: Vec<i16>) {
        pcm.resize(MIX_FRAME_SAMPLES, 0);
        let queue = self.peers.entry(peer_id.to_string()).or_default();
        queue.frames.push_back((ts_us, pcm));
        if queue.frames.len() > MAX_QUEUED_FRAMES {
            queue.frames.pop_front();
        }
    }

    pub fn remove_peer(&mut self, peer_id: &str) {
        self.peers.remove(peer_id);
    }

    /// One 20 ms tick: up to one frame from every peer with audio ready,
    /// summed and soft-clipped. `None` while nobody is talking.
    pub fn tick(&mut self, mix_ts_us: u64) -> Option<MixedAudioFrame> {
        let mut sum = [0i32; MIX_FRAME_SAMPLES];
        let mut peers = Vec::new();
        for (peer_id, queue) in &mut self.peers {
            queue.primed |= queue.frames.len() >= PRIME_FRAMES;
            if !queue.primed {
                continue;
            }
            let Some((ts_us, pcm)) = queue.frames.pop_front() else {
                // Underrun (or the peer went quiet): re-prime before resuming.
                queue.primed = false;
                continue;
            };
            for (acc, sample) in sum.iter_mut().zip(&pcm) {
                *acc += i32::from(*sample);
            }
            peers.push((peer_id.clone(), rms_level(&pcm), ts_us));
        }
        self.peers.retain(|_, q| q.primed || !q.frames.is_empty());
        if peers.is_empty() {
            return None;
        }
        Some(MixedAudioFrame {
            mix_ts_us,
            peers,
            pcm: sum.iter().map(|&s| soft_clip(s)).collect(),
        })
    }
}

/// `round(min(1, 4 · rms / 32768) · 255)`: speech (rms 0.015–0.3 of full
/// scale) lands at ~15–255; full-scale-quarter and louder saturate.
pub fn rms_level(pcm: &[i16]) -> u8 {
    if pcm.is_empty() {
        return 0;
    }
    let energy: f64 = pcm.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    let rms = (energy / pcm.len() as f64).sqrt() / 32768.0;
    ((rms * 4.0).min(1.0) * 255.0).round() as u8
}

/// Identity up to ±`SOFT_CLIP_KNEE`, then a knee with slope 1 at the joint
/// that approaches but never reaches full scale, so loud overlapping
/// speakers compress instead of wrapping or hard-clipping.
fn soft_clip(sample: i32) -> i16 {
    const HEADROOM: i64 = i16::MAX as i64 - SOFT_CLIP_KNEE as i64;
    let magnitude = i64::from(sample).abs();
    if magnitude <= i64::from(SOFT_CLIP_KNEE) {
        return sample as i16;
    }
    let excess = magnitude - i64::from(SOFT_CLIP_KNEE);
    let out = i64::from(SOFT_CLIP_KNEE) + HEADROOM * excess / (excess + HEADROOM);
    (out * i64::from(sample.signum())) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(value: i16) -> Vec<i16> {
        vec![value; MIX_FRAME_SAMPLES]
    }

    /// Pushes `frames` copies for `peer` (enough to prime it).
    fn feed(mixer: &mut AudioMixer, peer: &str, value: i16, frames: usize) {
        for n in 0..frames {
            mixer.push(peer, n as u64 * 20_000, frame(value));
        }
    }

    #[test]
    fn silence_sends_nothing() {
        let mut mixer = AudioMixer::default();
        assert_eq!(mixer.tick(0), None);
        // One frame isn't enough to start a peer (jitter priming)...
        mixer.push("a", 0, frame(100));
        assert_eq!(mixer.tick(20_000), None);
        // ...two are.
        mixer.push("a", 20_000, frame(100));
        assert!(mixer.tick(40_000).is_some());
        assert!(mixer.tick(60_000).is_some());
        assert_eq!(mixer.tick(80_000), None, "drained: nothing to send");
        assert!(mixer.peers.is_empty(), "idle peers are forgotten");
    }

    #[test]
    fn active_peers_are_summed_with_their_levels_and_timestamps() {
        let mut mixer = AudioMixer::default();
        feed(&mut mixer, "a", 1000, 2);
        feed(&mut mixer, "b", -300, 2);
        let mut mixed = mixer.tick(40_000).unwrap();
        assert_eq!(mixed.mix_ts_us, 40_000);
        assert!(mixed.pcm.iter().all(|&s| s == 700));
        assert_eq!(mixed.pcm.len(), MIX_FRAME_SAMPLES);
        mixed.peers.sort();
        assert_eq!(
            mixed.peers,
            vec![("a".to_string(), rms_level(&frame(1000)), 0), ("b".to_string(), rms_level(&frame(-300)), 0)]
        );
    }

    #[test]
    fn loud_overlapping_speakers_never_wrap_or_hard_clip() {
        let mut mixer = AudioMixer::default();
        for peer in ["a", "b", "c", "d"] {
            feed(&mut mixer, peer, i16::MAX, 2);
        }
        let mixed = mixer.tick(0).unwrap();
        assert!(mixed.pcm.iter().all(|&s| s > SOFT_CLIP_KNEE as i16 && s < i16::MAX));

        assert_eq!(soft_clip(20_000), 20_000);
        assert_eq!(soft_clip(-SOFT_CLIP_KNEE), -SOFT_CLIP_KNEE as i16);
        // Continuous at the knee, monotonic, symmetric, bounded.
        assert!((i32::from(soft_clip(SOFT_CLIP_KNEE + 100)) - (SOFT_CLIP_KNEE + 100)).abs() <= 3);
        let mut last = soft_clip(SOFT_CLIP_KNEE);
        for s in (SOFT_CLIP_KNEE..=4 * 32_768).step_by(97) {
            let out = soft_clip(s);
            assert!(out >= last && out < i16::MAX);
            assert_eq!(soft_clip(-s), -out);
            last = out;
        }
        assert!(soft_clip(i32::MIN) > i16::MIN);
        assert!(soft_clip(i32::MAX) < i16::MAX);
    }

    #[test]
    fn jitter_buffer_is_bounded_and_drops_the_oldest() {
        let mut mixer = AudioMixer::default();
        for n in 0..8u64 {
            mixer.push("a", n, frame(n as i16));
        }
        let first = mixer.tick(0).unwrap();
        assert_eq!(first.peers[0].2, 3, "frames 0–2 were dropped");
        assert_eq!(first.pcm[0], 3);
    }

    #[test]
    fn rms_quantization() {
        assert_eq!(rms_level(&frame(0)), 0);
        assert_eq!(rms_level(&[]), 0);
        // rms 0.1 of full scale → 0.4 · 255.
        assert_eq!(rms_level(&frame(3277)), 102);
        assert_eq!(rms_level(&frame(-3277)), 102);
        assert_eq!(rms_level(&frame(8192)), 255, "a quarter of full scale saturates");
        assert_eq!(rms_level(&frame(i16::MIN)), 255);
    }
}
