//! Outbound video quality control.
//!
//! One controller owns the "how hard can we push video" decision. It runs on
//! the 1 s stats tick and looks, per peer, only at signals that mean the path
//! is actually congested:
//! - video frames the writer had to skip or abandon (see `video_transport`),
//! - packet loss during the tick,
//! - queueing delay: RTT above that peer's *baseline* RTT. Absolute RTT is not
//!   a congestion signal — a relayed call across regions sits at 150 ms+ and
//!   is perfectly healthy.
//!
//! The baseline follows any lower RTT immediately but rises only slowly, so
//! sustained bufferbloat can't quietly become the new "normal" after a few
//! seconds (which made the level oscillate: step down, adopt the bloated RTT
//! as baseline, recover, bloat again). A change of the selected network path
//! (direct ↔ relay) legitimately moves the RTT floor, so it resets the
//! baseline instead of reading the step as congestion.
//!
//! It steps down quickly and recovers slowly (hysteresis) so the encoder isn't
//! reconfigured every tick.
//!
//! Levels are per peer: a congested peer is capped to the Low simulcast layer
//! (or no video) on its own (`effective_layer`), and the High encoder only
//! follows peers still receiving High (`encoder_level`), so one bad path never
//! degrades everyone else.

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const MAX_LEVEL: u8 = 3;

/// Consecutive good ticks before stepping one level back up.
const RECOVER_AFTER_GOOD_TICKS: u32 = 8;
/// Minimum ticks between two step-downs, so one burst isn't counted twice.
const STEP_DOWN_COOLDOWN_TICKS: u32 = 2;
const QUEUE_DELAY_BAD_MS: u64 = 200;
const LOST_PACKETS_BAD_PER_TICK: u64 = 25;
const DROPPED_FRAMES_BAD_PER_TICK: u32 = 2;
/// Per-tick upward drift of the RTT baseline (≈ +10 % per 30 s): slow enough
/// that bufferbloat keeps reading as congestion, fast enough that a genuinely
/// slower route is adopted within minutes even without a path-change signal.
const BASELINE_RISE_PER_TICK: f64 = 1.003;
/// A step in RTT that then holds flat (within this fraction) for
/// `FLAT_STEP_TICKS`, with no loss and no dropped frames, is a route change
/// the path signal didn't report, not queueing.
const FLAT_STEP_TOLERANCE: f64 = 0.10;
const FLAT_STEP_TICKS: usize = 3;

#[derive(Debug, Clone, Default)]
pub struct PeerSignal {
    pub rtt_ms: u64,
    pub lost_packets: u64,
    pub dropped_video_frames: u32,
    /// Identity of the selected network path; a change resets the baseline.
    pub path_key: Option<String>,
}

#[derive(Debug, Default)]
struct PeerState {
    level: u8,
    good_ticks: u32,
    ticks_since_step_down: u32,
    baseline_rtt_ms: Option<f64>,
    path_key: Option<String>,
    /// Recent (rtt, clean) samples while delay was elevated, for the
    /// flat-step heuristic.
    elevated: Vec<u64>,
}

impl PeerState {
    /// Returns this tick's queueing delay and updates the baseline.
    fn observe_rtt(&mut self, signal: &PeerSignal) -> u64 {
        if signal.path_key.is_some() && signal.path_key != self.path_key {
            let had_path = self.path_key.is_some();
            self.path_key = signal.path_key.clone();
            if had_path {
                // New route: its RTT floor is unknown, start over.
                self.baseline_rtt_ms = None;
                self.elevated.clear();
            }
        }
        if signal.rtt_ms == 0 {
            return 0;
        }
        let rtt = signal.rtt_ms as f64;
        let Some(baseline) = self.baseline_rtt_ms else {
            self.baseline_rtt_ms = Some(rtt);
            return 0;
        };
        let delay = (rtt - baseline).max(0.0) as u64;
        let clean = signal.lost_packets < LOST_PACKETS_BAD_PER_TICK
            && signal.dropped_video_frames < DROPPED_FRAMES_BAD_PER_TICK;

        if delay >= QUEUE_DELAY_BAD_MS && clean {
            self.elevated.push(signal.rtt_ms);
            if self.elevated.len() > FLAT_STEP_TICKS {
                self.elevated.remove(0);
            }
            if self.elevated.len() == FLAT_STEP_TICKS {
                let min = *self.elevated.iter().min().unwrap_or(&signal.rtt_ms) as f64;
                let max = *self.elevated.iter().max().unwrap_or(&signal.rtt_ms) as f64;
                if max <= min * (1.0 + FLAT_STEP_TOLERANCE) {
                    // A flat plateau: rebaseline to it.
                    self.baseline_rtt_ms = Some(min);
                    self.elevated.clear();
                    return 0;
                }
            }
        } else {
            self.elevated.clear();
        }

        self.baseline_rtt_ms = Some(if rtt < baseline {
            rtt
        } else {
            (baseline * BASELINE_RISE_PER_TICK).min(rtt)
        });
        delay
    }
}

