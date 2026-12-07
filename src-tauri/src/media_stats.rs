//! Process-wide media counters, logged every few seconds while a call has
//! peers. Read together on both ends of a call they show where media stops:
//! webview → Rust (`ws_in`), Rust → network (`tx`), network → Rust (`rx`).

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub struct MediaStats {
    pub ws_in_audio: AtomicU64,
    pub ws_in_video: AtomicU64,
    pub audio_tx: AtomicU64,
    pub audio_tx_err: AtomicU64,
    pub audio_skipped_no_peers: AtomicU64,
    pub video_tx: AtomicU64,
    pub video_tx_no_target: AtomicU64,
    pub audio_rx: AtomicU64,
    pub video_rx: AtomicU64,
}

pub static STATS: MediaStats = MediaStats {
    ws_in_audio: AtomicU64::new(0),
    ws_in_video: AtomicU64::new(0),
    audio_tx: AtomicU64::new(0),
    audio_tx_err: AtomicU64::new(0),
    audio_skipped_no_peers: AtomicU64::new(0),
    video_tx: AtomicU64::new(0),
    video_tx_no_target: AtomicU64::new(0),
    audio_rx: AtomicU64::new(0),
    video_rx: AtomicU64::new(0),
};

pub fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

/// One log line with the counts since the previous call (then resets them).
pub fn take_summary() -> String {
    let t = |c: &AtomicU64| c.swap(0, Ordering::Relaxed);
    let s = &STATS;
    format!(
        "ws_in audio={} video={} | tx audio={} (err={} no_peers={}) video={} (no_target={}) | rx audio={} video={}",
        t(&s.ws_in_audio),
        t(&s.ws_in_video),
        t(&s.audio_tx),
        t(&s.audio_tx_err),
        t(&s.audio_skipped_no_peers),
        t(&s.video_tx),
        t(&s.video_tx_no_target),
        t(&s.audio_rx),
        t(&s.video_rx),
    )
}
