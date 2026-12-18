#![cfg(test)]

//! Demo data for README/site screenshots: a fresh app data directory with an
//! identity, contacts and conversations, plus a few live peers so presence
//! shows people online. Never point it at a real install's data directory.
//!
//! ```sh
//! NAFAQ_DEMO_DIR="$HOME/Library/Application Support/com.nafaq.demo" \
//!   cargo test demo_world -- --ignored --nocapture
//! # then, while it runs:
//! bun run tauri dev --config '{"identifier":"com.nafaq.demo"}'
//! ```

use std::path::Path;
use std::time::Duration;

use iroh::SecretKey;

use crate::identity::secret_key_to_hex;
use crate::messages::{Contact, ContactSource};
use crate::storage::{Storage, StoredDmMessage};
use crate::test_support::TestNode;

const MIN: u64 = 60_000;

struct Msg {
    out: bool,
    text: &'static str,
    ago_min: u64,
}

fn m(out: bool, text: &'static str, ago_min: u64) -> Msg {
    Msg { out, text, ago_min }
}

fn contact(node_id: &str, name: &str, now: u64) -> Contact {
    Contact {
        node_id: node_id.into(),
        display_name: name.into(),
        added_at: now - 30 * 24 * 60 * MIN,
        last_seen: now - 60 * MIN,
        source: ContactSource::Manual,
        blocked: false,
        relay_url: None,
        relay_updated_at: None,
    }
}

fn text(peer: &str, n: usize, msg: &Msg, now: u64, is_request: bool) -> StoredDmMessage {
    StoredDmMessage {
        id: format!("demo-{}-{n}-{}", &peer[..8], msg.ago_min),
        peer_id: peer.into(),
        direction: if msg.out { "out" } else { "in" }.into(),
        kind: "text".into(),
        content: msg.text.into(),
        file_name: None,
        file_size: None,
        file_hash: None,
        local_path: None,
        status: "delivered".into(),
        fail_reason: None,
        timestamp: now - msg.ago_min * MIN,
        is_read: msg.out || msg.ago_min > 90,
        is_request,
        reply_to_id: None,
        reply_preview: None,
        voice_duration_ms: None,
    }
}

fn file(peer: &str, id: &str, out: bool, name: &str, size: u64, ago_min: u64, now: u64) -> StoredDmMessage {
    StoredDmMessage {
        id: id.into(),
        peer_id: peer.into(),
        direction: if out { "out" } else { "in" }.into(),
        kind: "file".into(),
        content: String::new(),
        file_name: Some(name.into()),
        file_size: Some(size),
        file_hash: Some("0".repeat(64)),
        local_path: None,
        status: if out { "completed" } else { "offered" }.into(),
        fail_reason: None,
        timestamp: now - ago_min * MIN,
        is_read: false,
        is_request: false,
        reply_to_id: None,
        reply_preview: None,
        voice_duration_ms: None,
    }
}

fn seed_conversation(db: &Storage, peer: &str, msgs: &[Msg], now: u64, is_request: bool) {
    for (n, msg) in msgs.iter().enumerate() {
        db.insert_dm_message(&text(peer, n, msg, now, is_request)).unwrap();
    }
}

fn write_private(path: &Path, contents: &str) {
    std::fs::write(path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "manual: seeds a demo app data directory for screenshots"]
async fn demo_world() {
    let dir = std::env::var("NAFAQ_DEMO_DIR").expect("set NAFAQ_DEMO_DIR to a fresh demo data directory");
    let dir = Path::new(&dir);
    assert!(
        !dir.join("nafaq.db").exists(),
        "{} already has a nafaq.db; delete the demo directory first",
        dir.display()
    );
    std::fs::create_dir_all(dir).unwrap();

    let app_key = SecretKey::generate();
    let app_id = app_key.public().to_string();
    write_private(&dir.join("identity.key"), &secret_key_to_hex(&app_key));
    std::fs::write(
        dir.join("settings.json"),
        serde_json::json!({ "display_name": "Hamza", "name_pinned": true }).to_string(),
    )
    .unwrap();

    let db = Storage::open(&dir.join("nafaq.db")).unwrap();
    let now = Storage::now_ms();

    // Live peers: they trust the app and keep presence up while this runs.
    let mut online = Vec::new();
    for name in ["Omar", "Sara", "Nour"] {
        let bot = TestNode::new().await.expect("demo peer");
        bot.add_contact(&app_id);
        bot.presence.track_contact(&app_id).await.unwrap();
        let id = bot.node_id_str();
        db.upsert_contact(&contact(&id, name, now)).unwrap();
        online.push((name, id, bot));
    }
    let id_of = |name: &str| online.iter().find(|(n, ..)| *n == name).unwrap().1.clone();
    let (omar, sara, nour) = (id_of("Omar"), id_of("Sara"), id_of("Nour"));

    let offline: Vec<(String, &str)> = ["Layla", "Karim", "Hana", "Tarek"]
        .into_iter()
        .map(|name| (SecretKey::generate().public().to_string(), name))
        .collect();
    for (id, name) in &offline {
        db.upsert_contact(&contact(id, name, now)).unwrap();
    }
    let (layla, karim) = (&offline[0].0, &offline[1].0);

    seed_conversation(
        &db,
        &omar,
        &[
            m(false, "Are you still at the site?", 9),
            m(true, "Yes, wrapping up. I'll send the photos in a minute.", 7),
            m(false, "Great. Here's the latest floor plan, have a look before tomorrow.", 6),
        ],
        now,
        false,
    );
    db.insert_dm_message(&file(&omar, "demo-omar-plan", false, "floor-plan.pdf", 4_400_000, 5, now)).unwrap();
    db.insert_dm_message(&file(&omar, "demo-omar-photos", true, "site-photos.zip", 19_500_000, 3, now)).unwrap();
    seed_conversation(
        &db,
        &omar,
        &[m(false, "Got them, thanks! Call you after lunch?", 2)],
        now,
        false,
    );

    seed_conversation(
        &db,
        &sara,
        &[
            m(false, "Dinner at 9 still on?", 64),
            m(true, "Yes! See you at 9 then", 60),
        ],
        now,
        false,
    );
    seed_conversation(
        &db,
        layla,
        &[
            m(true, "Can you send me the signed contract when you get a chance?", 200),
            m(false, "Sending it tonight", 180),
        ],
        now,
        false,
    );
    seed_conversation(
        &db,
        karim,
        &[
            m(false, "That was a great call, the video was super clear", 26 * 60),
            m(true, "Right? And no account needed. Talk soon!", 26 * 60 - 5),
        ],
        now,
        false,
    );
    seed_conversation(
        &db,
        &nour,
        &[m(false, "Thanks, got them", 3 * 24 * 60)],
        now,
        false,
    );

    let stranger = SecretKey::generate().public().to_string();
    seed_conversation(
        &db,
        &stranger,
        &[m(false, "Hi! Mariam gave me your ticket, it's Yusuf from the workshop.", 40)],
        now,
        true,
    );
    drop(db);

    println!("[demo] seeded {} (app node {app_id})", dir.display());
    let seconds: u64 = std::env::var("NAFAQ_BOT_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(900);
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut seen = Vec::new();
        for (name, _, bot) in &online {
            let up = bot.presence.snapshot().await.get(&app_id).copied().unwrap_or(false);
            seen.push(format!("{name}={up}"));
        }
        println!("[demo] t={}s presence {}", start.elapsed().as_secs(), seen.join(" "));
    }
    for (_, _, bot) in online {
        bot.shutdown_graceful().await;
    }
}