#[derive(Debug, Default)]
pub struct SendQualityController {
    peers: HashMap<String, PeerState>,
}

impl SendQualityController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one tick of per-peer signals; returns each peer's congestion
    /// level (0 = full quality … `MAX_LEVEL` = most constrained).
    pub fn tick(&mut self, signals: &[(String, PeerSignal)]) -> HashMap<String, u8> {
        self.peers
            .retain(|peer_id, _| signals.iter().any(|(id, _)| id == peer_id));

        let mut levels = HashMap::with_capacity(signals.len());
        for (peer_id, signal) in signals {
            let state = self.peers.entry(peer_id.clone()).or_default();
            state.ticks_since_step_down = state.ticks_since_step_down.saturating_add(1);

            let queue_delay_ms = state.observe_rtt(signal);

            let congested = signal.dropped_video_frames >= DROPPED_FRAMES_BAD_PER_TICK
                || signal.lost_packets >= LOST_PACKETS_BAD_PER_TICK
                || queue_delay_ms >= QUEUE_DELAY_BAD_MS;

            if congested {
                state.good_ticks = 0;
                if state.level < MAX_LEVEL
                    && state.ticks_since_step_down >= STEP_DOWN_COOLDOWN_TICKS
                {
                    state.level += 1;
                    state.ticks_since_step_down = 0;
                }
            } else {
                state.good_ticks += 1;
                if state.good_ticks >= RECOVER_AFTER_GOOD_TICKS && state.level > 0 {
                    state.level -= 1;
                    state.good_ticks = 0;
                }
            }
            levels.insert(peer_id.clone(), state.level);
        }
        levels
    }
}

/// Simulcast layer of an outbound video frame. The discriminants match
/// `VideoLayerRequest::to_u8` (2 = no video).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoLayer {
    High = 0,
    Low = 1,
}

pub fn layer_code(layer: Option<VideoLayer>) -> u8 {
    layer.map_or(2, |layer| layer as u8)
}

pub fn layer_from_code(code: u8) -> Option<VideoLayer> {
    match code {
        0 => Some(VideoLayer::High),
        1 => Some(VideoLayer::Low),
        _ => None,
    }
}

/// The layer a peer actually gets: what it asked for (`requested`, a
/// `VideoLayerRequest` code), capped by its own congestion level. Level 1
/// keeps High (letting 1:1 calls step bitrate down gently to 60%); level 2
/// drops the peer to Low; level 3 (`MAX_LEVEL`) pauses video until recovery.
pub fn effective_layer(requested: u8, congestion: u8) -> Option<VideoLayer> {
    match layer_from_code(requested) {
        _ if congestion >= MAX_LEVEL => None,
        Some(VideoLayer::High) if congestion <= 1 => Some(VideoLayer::High),
        Some(_) => Some(VideoLayer::Low),
        None => None,
    }
}

/// Level for the High encoder: the minimum across peers receiving High (so a
/// single level-1 peer in a group doesn't drag healthy High peers down, while
/// a 1:1 call gently steps down at level 1). If nobody receives High, follows
/// the worst peer on Low, else 0.
pub fn encoder_level(peers: &[(Option<VideoLayer>, u8)]) -> u8 {
    if let Some(level) = peers
        .iter()
        .filter(|(l, _)| *l == Some(VideoLayer::High))
        .map(|(_, level)| *level)
        .min()
    {
        return level;
    }
    peers
        .iter()
        .filter(|(l, _)| *l == Some(VideoLayer::Low))
        .map(|(_, level)| *level)
        .max()
        .unwrap_or(0)
}

/// Fixed thumbnail profile of the Low layer.
pub const LOW_LAYER_PROFILE: VideoProfile = VideoProfile {
    bitrate_bps: 120_000,
    fps: 10,
    max_width: 320,
    max_height: 180,
};

/// At most one requested IDR per layer per this window, however many peers
/// lose frames.
pub const GLOBAL_KEYFRAME_COOLDOWN: Duration = Duration::from_millis(1500);

