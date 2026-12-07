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
//! reconfigured every tick. The shared encoder follows the worst peer.

use std::collections::HashMap;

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

    /// Feed one tick of per-peer signals; returns the level for the shared
    /// encoder (0 = full quality … `MAX_LEVEL` = most constrained).
    pub fn tick(&mut self, signals: &[(String, PeerSignal)]) -> u8 {
        self.peers
            .retain(|peer_id, _| signals.iter().any(|(id, _)| id == peer_id));

        let mut worst = 0;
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
            worst = worst.max(state.level);
        }
        worst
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
        ctrl.tick(&[("a".to_string(), signal)])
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
    fn worst_peer_wins_and_departed_peers_are_forgotten() {
        let mut ctrl = SendQualityController::new();
        let bad = PeerSignal {
            lost_packets: 100,
            ..Default::default()
        };
        ctrl.tick(&[("a".into(), healthy(40)), ("b".into(), healthy(40))]);
        let level = ctrl.tick(&[("a".into(), healthy(40)), ("b".into(), bad)]);
        assert_eq!(level, 1);
        assert_eq!(ctrl.tick(&[("a".into(), healthy(40))]), 0);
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
