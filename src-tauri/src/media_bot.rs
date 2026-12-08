#![cfg(test)]

//! Headless call peer for end-to-end media debugging against a real app.
//!
//! Hosts a call, writes its ticket to `/tmp/nafaq-bot-ticket.txt`, waits for
//! someone to join, then sends a 440 Hz test tone (Opus) and a moving colour
//! pattern (H.264) while counting the media it receives back.
//!
//! ```sh
//! cargo test media_bot -- --ignored --nocapture
//! # in another terminal (any build joins automatically):
//! NAFAQ_DEV_AUTOJOIN="$(cat /tmp/nafaq-bot-ticket.txt)" bun run tauri:dev
//! ```
//! `NAFAQ_BOT_SECONDS` (default 90) sets how long media flows after the join.

use std::time::{Duration, Instant};

use crate::call_auth::CallTicket;
use crate::codec::{AudioEncoder, VideoEncoder, OPUS_FRAME_SIZE};
use crate::messages::Event;
use crate::node;
use crate::quality::VideoLayer;
use crate::test_support::{wait_for_event, TestNode};

const TICKET_FILE: &str = "/tmp/nafaq-bot-ticket.txt";
const WIDTH: u32 = 320;
const HEIGHT: u32 = 240;
const VIDEO_FRAME_MS: u64 = 66;
const KEYFRAME_EVERY: u64 = 45;

fn tone_frame(phase: &mut f32) -> Vec<i16> {
    let step = 2.0 * std::f32::consts::PI * 440.0 / 48_000.0;
    (0..OPUS_FRAME_SIZE)
        .map(|_| {
            *phase = (*phase + step) % (2.0 * std::f32::consts::PI);
            (phase.sin() * 0.2 * i16::MAX as f32) as i16
        })
        .collect()
}

fn pattern_frame(n: u64) -> Vec<u8> {
    let mut rgba = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
    let bar = (n * 4 % WIDTH as u64) as u32;
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let i = ((y * WIDTH + x) * 4) as usize;
            let on_bar = x.abs_diff(bar) < 12;
            rgba[i] = if on_bar { 255 } else { (x * 255 / WIDTH) as u8 };
            rgba[i + 1] = if on_bar { 255 } else { (y * 255 / HEIGHT) as u8 };
            rgba[i + 2] = if on_bar { 255 } else { 160 };
            rgba[i + 3] = 255;
        }
    }
    rgba
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "interactive: needs a real app joining the printed ticket"]
async fn media_bot() {
    let seconds: u64 = std::env::var("NAFAQ_BOT_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(90);
    let bot = TestNode::new().await.expect("create bot node");
    let (room_secret, _) = bot.mgr.begin_call_session();
    let endpoint_ticket = node::generate_ticket_when_online(&bot.endpoint)
        .await
        .expect("bot ticket");
    *bot.latest_ticket.lock().await = Some(endpoint_ticket.clone());
    let ticket = CallTicket::new(endpoint_ticket, room_secret).encode();
    std::fs::write(TICKET_FILE, &ticket).expect("write ticket file");
    println!("[bot] node {} ticket written to {TICKET_FILE}", bot.node_id_str());

    let mut events = bot.event_tx.subscribe();
    let waiting = Instant::now();
    let joined = wait_for_event(&mut events, Duration::from_secs(600), |e| {
        matches!(e, Event::PeerConnected { .. })
    })
    .await
    .expect("nobody joined within 10 minutes");
    println!("[bot] {joined:?} after {:.1}s", waiting.elapsed().as_secs_f32());

    let mut audio_rx = bot.audio_tx.subscribe();
    let mut video_rx = bot.video_tx.subscribe();
    let mut audio_enc = AudioEncoder::new().expect("opus encoder");
    let mut video_enc = VideoEncoder::new(WIDTH, HEIGHT).expect("h264 encoder");
    let mut phase = 0.0f32;
    let start = Instant::now();
    let mut audio_tick = tokio::time::interval(Duration::from_millis(20));
    let mut video_tick = tokio::time::interval(Duration::from_millis(VIDEO_FRAME_MS));
    let mut report_tick = tokio::time::interval(Duration::from_secs(5));
    let (mut sent_audio, mut sent_video, mut rx_audio, mut rx_video, mut frame_no) = (0u64, 0u64, 0u64, 0u64, 0u64);

    while start.elapsed() < Duration::from_secs(seconds) {
        tokio::select! {
            _ = audio_tick.tick() => {
                let ts = start.elapsed().as_millis() as u64;
                if let Some(encoded) = audio_enc.encode(&tone_frame(&mut phase)) {
                    bot.mgr.send_audio_to_all(&encoded, ts).await;
                    sent_audio += 1;
                }
            }
            _ = video_tick.tick() => {
                let ts = start.elapsed().as_millis() as u64;
                let force = frame_no % KEYFRAME_EVERY == 0
                    || bot.mgr.take_layer_demand(false).await.is_some_and(|d| d.high_keyframe);
                if let Some(encoded) = video_enc.encode(&pattern_frame(frame_no), WIDTH, HEIGHT, force) {
                    bot.mgr.send_video_frame_layer(VideoLayer::High, encoded.into(), ts).await;
                    sent_video += 1;
                }
                frame_no += 1;
            }
            Ok(_) = audio_rx.recv() => rx_audio += 1,
            Ok(_) = video_rx.recv() => rx_video += 1,
            _ = report_tick.tick() => {
                let peers = bot.mgr.peer_count().await;
                println!("[bot] t={:>3}s peers={peers} sent audio={sent_audio} video={sent_video} | received audio={rx_audio} video={rx_video}", start.elapsed().as_secs());
            }
        }
    }
    println!("[bot] done: sent audio={sent_audio} video={sent_video}, received audio={rx_audio} video={rx_video}");
    bot.shutdown_graceful().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "diagnostic: measures relay startup latency"]
async fn relay_online_latency() {
    for i in 0..3 {
        let t = Instant::now();
        let ep = crate::node::create_endpoint_with_key(iroh::SecretKey::generate(), crate::node::default_relay_config()).await.unwrap().endpoint;
        let created = t.elapsed();
        let _ = tokio::time::timeout(Duration::from_secs(60), ep.online()).await;
        println!("[latency] run {i}: create={:.2}s online={:.2}s relay_addr={}", created.as_secs_f32(), t.elapsed().as_secs_f32(), ep.addr().addrs.iter().any(|a| a.is_relay()));
        ep.close().await;
    }
}