/// What the local encoders should produce (`MSG_LAYER_DEMAND`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LayerDemand {
    pub need_high: bool,
    pub need_low: bool,
    pub high_keyframe: bool,
    pub low_keyframe: bool,
}

impl LayerDemand {
    /// bit0 need_high, bit1 need_low, bit2 high_keyframe, bit3 low_keyframe.
    pub fn flags(self) -> u8 {
        u8::from(self.need_high)
            | u8::from(self.need_low) << 1
            | u8::from(self.high_keyframe) << 2
            | u8::from(self.low_keyframe) << 3
    }
}

/// Coalesces per-peer keyframe needs into per-layer IDR requests, rate
/// limited by `GLOBAL_KEYFRAME_COOLDOWN` (natural keyframes count too).
#[derive(Debug, Default)]
pub struct KeyframeGate {
    pending: [bool; 2],
    last_idr: [Option<Instant>; 2],
    reported: Option<[bool; 2]>,
}

impl KeyframeGate {
    pub fn request(&mut self, layer: VideoLayer) {
        self.pending[layer as usize] = true;
    }

    /// A keyframe of `layer` went out: it satisfies every pending request.
    pub fn keyframe_sent(&mut self, layer: VideoLayer, now: Instant) {
        self.pending[layer as usize] = false;
        self.last_idr[layer as usize] = Some(now);
    }

    /// `need[layer]`: some reachable peer receives that layer. Returns a
    /// demand to report when the needed layers changed, an IDR is due, or
    /// `force_report` (a client attached).
    pub fn poll(&mut self, need: [bool; 2], force_report: bool, now: Instant) -> Option<LayerDemand> {
        let mut keyframe = [false; 2];
        for layer in 0..2 {
            if !need[layer] {
                self.pending[layer] = false;
            } else if self.pending[layer]
                && self.last_idr[layer]
                    .is_none_or(|at| now.duration_since(at) >= GLOBAL_KEYFRAME_COOLDOWN)
            {
                self.pending[layer] = false;
                self.last_idr[layer] = Some(now);
                keyframe[layer] = true;
            }
        }
        let changed = self.reported != Some(need);
        if !(changed || force_report || keyframe.contains(&true)) {
            return None;
        }
        self.reported = Some(need);
        Some(LayerDemand {
            need_high: need[0],
            need_low: need[1],
            high_keyframe: keyframe[0],
            low_keyframe: keyframe[1],
        })
    }
}

/// Base encoding profile chosen for the current call size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoProfile {
    pub bitrate_bps: u32,
    pub fps: u32,
    pub max_width: u32,
    pub max_height: u32,
}

/// What a level means for the encoder and capture. Mirrored by
/// `sendLevelCapture` in the frontend's useMediaTransport.
pub fn apply_level(base: VideoProfile, level: u8) -> VideoProfile {
    let (bitrate_pct, fps_cap, small) = match level.min(MAX_LEVEL) {
        0 => (100, u32::MAX, false),
        1 => (60, 8, false),
        2 => (35, 6, true),
        _ => (20, 5, true),
    };
    let (max_width, max_height) = if small {
        (base.max_width.min(320), base.max_height.min(180))
    } else {
        (base.max_width, base.max_height)
    };
    VideoProfile {
        bitrate_bps: (base.bitrate_bps / 100 * bitrate_pct).max(80_000).min(base.bitrate_bps),
        fps: base.fps.min(fps_cap),
        max_width,
        max_height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(ctrl: &mut SendQualityController, signal: PeerSignal) -> u8 {
        ctrl.tick(&[("a".to_string(), signal)])["a"]
    }

    fn on_path(rtt_ms: u64, path: &str) -> PeerSignal {
        PeerSignal {
            rtt_ms,
            path_key: Some(path.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn path_switch_rebaselines_instead_of_collapsing_bitrate() {
        let mut ctrl = SendQualityController::new();
        for _ in 0..10 {
            assert_eq!(tick(&mut ctrl, on_path(20, "direct")), 0);
        }
        // Direct -> relay: RTT floor jumps by 230 ms. Not congestion.
        for _ in 0..40 {
            assert_eq!(tick(&mut ctrl, on_path(250, "relay")), 0);
        }
    }

    #[test]
    fn unreported_route_change_settles_after_a_flat_plateau() {
        let mut ctrl = SendQualityController::new();
        for _ in 0..5 {
            tick(&mut ctrl, healthy(20));
        }
        // At most one step down while the plateau is confirmed, then recovery.
        let mut max_level = 0;
        for _ in 0..30 {
            max_level = max_level.max(tick(&mut ctrl, healthy(260)));
        }
        assert!(max_level <= 1, "level {max_level}");
        assert_eq!(tick(&mut ctrl, healthy(260)), 0);
    }

    #[test]
    fn sustained_bufferbloat_does_not_oscillate_after_thirty_seconds() {
        let mut ctrl = SendQualityController::new();
        for _ in 0..5 {
            tick(&mut ctrl, healthy(40));
        }
        // Bloat: RTT keeps wandering high (never flat) with dropped frames.
        let mut levels = Vec::new();
        for n in 0..90u64 {
            let rtt = 300 + (n % 4) * 60;
            levels.push(tick(
                &mut ctrl,
                PeerSignal {
                    rtt_ms: rtt,
                    dropped_video_frames: 1,
                    ..Default::default()
                },
            ));
        }
        // Once it reaches the floor it stays there: no recovery/re-collapse
        // cycle when an old min-RTT window would have expired.
        let settled = &levels[20..];
        assert!(settled.iter().all(|l| *l == MAX_LEVEL), "{levels:?}");
    }

    fn healthy(rtt_ms: u64) -> PeerSignal {
        PeerSignal {
            rtt_ms,
            ..Default::default()
        }
    }

    #[test]
    fn high_but_stable_rtt_is_not_congestion() {
        let mut ctrl = SendQualityController::new();
        for _ in 0..20 {
            assert_eq!(tick(&mut ctrl, healthy(260)), 0);
        }
    }

    #[test]
    fn rising_rtt_is_congestion() {
        let mut ctrl = SendQualityController::new();
        tick(&mut ctrl, healthy(80));
        tick(&mut ctrl, healthy(80));
        assert_eq!(tick(&mut ctrl, healthy(400)), 1);
    }

    #[test]
    fn steps_down_with_cooldown_and_recovers_slowly() {
        let mut ctrl = SendQualityController::new();
        let bad = PeerSignal {
            rtt_ms: 50,
            dropped_video_frames: 5,
            ..Default::default()
        };
        tick(&mut ctrl, healthy(50));
        assert_eq!(tick(&mut ctrl, bad.clone()), 1);
        // Cooldown: an immediately following bad tick doesn't step again.
        assert_eq!(tick(&mut ctrl, bad.clone()), 1);
        assert_eq!(tick(&mut ctrl, bad), 2);
        for _ in 0..RECOVER_AFTER_GOOD_TICKS - 1 {
            assert_eq!(tick(&mut ctrl, healthy(50)), 2);
        }
        assert_eq!(tick(&mut ctrl, healthy(50)), 1);
    }

    #[test]
    fn levels_are_per_peer_and_departed_peers_are_forgotten() {
        let mut ctrl = SendQualityController::new();
        let bad = PeerSignal {
            lost_packets: 100,
            ..Default::default()
        };
        ctrl.tick(&[("a".into(), healthy(40)), ("b".into(), healthy(40))]);
        let levels = ctrl.tick(&[("a".into(), healthy(40)), ("b".into(), bad)]);
        assert_eq!((levels["a"], levels["b"]), (0, 1));
        let levels = ctrl.tick(&[("a".into(), healthy(40))]);
        assert_eq!(levels.len(), 1);
        assert_eq!(levels["a"], 0);
    }

    #[test]
    fn a_congested_peer_is_capped_alone_and_never_drags_the_high_encoder() {
        const HIGH: u8 = 0;
        const LOW: u8 = 1;
        const NONE: u8 = 2;
        assert_eq!(effective_layer(HIGH, 0), Some(VideoLayer::High));
        assert_eq!(effective_layer(HIGH, 1), Some(VideoLayer::High));
        assert_eq!(effective_layer(HIGH, 2), Some(VideoLayer::Low));
        assert_eq!(effective_layer(HIGH, MAX_LEVEL), None);
        assert_eq!(effective_layer(LOW, 0), Some(VideoLayer::Low));
        assert_eq!(effective_layer(LOW, MAX_LEVEL), None);
        assert_eq!(effective_layer(NONE, 0), None);

        // 1:1 mild congestion steps High down gently to level 1.
        assert_eq!(encoder_level(&[(Some(VideoLayer::High), 1)]), 1);

        // Fiber peer healthy, cellular peer congested: at level 1 Fiber still
        // keeps level 0; at level 2 cellular steps down to Low alone.
        let mut ctrl = SendQualityController::new();
        let lossy = PeerSignal {
            lost_packets: 100,
            ..Default::default()
        };
        ctrl.tick(&[("fiber".into(), healthy(30)), ("cell".into(), healthy(90))]);
        let levels = ctrl.tick(&[("fiber".into(), healthy(30)), ("cell".into(), lossy.clone())]);
        assert_eq!(
            encoder_level(&[
                (effective_layer(HIGH, levels["fiber"]), levels["fiber"]),
                (effective_layer(HIGH, levels["cell"]), levels["cell"]),
            ]),
            0
        );
        ctrl.tick(&[("fiber".into(), healthy(30)), ("cell".into(), lossy.clone())]);
        let levels = ctrl.tick(&[("fiber".into(), healthy(30)), ("cell".into(), lossy)]);
        let layers: Vec<_> = ["fiber", "cell"]
            .iter()
            .map(|id| (effective_layer(HIGH, levels[*id]), levels[*id]))
            .collect();
        assert_eq!(layers[0].0, Some(VideoLayer::High));
        assert_eq!(layers[1].0, Some(VideoLayer::Low));
        assert_eq!(encoder_level(&layers), 0);
        // Nobody on High: the encoder follows the Low peers.
        assert_eq!(encoder_level(&[(Some(VideoLayer::Low), 2), (None, 3)]), 2);
        assert_eq!(encoder_level(&[(None, 3)]), 0);
    }

    #[test]
    fn keyframe_requests_from_many_peers_coalesce_under_the_global_cooldown() {
        let mut gate = KeyframeGate::default();
        let start = Instant::now();
        let both = [true, true];
        // First poll reports the needed layers.
        let first = gate.poll(both, false, start).unwrap();
        assert_eq!(first.flags(), 0b0011);
        assert_eq!(gate.poll(both, false, start), None, "nothing changed");

        // Five peers lose frames at once: one High IDR.
        for _ in 0..5 {
            gate.request(VideoLayer::High);
        }
        let demand = gate.poll(both, false, start).unwrap();
        assert!(demand.high_keyframe && !demand.low_keyframe);
        assert_eq!(demand.flags(), 0b0111);

        // More losses inside the cooldown are held, not sent...
        let soon = start + Duration::from_millis(500);
        gate.request(VideoLayer::High);
        gate.request(VideoLayer::Low);
        let demand = gate.poll(both, false, soon).unwrap();
        assert!(!demand.high_keyframe, "High is cooling down");
        assert!(demand.low_keyframe, "the cooldown is per layer");
        assert_eq!(gate.poll(both, false, soon + Duration::from_millis(500)), None);
        // ...and sent once it expires.
        let later = start + GLOBAL_KEYFRAME_COOLDOWN;
        assert!(gate.poll(both, false, later).unwrap().high_keyframe);
        assert_eq!(gate.poll(both, false, later), None);

        // A natural keyframe satisfies a pending request and restarts the window.
        let t = later + GLOBAL_KEYFRAME_COOLDOWN;
        gate.request(VideoLayer::High);
        gate.keyframe_sent(VideoLayer::High, t);
        assert_eq!(gate.poll(both, false, t + GLOBAL_KEYFRAME_COOLDOWN), None);

        // Requests for a layer nobody receives are dropped; changes and
        // client attaches are always reported.
        gate.request(VideoLayer::Low);
        let demand = gate.poll([true, false], false, t + GLOBAL_KEYFRAME_COOLDOWN).unwrap();
        assert_eq!(demand.flags(), 0b0001);
        let demand = gate.poll([true, true], false, t + GLOBAL_KEYFRAME_COOLDOWN).unwrap();
        assert_eq!(demand.flags(), 0b0011, "the dropped Low request is gone");
        assert!(gate.poll([true, true], true, t + GLOBAL_KEYFRAME_COOLDOWN).is_some());
    }

    #[test]
    fn levels_scale_the_base_profile() {
        let base = VideoProfile {
            bitrate_bps: 400_000,
            fps: 12,
            max_width: 640,
            max_height: 360,
        };
        assert_eq!(apply_level(base, 0), base);
        let l1 = apply_level(base, 1);
        assert_eq!((l1.bitrate_bps, l1.fps, l1.max_width), (240_000, 8, 640));
        let l3 = apply_level(base, 3);
        assert_eq!((l3.bitrate_bps, l3.fps, l3.max_width, l3.max_height), (80_000, 5, 320, 180));
    }
}
